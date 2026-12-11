//! SEP-2663 Tasks for ache's one long-running operation.
//!
//! The audit of record (the pair's build record in
//! `~/workspace/ntranch-mcp-shapes-20261210/`) found exactly one
//! task candidate: `ache_program_run`. Ache's program run is the
//! inverse of the usual task shape — the call returns at start
//! and the *program* is the long-running entity — so a task here
//! binds to the `ProgramRun` the start created, and its terminal
//! state is read off the run's own report: the same artefact the
//! synchronous `ache_program_stop` returns. Nothing about the
//! run changes: the task is a second handle on it, never a
//! second execution path, and the synchronous surface keeps
//! working unchanged alongside it.
//!
//! The store's discipline mirrors the fathom Tasks adaptation
//! (the pattern of record): bounded (1024 records, refuse when
//! full), terminal records retained for one hour, a working
//! deadline as a pure backstop (a program run is bounded to one
//! hour by the session compiler and kept alive only by client
//! activity under the watchdog; the deadline exists so a record
//! can never sit `working` forever), and lazy transitions — a
//! record's state is refreshed from its run at every touch, so
//! there is no second thread racing the run's own worker.
//!
//! Safety: a task can never outlive the governance that created
//! it. Cancellation performs the synchronous stop (the wire zero
//! on every provider, the master latched off) before the record
//! lands `cancelled`; a Disarm or any other stop lands the record
//! `cancelled` at the next touch, because the run's report says
//! so. The store holds no output path of its own.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use rmcp::model::{
    CallToolResult, ContentBlock, DetailedTask, GetTaskResult, JsonObject, Task, TaskPayload,
};
use serde_json::{Value, json};

use crate::server::{ProgramTask, ProgramTaskOutcome};

/// The most task records the store holds. Creation past the cap
/// is refused (the synchronous start already succeeded, so the
/// refusal surfaces as an internal error naming the bound —
/// the run itself is unaffected and stops through the ordinary
/// surface).
pub const TASKS_MAX: usize = 1024;

/// How long a terminal record is retained for polling after it
/// lands, in milliseconds (one hour).
pub const TASK_TTL_MS: u64 = 3_600_000;

/// The poll interval advertised on every task, in milliseconds.
pub const TASK_POLL_INTERVAL_MS: u64 = 250;

/// The working deadline: a record still `working` this long
/// after creation (four hours) is failed at the next touch. A
/// program session is bounded to one hour by the compiler, so
/// reaching this bound means the record — not the run — is
/// stuck; the bound exists so that state is named, not kept.
pub const TASK_WORKING_DEADLINE_MS: u64 = 14_400_000;

const WORKING_DEADLINE_MESSAGE: &str = "task working deadline exceeded: the program run did not \
reach a terminal state inside the server-side bound";

/// Creation was refused because the store is at its bound.
#[derive(Debug)]
pub struct TaskStoreFull;

/// What a cancel must do, decided under the store lock.
#[derive(Debug, PartialEq, Eq)]
pub enum CancelAction {
    /// The record is already terminal (possibly landed by this
    /// very refresh): the cancel is an acknowledgement.
    Acknowledge,
    /// The record is working: the caller performs the
    /// synchronous program stop, then lands the record with
    /// [`TaskStore::cancel_land`].
    StopWorking,
}

struct TaskRecord {
    task: Task,
    payload: TaskPayload,
    binding: ProgramTask,
    working_since: Instant,
    terminal_at: Option<Instant>,
}

/// The task store: every task this server has created, behind
/// one lock, beside the dispatch lock in the service.
pub struct TaskStore {
    records: Mutex<BTreeMap<String, TaskRecord>>,
    serial: String,
    next: AtomicU64,
}

impl TaskStore {
    pub fn new() -> TaskStore {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        TaskStore {
            records: Mutex::new(BTreeMap::new()),
            serial: format!("{}-{nanos:x}", std::process::id()),
            next: AtomicU64::new(1),
        }
    }

    /// Create the record for a started program run. The run has
    /// already started (a refusal at the gate creates no task —
    /// refusal parity with the synchronous surface), so the
    /// record is born `working`, bound to the run.
    pub fn create(&self, binding: ProgramTask) -> Result<Task, TaskStoreFull> {
        let mut records = self.lock();
        sweep_locked(&mut records);
        if records.len() >= TASKS_MAX {
            return Err(TaskStoreFull);
        }
        let number = self.next.fetch_add(1, Ordering::SeqCst);
        let id = format!("task-{}-{number}", self.serial);
        let now = now_timestamp();
        let task = Task::new(
            id.clone(),
            rmcp::model::TaskStatus::Working,
            now.clone(),
            now,
        )
        .with_ttl_ms(TASK_TTL_MS)
        .with_poll_interval_ms(TASK_POLL_INTERVAL_MS);
        records.insert(
            id,
            TaskRecord {
                task: task.clone(),
                payload: TaskPayload::Working,
                binding,
                working_since: Instant::now(),
                terminal_at: None,
            },
        );
        Ok(task)
    }

    /// The `tasks/get` answer: the record refreshed from its run,
    /// or `None` for an unknown id.
    pub fn snapshot(&self, task_id: &str) -> Option<GetTaskResult> {
        let mut records = self.lock();
        let record = records.get_mut(task_id)?;
        refresh(record);
        Some(GetTaskResult::new(DetailedTask::new(
            record.task.clone(),
            record.payload.clone(),
        )))
    }

    /// The `tasks/update` answer. No ache task ever awaits input
    /// (a program run takes none), so an update is always refused
    /// with the record's actual state — the honest refusal, not a
    /// generic one. Unknown ids are refused as unknown.
    pub fn update(&self, task_id: &str) -> Result<(), String> {
        let mut records = self.lock();
        let Some(record) = records.get_mut(task_id) else {
            return Err(format!("unknown task: {task_id}"));
        };
        refresh(record);
        let status = serde_json::to_value(record.payload.status())
            .ok()
            .and_then(|value| value.as_str().map(str::to_string))
            .unwrap_or_else(|| "unknown".to_string());
        Err(format!(
            "task {task_id} is not awaiting input (status: {status})"
        ))
    }

    /// Decide what a `tasks/cancel` must do. The record is
    /// refreshed first: a run that already ended lands its own
    /// outcome, and the cancel acknowledges it — a cancel never
    /// rewrites a landed outcome.
    pub fn cancel_prepare(&self, task_id: &str) -> Result<CancelAction, String> {
        let mut records = self.lock();
        let Some(record) = records.get_mut(task_id) else {
            return Err(format!("unknown task: {task_id}"));
        };
        refresh(record);
        if record.payload.status().is_terminal() {
            Ok(CancelAction::Acknowledge)
        } else {
            Ok(CancelAction::StopWorking)
        }
    }

    /// Land a cancel after the caller performed the synchronous
    /// stop. If the run reached its own terminal state in the
    /// meantime, that outcome stands (the refresh decides);
    /// otherwise the record lands `cancelled`. The stop the
    /// caller performed is what makes `cancelled` truthful: the
    /// wire zero was sent before this runs.
    pub fn cancel_land(&self, task_id: &str) {
        let mut records = self.lock();
        let Some(record) = records.get_mut(task_id) else {
            return;
        };
        if record.payload.status().is_terminal() {
            return;
        }
        refresh(record);
        if record.payload.status().is_terminal() {
            return;
        }
        land(record, TaskPayload::Cancelled);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, TaskRecord>> {
        self.records
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }
}

/// Refresh a working record from its bound run: the working
/// deadline first (the record-level backstop), then the run's
/// own terminal classification. Terminal records never move.
fn refresh(record: &mut TaskRecord) {
    if record.payload.status().is_terminal() {
        return;
    }
    if record.working_since.elapsed().as_millis() > u128::from(TASK_WORKING_DEADLINE_MS) {
        land(
            record,
            TaskPayload::Failed {
                error: json!({ "code": -32603, "message": WORKING_DEADLINE_MESSAGE })
                    .as_object()
                    .cloned()
                    .unwrap_or_default(),
            },
        );
        return;
    }
    match record.binding.outcome() {
        Some(ProgramTaskOutcome::Completed(value)) => {
            land(
                record,
                TaskPayload::Completed {
                    result: result_object(&value),
                },
            );
        }
        Some(ProgramTaskOutcome::Cancelled) => land(record, TaskPayload::Cancelled),
        Some(ProgramTaskOutcome::Failed(error)) => land(record, TaskPayload::Failed { error }),
        None => {}
    }
}

/// Move a record to a terminal payload, stamping the transition.
fn land(record: &mut TaskRecord, payload: TaskPayload) {
    record.task.status = payload.status();
    record.task.last_updated_at = now_timestamp();
    record.payload = payload;
    record.terminal_at = Some(Instant::now());
}

/// The terminal result object: the `CallToolResult` shape the
/// synchronous surface would put on the wire for the same value
/// (one text content carrying the pretty-printed JSON), so a
/// client reads a task result exactly like a call result.
fn result_object(value: &Value) -> JsonObject {
    let text = serde_json::to_string_pretty(value).unwrap_or_else(|_| "null".to_string());
    let result = CallToolResult::success(vec![ContentBlock::text(text)]);
    match serde_json::to_value(result) {
        Ok(Value::Object(map)) => map,
        _ => JsonObject::default(),
    }
}

/// Evict terminal records past their retention. Runs at create
/// time only — the store has no background thread.
fn sweep_locked(records: &mut BTreeMap<String, TaskRecord>) {
    let ttl = std::time::Duration::from_millis(TASK_TTL_MS);
    records.retain(|_, record| match record.terminal_at {
        Some(terminal_at) => terminal_at.elapsed() <= ttl,
        None => true,
    });
}

/// The current time as an ISO 8601 UTC timestamp, formatted by
/// hand (the crate carries no date library; the civil-from-days
/// arithmetic is Howard Hinnant's, in the public domain).
fn now_timestamp() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let secs = now.as_secs();
    let days = i64::try_from(secs / 86_400).unwrap_or(0);
    let day_secs = secs % 86_400;
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        day_secs / 3600,
        (day_secs % 3600) / 60,
        day_secs % 60,
        now.subsec_millis()
    )
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = u64::try_from(z - era * 146_097).unwrap_or(0);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = i64::try_from(yoe).unwrap_or(0) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = u32::try_from(doy - (153 * mp + 2) / 5 + 1).unwrap_or(1);
    let m = u32::try_from(if mp < 10 { mp + 3 } else { mp - 9 }).unwrap_or(1);
    (if m <= 2 { y + 1 } else { y }, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps_carry_the_iso_shape() {
        let stamp = now_timestamp();
        assert_eq!(stamp.len(), 24, "timestamp: {stamp}");
        assert!(stamp.ends_with('Z'));
        assert_eq!(&stamp[4..5], "-");
        assert_eq!(&stamp[10..11], "T");
    }

    #[test]
    fn civil_from_days_matches_known_dates() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(19_723), (2024, 1, 1));
        assert_eq!(civil_from_days(20_075), (2024, 12, 18));
    }
}
