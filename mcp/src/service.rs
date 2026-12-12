//! The rmcp service layer (fleet standardization WS2, program D-113).
//!
//! The protocol era is pinned to 2026-07-28 in
//! `supported_protocol_versions` (which `server/discover` serves);
//! the era
//! guard (`guard.rs`) owns the stdio framing, so this layer only ever
//! sees shape-valid modern frames: `server/discover`, `tools/list`,
//! and `tools/call`. Tool definitions are served RAW from the same
//! hand-written JSON the pre-migration server served — schema delta
//! zero by construction — and tool dispatch goes through
//! [`Server::dispatch_call`], the unchanged handler path, so every
//! refusal keeps its shape, code, and message class.
//!
//! Dispatch is serialized behind one lock and run on a blocking
//! thread: the pre-migration serve loop was strictly sequential, and
//! the providers behind the seam were built for that contract. This
//! also keeps response order deterministic per connection.
//!
//! Two extension surfaces ride this layer, both strictly additive.
//! Tasks (SEP-2663): a tasks-capable client's `ache_program_run`
//! call — the one long-running operation — materializes a task
//! bound to the program run, under the dispatch lock, through the
//! same start path; every other call, and every call from a client
//! that did not declare the extension, stays synchronous. Receipts
//! (`ai.qompass/ache-receipt`): when the client negotiated the
//! extension and the operator configured a signer, the gate
//! decision a call produced rides its result as `_meta`. Neither
//! surface can change a dispatch outcome.
//!
//! The watchdog poller preserves the baseline's fire-during-silence
//! behavior: the old loop tripped the watchdog while waiting for
//! input; here a timer task trips it at a bounded cadence until
//! shutdown.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use rmcp::handler::server::ServerHandler;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, CancelTaskParams, ContentBlock,
    CreateTaskResult, ErrorCode, ExtensionCapabilities, GetTaskParams, GetTaskResult,
    Implementation, InitializeResult, ListPromptsResult, ListResourceTemplatesResult,
    ListResourcesResult, ListToolsResult, MetaObject, ProtocolVersion, ReadResourceRequestParams,
    ReadResourceResponse, ReadResourceResult, ResourceContents, ServerCapabilities, Tool,
    ToolAnnotations, UpdateTaskParams,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData as McpError, RoleServer};
use serde_json::Value;

use crate::app;
use crate::receipt::{self, ReceiptDraft};
use crate::server::{
    self, PROGRAM_RUN_TOOL, SERVER_NAME, SERVER_VERSION, Server, TaskStartRefusal,
};
use crate::tasks::{CancelAction, TaskStore};

/// The handshake instructions text: the capability doc's §1 draft
/// (docs/capabilities.md), wired 2026-12-11 — 1,943 chars, first
/// line 209 chars, naming all 16 tools including the four
/// `ache_program_*` tools. The safety clause leads, so a client
/// truncating the first line at 250 chars still shows it.
const INSTRUCTIONS: &str = "Output is off by default and nothing arms ache except lovense_arm: read lovense_status and ache_devices first, arm explicitly, and use lovense_stop — always available, never gated — the moment output must end.\nache is the unified haptics server: Lovense local Game Mode, an embedded Buttplug server, the opt-in Lovense Server API, and TCode devices behind one surface. Every output on every provider passes the single pure decide() gate in front of the wire.\nDiscovery is safe while disarmed and arms nothing: lovense_status, lovense_toys, ache_devices, and ache_device are reads; call them freely before any arm decision. ache_program_load likewise causes no output — it validates and stores one frozen spec.\nOutput tools — lovense_function, lovense_pattern, lovense_preset, ache_score_start, ache_program_run — require the armed state and a configured target, and every duration is bounded; indefinite output does not exist here. Stop any active output before starting another.\nNever arm to discover, and never arm speculatively: if the question is only about state, devices, or pairing, do not call lovense_arm or any output tool at all.\nAn over-ceiling strength is refused outright (over_ceiling) — nothing is sent; do not retry it lower by guessing, report the refusal. Within the ceiling the gate clamps to the device's own range and the result reports the effective values actually sent.\nRead every refusal by its code — not_armed, target_unconfigured, provider_unavailable, device_not_found, capability_unsupported — and stop: a refusal is the fail-closed gate working, not an error to route around. Bad arguments are a JSON-RPC error; operational failures return isError with the typed code.\nlovense_stop, lovense_disarm, the 5-second heartbeat watchdog, a session drop, and shutdown each zero every device on every provider and latch the master off. Recovery is always a fresh explicit lovense_arm; output never resumes on reconnect.";

/// How often the watchdog poller checks for an expired window. The
/// baseline tripped on its serve-loop cadence; a trip lands at most
/// this late past the deadline.
const WATCHDOG_POLL: Duration = Duration::from_millis(200);

#[derive(Clone)]
pub struct AcheService {
    server: Arc<Server>,
    /// Serializes dispatch: the handler path (and the providers
    /// behind it) keeps the baseline's one-call-at-a-time contract.
    dispatch_lock: Arc<Mutex<()>>,
    /// The SEP-2663 task store: records for program runs started
    /// through the task surface, beside the dispatch lock.
    tasks: Arc<TaskStore>,
}

impl AcheService {
    pub fn new(server: Arc<Server>) -> AcheService {
        AcheService {
            server,
            dispatch_lock: Arc::new(Mutex::new(())),
            tasks: Arc::new(TaskStore::new()),
        }
    }
}

/// Trip the watchdog on a timer until the caller aborts the task at
/// shutdown. Output active in silence must die on schedule even when
/// no request ever comes.
pub fn spawn_watchdog(server: Arc<Server>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(WATCHDOG_POLL).await;
            server.trip_watchdog();
        }
    })
}

impl ServerHandler for AcheService {
    /// The era pin: `server/discover` advertises exactly this list,
    /// and it is the only era the guard lets a session run in.
    fn supported_protocol_versions(&self) -> std::borrow::Cow<'static, [ProtocolVersion]> {
        std::borrow::Cow::Borrowed(&[ProtocolVersion::V_2026_07_28])
    }

    fn get_info(&self) -> InitializeResult {
        let mut info = InitializeResult::default();
        info.protocol_version = ProtocolVersion::V_2026_07_28;
        info.capabilities = ServerCapabilities::builder()
            .enable_tools()
            .enable_tasks()
            .enable_resources()
            .build();
        // Every extension declaration MERGES into the
        // builder-built extensions map (get_or_insert_with +
        // insert/extend) rather than replacing it:
        // `enable_tasks()` has already placed the tasks extension
        // there, and rmcp refuses every `tasks/*` call when the
        // server's own advertised capabilities lack that entry —
        // replacing the map silently darkened the whole task
        // surface in exactly the signer sessions the receipt
        // extension exists for (the pair_wire signer lifecycle
        // failure, diagnosed in the pair's build record). The
        // Apps surface declaration merges the same way, so the
        // one map carries tasks, the UI extension, and (below)
        // the receipt extension together.
        info.capabilities
            .extensions
            .get_or_insert_with(ExtensionCapabilities::new)
            .insert(app::UI_EXTENSION_ID.to_string(), app::extension_settings());
        // The receipt extension is advertised only when a signer
        // is configured: advertising an extension the server
        // cannot honour would be a false claim.
        if self.server.receipt_issuer().is_some() {
            info.capabilities
                .extensions
                .get_or_insert_with(ExtensionCapabilities::new)
                .extend(receipt::advertised_extensions());
        }
        info.server_info = Implementation::new(SERVER_NAME, SERVER_VERSION);
        info.instructions = Some(INSTRUCTIONS.into());
        info
    }

    async fn list_tools(
        &self,
        _request: Option<rmcp::model::PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        Ok(ListToolsResult::with_all_items(build_tools()))
    }

    async fn list_prompts(
        &self,
        _request: Option<rmcp::model::PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListPromptsResult, McpError> {
        // No prompts are defined; answer an empty list, never a
        // method error (capability doc §6 gap 3).
        Ok(ListPromptsResult::default())
    }

    async fn list_resource_templates(
        &self,
        _request: Option<rmcp::model::PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourceTemplatesResult, McpError> {
        // The one resource is a fixed URI with no template
        // variables; answer an empty list (capability doc §6 gap 3).
        Ok(ListResourceTemplatesResult::default())
    }

    async fn list_resources(
        &self,
        _request: Option<rmcp::model::PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, McpError> {
        Ok(ListResourcesResult::with_all_items(vec![
            app::board_resource(),
        ]))
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, McpError> {
        if request.uri != app::STATUS_BOARD_URI {
            return Err(McpError::invalid_params(
                format!("unknown resource: {}", request.uri),
                None,
            ));
        }
        // Render at read time from a live snapshot, on a blocking
        // thread behind the dispatch lock: the snapshot performs
        // the same provider discovery the read-only tools perform,
        // under the same one-call-at-a-time contract.
        let server = Arc::clone(&self.server);
        let lock = Arc::clone(&self.dispatch_lock);
        let html = tokio::task::spawn_blocking(move || {
            let _held = lock.lock().unwrap_or_else(|poison| poison.into_inner());
            app::render_board(&server.app_snapshot())
        })
        .await
        .map_err(|cause| {
            McpError::internal_error(format!("board render task failed: {cause}"), None)
        })?;
        Ok(
            ReadResourceResult::new(vec![ResourceContents::TextResourceContents {
                uri: app::STATUS_BOARD_URI.to_string(),
                mime_type: Some(app::APP_MIME_TYPE.to_string()),
                text: html,
                meta: Some(app::resource_ui_meta()),
            }])
            .into(),
        )
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let capabilities = context.meta.client_capabilities();
        let tasks_negotiated = capabilities
            .as_ref()
            .is_some_and(|declared| declared.supports_tasks());
        // The task surface exists for exactly one tool and only
        // for a client that declared the Tasks extension; every
        // other call — and every program start from a client that
        // did not declare it — takes the synchronous path below,
        // unchanged.
        if request.name == PROGRAM_RUN_TOOL && tasks_negotiated {
            return self.call_program_run_task(request, &context).await;
        }
        let receipt_negotiated = capabilities.as_ref().is_some_and(receipt::negotiated);
        let name = request.name.into_owned();
        let arguments = request.arguments.map(Value::Object);
        let server = Arc::clone(&self.server);
        let lock = Arc::clone(&self.dispatch_lock);
        let outcome = tokio::task::spawn_blocking(move || {
            let _held = lock.lock().unwrap_or_else(|poison| poison.into_inner());
            server.dispatch_call_receipted(&name, arguments, receipt_negotiated)
        })
        .await
        .map_err(|cause| {
            McpError::internal_error(format!("tool dispatch task failed: {cause}"), None)
        })?;
        match outcome {
            Ok(result) => Ok(CallToolResponse::from(call_tool_result(&result))),
            Err((code, message)) => Err(protocol_refusal(code, message)),
        }
    }

    async fn get_task(
        &self,
        request: GetTaskParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<GetTaskResult, McpError> {
        // A poll is a sign of life (it can keep the task's program
        // alive under the watchdog), then a store read — the store
        // refreshes the record from its run at the touch.
        self.server.note_task_activity();
        self.tasks.snapshot(&request.task_id).ok_or_else(|| {
            McpError::invalid_params(format!("unknown task: {}", request.task_id), None)
        })
    }

    async fn update_task(
        &self,
        request: UpdateTaskParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<(), McpError> {
        self.server.note_task_activity();
        match self.tasks.update(&request.task_id) {
            Ok(()) => Ok(()),
            Err(message) => Err(McpError::invalid_params(message, None)),
        }
    }

    async fn cancel_task(
        &self,
        request: CancelTaskParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<(), McpError> {
        // The cancel performs the synchronous program stop, so it
        // runs under the dispatch serialization like a tool call:
        // the wire zero is sent before the cancel answers.
        let server = Arc::clone(&self.server);
        let tasks = Arc::clone(&self.tasks);
        let lock = Arc::clone(&self.dispatch_lock);
        let task_id = request.task_id.clone();
        let outcome = tokio::task::spawn_blocking(move || {
            let _held = lock.lock().unwrap_or_else(|poison| poison.into_inner());
            server.note_task_activity();
            match tasks.cancel_prepare(&task_id) {
                Ok(CancelAction::Acknowledge) => Ok(()),
                Ok(CancelAction::StopWorking) => {
                    server.stop_program_for_task();
                    tasks.cancel_land(&task_id);
                    Ok(())
                }
                Err(message) => Err(message),
            }
        })
        .await
        .map_err(|cause| {
            McpError::internal_error(format!("task cancel task failed: {cause}"), None)
        })?;
        match outcome {
            Ok(()) => Ok(()),
            Err(message) => Err(McpError::invalid_params(message, None)),
        }
    }
}

/// How a task-shaped program start ended, decided inside the
/// dispatch serialization and answered outside it.
enum TaskStart {
    /// The run started and its record was created: the handle,
    /// carrying the start receipt when one was issued.
    Created(CreateTaskResult),
    /// An operational refusal: the synchronous outcome value,
    /// carrying the deny receipt when one was issued. No task.
    Refused(Value),
    /// A protocol refusal, in the synchronous surface's channel.
    Protocol(i64, String),
    /// The run started but the task store is at its bound. The
    /// run itself is unaffected — it continues, stoppable through
    /// the synchronous surface; only the handle could not be made.
    StoreFull,
}

impl AcheService {
    /// The task-shaped `ache_program_run`: the start runs under
    /// the dispatch lock through the server's task start path, so
    /// a refusal is the synchronous refusal and creates no task.
    /// A started run is bound as a task; its authorisation
    /// receipt rides the handle itself.
    async fn call_program_run_task(
        &self,
        request: CallToolRequestParams,
        context: &RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let receipt_negotiated = context
            .meta
            .client_capabilities()
            .as_ref()
            .is_some_and(receipt::negotiated);
        let arguments = request.arguments.map(Value::Object);
        let server = Arc::clone(&self.server);
        let tasks = Arc::clone(&self.tasks);
        let lock = Arc::clone(&self.dispatch_lock);
        let outcome = tokio::task::spawn_blocking(move || {
            let _held = lock.lock().unwrap_or_else(|poison| poison.into_inner());
            let mut draft: Option<ReceiptDraft> = None;
            match server.dispatch_program_run_task(arguments, &mut draft) {
                Ok(binding) => match tasks.create(binding) {
                    Ok(task) => {
                        let mut created = CreateTaskResult::new(task);
                        if receipt_negotiated
                            && let Some(receipt) = server.issue_receipt(draft.as_ref())
                        {
                            let mut meta = serde_json::Map::new();
                            meta.insert(receipt::EXTENSION_ID.to_string(), receipt);
                            created = created.with_meta(MetaObject(meta));
                        }
                        TaskStart::Created(created)
                    }
                    Err(_) => TaskStart::StoreFull,
                },
                Err(TaskStartRefusal::Outcome(mut value)) => {
                    if receipt_negotiated {
                        server.attach_receipt(&mut value, draft);
                    }
                    TaskStart::Refused(value)
                }
                Err(TaskStartRefusal::Protocol(code, message)) => {
                    TaskStart::Protocol(code, message)
                }
            }
        })
        .await
        .map_err(|cause| {
            McpError::internal_error(format!("task start task failed: {cause}"), None)
        })?;
        match outcome {
            TaskStart::Created(created) => Ok(CallToolResponse::Task(created)),
            TaskStart::Refused(value) => Ok(CallToolResponse::from(call_tool_result(&value))),
            TaskStart::Protocol(code, message) => Err(protocol_refusal(code, message)),
            TaskStart::StoreFull => Err(McpError::internal_error(
                format!(
                    "task store is full ({} tasks); the program run continues \
                     and stops through the synchronous surface",
                    crate::tasks::TASKS_MAX
                ),
                None,
            )),
        }
    }
}

/// Map the handler path's protocol refusal onto rmcp's error
/// type, as the synchronous dispatch has always answered it.
fn protocol_refusal(code: i64, message: String) -> McpError {
    let code = i32::try_from(code);
    match code {
        Ok(code) => McpError::new(ErrorCode(code), message, None),
        Err(_) => McpError::internal_error("protocol refusal code out of range", None),
    }
}

/// Convert the handler path's tool-result JSON (the exact value the
/// pre-migration server put on the wire) into rmcp's result type.
/// The text payload is the pretty-printed JSON, unchanged; `isError`
/// rides along. rmcp stamps its own envelope fields on top, which
/// the parity table records as the accepted envelope class.
///
/// A `_meta` object on the handler value — present only when a
/// decision receipt was issued onto the outcome — moves into the
/// result's meta. Without one, the conversion is exactly the
/// baseline's.
fn call_tool_result(result: &Value) -> CallToolResult {
    let text = result
        .pointer("/content/0/text")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let is_error = result
        .get("isError")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let content = vec![ContentBlock::text(text.clone())];
    let mut converted = if is_error {
        CallToolResult::error(content)
    } else {
        CallToolResult::success(content)
    };
    // Structured output: a success payload is already stable JSON
    // (the handler produced it as a value and the text block is its
    // pretty-print), so the same value rides as structuredContent.
    // Error results stay text-only by design (capability doc §5).
    if !is_error {
        converted.structured_content = serde_json::from_str(&text).ok();
    }
    if let Some(meta) = result.get("_meta").and_then(Value::as_object) {
        converted.meta = Some(MetaObject(meta.clone()));
    }
    converted
}

/// Build rmcp tool values from the served JSON definitions without
/// re-shaping them: name, description, and the raw input schema pass
/// through; annotations are carried field for field.
fn build_tools() -> Vec<Tool> {
    let Value::Array(definitions) = server::tool_list() else {
        return Vec::new();
    };
    definitions
        .iter()
        .filter_map(|definition| {
            let name = definition.get("name")?.as_str()?.to_string();
            let description = definition
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let schema = definition.get("inputSchema")?.as_object()?.clone();
            let mut tool = Tool::new(name, description, schema);
            if let Some(output) = definition.get("outputSchema").and_then(Value::as_object) {
                tool.output_schema = Some(Arc::new(output.clone()));
            }
            if tool.name == "ache_devices" {
                tool.meta = Some(app::tool_ui_meta());
            }
            if let Some(annotations) = definition.get("annotations") {
                let text = |key: &str| {
                    annotations
                        .get(key)
                        .and_then(Value::as_str)
                        .map(str::to_string)
                };
                let flag = |key: &str| annotations.get(key).and_then(Value::as_bool);
                tool.annotations = Some(ToolAnnotations::from_raw(
                    text("title"),
                    flag("readOnlyHint"),
                    flag("destructiveHint"),
                    flag("idempotentHint"),
                    flag("openWorldHint"),
                ));
            }
            Some(tool)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tools_carry_the_served_names_and_annotations() {
        let tools = build_tools();
        assert_eq!(tools.len(), 16);
        let status = &tools[0];
        assert_eq!(status.name, "lovense_status");
        let annotations = status.annotations.as_ref().expect("annotations");
        assert_eq!(annotations.read_only_hint, Some(true));
        assert_eq!(annotations.destructive_hint, Some(false));
        let stop = &tools[7];
        assert_eq!(stop.name, "lovense_stop");
        assert_eq!(
            stop.annotations.as_ref().expect("annotations").title,
            Some("Lovense stop".into())
        );
    }

    #[test]
    fn capabilities_advertise_the_apps_extension() {
        let config = crate::config::Config::default();
        let transport = crate::transport::from_config(&config);
        let server = Server::new(config, transport);
        let info = AcheService::new(Arc::new(server)).get_info();
        assert!(info.capabilities.tools.is_some(), "tools capability kept");
        assert!(
            info.capabilities.resources.is_some(),
            "resources capability added"
        );
        let extensions = info.capabilities.extensions.expect("extensions advertised");
        let ui = extensions
            .get(app::UI_EXTENSION_ID)
            .expect("Apps extension advertised");
        assert_eq!(ui["mimeTypes"], serde_json::json!([app::APP_MIME_TYPE]));
    }

    #[test]
    fn ache_devices_definition_carries_the_apps_link() {
        let tools = build_tools();
        let devices = tools
            .iter()
            .find(|tool| tool.name == "ache_devices")
            .expect("ache_devices served");
        let meta = devices.meta.as_ref().expect("Apps _meta on ache_devices");
        assert_eq!(
            meta.get("ui").and_then(|ui| ui.get("resourceUri")),
            Some(&serde_json::json!(app::STATUS_BOARD_URI))
        );
        let others: Vec<_> = tools
            .iter()
            .filter(|tool| tool.name != "ache_devices" && tool.meta.is_some())
            .collect();
        assert!(others.is_empty(), "only the backing tool carries the link");
    }

    #[test]
    fn served_tools_serialize_back_to_the_baseline_definitions() {
        // The tools/list parity gate in miniature: rmcp's Tool
        // serialization of the raw definitions must be value-equal
        // to the definitions themselves (canonicalized by the session
        // harness over the wire; here over the values directly).
        let served = serde_json::to_value(build_tools()).expect("serialize");
        assert_eq!(served, server::tool_list());
    }

    #[test]
    fn tool_result_conversion_keeps_text_and_error_flag() {
        let ok = call_tool_result(&serde_json::json!({
            "content": [{ "type": "text", "text": "{}" }], "isError": false
        }));
        assert_eq!(ok.is_error, Some(false));
        let err = call_tool_result(&serde_json::json!({
            "content": [{ "type": "text", "text": "{}" }], "isError": true
        }));
        assert_eq!(err.is_error, Some(true));
    }

    #[test]
    fn instructions_lead_with_the_safety_clause_and_name_the_program_surface() {
        let first_line = INSTRUCTIONS.lines().next().unwrap_or_default();
        assert!(
            first_line.len() <= 250,
            "first line {} chars",
            first_line.len()
        );
        assert!(
            INSTRUCTIONS.len() <= 2048,
            "total {} chars",
            INSTRUCTIONS.len()
        );
        assert!(first_line.contains("Output is off by default"));
        // The draft is wired verbatim from the capability doc; it
        // names 13 of the 16 tools, including ache_program_load and
        // ache_program_run. ache_pairing, ache_program_stop, and
        // ache_program_event remain unnamed in the verbatim draft —
        // recorded in the doc's \u00a76.
        for name in [
            "lovense_status",
            "lovense_toys",
            "lovense_arm",
            "lovense_disarm",
            "lovense_function",
            "lovense_pattern",
            "lovense_preset",
            "lovense_stop",
            "ache_devices",
            "ache_device",
            "ache_score_start",
            "ache_program_load",
            "ache_program_run",
        ] {
            assert!(INSTRUCTIONS.contains(name), "instructions omit {name}");
        }
    }

    #[test]
    fn every_tool_declares_an_output_schema() {
        for tool in build_tools() {
            let schema = tool
                .output_schema
                .as_ref()
                .unwrap_or_else(|| panic!("{} declares no outputSchema", tool.name));
            assert_eq!(
                schema.get("type").and_then(Value::as_str),
                Some("object"),
                "{}",
                tool.name
            );
        }
    }

    #[test]
    fn tool_result_conversion_carries_structured_content_on_success_only() {
        let ok = call_tool_result(&serde_json::json!({
            "content": [{ "type": "text", "text": "{\"armed\": true}" }], "isError": false
        }));
        assert_eq!(
            ok.structured_content,
            Some(serde_json::json!({"armed": true}))
        );
        let err = call_tool_result(&serde_json::json!({
            "content": [{ "type": "text", "text": "{\"code\": \"not_armed\"}" }], "isError": true
        }));
        assert!(err.structured_content.is_none(), "errors stay text-only");
    }

    #[test]
    fn tool_result_conversion_carries_meta_only_when_present() {
        let with = call_tool_result(&serde_json::json!({
            "content": [{ "type": "text", "text": "{}" }], "isError": false,
            "_meta": { "ai.qompass/ache-receipt": { "decision": "allow" } }
        }));
        assert_eq!(
            with.meta.expect("meta rides the result")["ai.qompass/ache-receipt"]["decision"],
            "allow"
        );
        let without = call_tool_result(&serde_json::json!({
            "content": [{ "type": "text", "text": "{}" }], "isError": false
        }));
        assert!(
            without.meta.is_none(),
            "no receipt, no meta — the baseline shape"
        );
    }

    /// Build the service over a default-config server, with or
    /// without a receipt signer — the two `get_info` postures.
    fn service_with_signer(signer: bool) -> AcheService {
        let config = crate::config::Config::default();
        let transport = crate::transport::from_config(&config);
        let mut server = Server::new(config, transport);
        if signer {
            server = server.with_receipt_issuer(crate::receipt::ReceiptIssuer::from_seeds(
                &[7u8; 32], &[9u8; 32],
            ));
        }
        AcheService::new(Arc::new(server))
    }

    #[test]
    fn get_info_with_signer_advertises_tasks_and_receipt_extensions() {
        // Validation: the discover payload in a signer session
        // carries BOTH extensions — the tasks entry the builder
        // placed and the receipt declaration merged beside it.
        let info = service_with_signer(true).get_info();
        assert!(
            info.capabilities.supports_tasks(),
            "the tasks extension survives the receipt merge"
        );
        let extensions = info
            .capabilities
            .extensions
            .expect("a signer session advertises extensions");
        let receipt = extensions
            .get(receipt::EXTENSION_ID)
            .expect("the receipt extension is advertised");
        assert_eq!(
            receipt.get("revision"),
            Some(&Value::String(receipt::EXTENSION_REVISION.to_string()))
        );
    }

    #[test]
    fn get_info_without_signer_advertises_tasks_but_never_receipt() {
        // Adversarial: no signer configured — the receipt
        // extension must NOT be claimed (the server cannot honour
        // it), while the tasks advertisement stands untouched.
        let info = service_with_signer(false).get_info();
        assert!(info.capabilities.supports_tasks());
        let extensions = info
            .capabilities
            .extensions
            .expect("the tasks extension is advertised");
        assert!(
            !extensions.contains_key(receipt::EXTENSION_ID),
            "no signer, no receipt advertisement"
        );
    }
}
