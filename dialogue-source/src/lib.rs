//! `ache-dialogue-source` — the dialogue/stage event source (P2).
//!
//! A satellite beside the companion, never inside the ache server.
//! It consumes the conversational turn loop's discrete moments
//! (user spoke, reply delivered, stage transition — the F2 turn-loop
//! moments of the T0 census) and emits `ache.game/v1` events over
//! the game socket as one pre-registered source:
//!
//! - `pulse` named `reply.delivered` on reply delivery, carrying the
//!   character's current stage level, shaped to
//!   [`REPLY_PULSE_DURATION_MS`];
//! - `set` named `stage` holding the character's current stage
//!   level on every stage transition (and, in live socket mode,
//!   refreshed inside ache's 500 ms silence window).
//!
//! Stage state lives here, companion-side: this source owns which
//! stage the character is in and emits that stage's level. It does
//! not decide intensities — event values are the stage levels
//! below, mappings in ache's config cap them, and ache's `decide()`
//! gates every emission. Gain and ceiling are ache config's, never
//! this satellite's options.
//!
//! The stage vocabulary is ache's existing five-stage arc — the
//! arc every `ache.pattern/v1` character profile is authored from
//! (composed → warming → aroused → peak → afterglow). No parallel
//! vocabulary is invented here.
//!
//! Provenance: the turn-loop moment shape (user spoke → reply →
//! reply delivered, half-duplex) is adapted from Project Riko
//! (rayenfeng/riko_project), MIT, © 2025 Rayen Feng, credited as
//! the behaviour specification. The estate code is estate-authored
//! Rust at ache's seams; see this crate's README for the ledger.

/// The spec identifier every emitted event carries.
pub const SPEC: &str = "ache.game/v1";
/// Default pre-registered source id (must match ache config).
pub const DEFAULT_SOURCE: &str = "lana-dialogue";
/// Event name of the held stage channel.
pub const STAGE_EVENT: &str = "stage";
/// Event name of the reply-delivery pulse.
pub const REPLY_EVENT: &str = "reply.delivered";
/// Shaped duration of a reply pulse, milliseconds.
pub const REPLY_PULSE_DURATION_MS: u64 = 300;
/// Live-mode refresh interval for the held stage channel,
/// milliseconds: inside ache's 500 ms silence-decay window.
pub const REFRESH_MS: u64 = 250;

/// One stage of ache's five-stage arc, with its level.
///
/// Levels are anchored in Lana's canon profile
/// (`examples/characters/lana.json`, Kama PROFILES §13): the
/// profile's block tops/bottoms span 12..=95 across the arc —
/// opening held band 25..=35 (Lush worn from the first frame,
/// top 35; Domi sine bottom 30; Osci sine bottom 25), mid-build
/// ~50 (sine tops 60/65 over bottoms 35/40), upper build 80..=85,
/// peak = the profile's own maximum top 95 (Domi lead square),
/// release/afterglow falling to 12..=30 (final square top 12).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Composed,
    Warming,
    Aroused,
    Peak,
    Afterglow,
}

impl Stage {
    pub fn parse(text: &str) -> Option<Stage> {
        match text {
            "composed" => Some(Stage::Composed),
            "warming" => Some(Stage::Warming),
            "aroused" => Some(Stage::Aroused),
            "peak" => Some(Stage::Peak),
            "afterglow" => Some(Stage::Afterglow),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Stage::Composed => "composed",
            Stage::Warming => "warming",
            Stage::Aroused => "aroused",
            Stage::Peak => "peak",
            Stage::Afterglow => "afterglow",
        }
    }

    /// The stage's level, in milli (0..=1000).
    pub fn level_milli(self) -> u32 {
        match self {
            Stage::Composed => 250,
            Stage::Warming => 500,
            Stage::Aroused => 750,
            Stage::Peak => 950,
            Stage::Afterglow => 150,
        }
    }
}

/// Format a milli value as the shortest exact JSON number
/// (250 → `0.25`, 500 → `0.5`, 1000 → `1`).
pub fn format_milli(milli: u32) -> String {
    debug_assert!(milli <= 1000);
    if milli == 1000 {
        return "1".to_string();
    }
    let frac = format!("{milli:03}");
    let frac = frac.trim_end_matches('0');
    if frac.is_empty() {
        "0".to_string()
    } else {
        format!("0.{frac}")
    }
}

/// One discrete turn-loop moment from a script.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Moment {
    /// The user spoke (push-to-talk window closed). Consumed; no
    /// event of its own — a stage change is its own moment.
    UserSpoke,
    /// Her reply was delivered (playback completed). One pulse.
    ReplyDelivered,
    /// The character's stage changed to the carried stage.
    StageTransition(Stage),
}

/// One scripted moment: `{"at_ms":N,"moment":"...","stage":"..."}`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScriptedMoment {
    pub at_ms: u64,
    pub moment: Moment,
}

/// A script parse/validation failure, named.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScriptError(pub String);

impl std::fmt::Display for ScriptError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for ScriptError {}

fn err(name: &str, detail: &str) -> ScriptError {
    ScriptError(format!("{name}: {detail}"))
}

/// Extract one `"key": value` field's raw value text from a flat
/// JSON object line. The script grammar is deliberately tiny: one
/// flat object per line, string or unsigned-integer values only.
fn field<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let pat = format!("\"{key}\"");
    let at = line.find(&pat)? + pat.len();
    let rest = line[at..].trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    if let Some(s) = rest.strip_prefix('"') {
        let end = s.find('"')?;
        Some(&s[..end])
    } else {
        let end = rest
            .find(|c: char| !(c.is_ascii_digit()))
            .unwrap_or(rest.len());
        if end == 0 {
            None
        } else {
            Some(&rest[..end])
        }
    }
}

/// Parse one script line. Blank lines and `#` comments are skipped
/// (`Ok(None)`).
pub fn parse_moment_line(line: &str) -> Result<Option<ScriptedMoment>, ScriptError> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return Ok(None);
    }
    if !line.starts_with('{') || !line.ends_with('}') {
        return Err(err("script_malformed", "line is not a flat JSON object"));
    }
    let at_ms: u64 = field(line, "at_ms")
        .and_then(|v| v.parse().ok())
        .ok_or_else(|| err("script_malformed", "at_ms missing or not an unsigned integer"))?;
    let moment = field(line, "moment")
        .ok_or_else(|| err("script_malformed", "moment missing"))?;
    let moment = match moment {
        "user_spoke" => Moment::UserSpoke,
        "reply_delivered" => Moment::ReplyDelivered,
        "stage_transition" => {
            let stage = field(line, "stage")
                .ok_or_else(|| err("script_malformed", "stage_transition needs a stage"))?;
            let stage = Stage::parse(stage)
                .ok_or_else(|| err("unknown_stage", &format!("{stage:?} is not a stage")))?;
            Moment::StageTransition(stage)
        }
        other => return Err(err("unknown_moment", &format!("{other:?} is not a moment"))),
    };
    Ok(Some(ScriptedMoment { at_ms, moment }))
}

/// Parse a whole script. `at_ms` must be strictly increasing —
/// the wire's `t_ms` law restated at the script surface, refused
/// here rather than at ache.
pub fn parse_script(text: &str) -> Result<Vec<ScriptedMoment>, ScriptError> {
    let mut moments = Vec::new();
    let mut last: Option<u64> = None;
    for line in text.lines() {
        if let Some(m) = parse_moment_line(line)? {
            if let Some(prev) = last {
                if m.at_ms <= prev {
                    return Err(err(
                        "script_not_monotonic",
                        &format!("at_ms {} does not follow {prev}", m.at_ms),
                    ));
                }
            }
            last = Some(m.at_ms);
            moments.push(m);
        }
    }
    if moments.is_empty() {
        return Err(err("script_empty", "no moments in script"));
    }
    Ok(moments)
}

/// The companion-side stage machine: owns the current stage,
/// applies moments, and renders the events each moment produces.
/// Pure over the moment stream — the same script renders the same
/// event stream, byte for byte.
#[derive(Clone, Debug)]
pub struct DialogueSource {
    source: String,
    stage: Stage,
}

impl DialogueSource {
    pub fn new(source: &str) -> DialogueSource {
        DialogueSource {
            source: source.to_string(),
            stage: Stage::Composed,
        }
    }

    pub fn stage(&self) -> Stage {
        self.stage
    }

    fn event(&self, kind: &str, name: &str, milli: u32, t_ms: u64, duration_ms: Option<u64>) -> String {
        let base = format!(
            "{{\"spec\":\"{SPEC}\",\"source\":\"{}\",\"kind\":\"{kind}\",\"name\":\"{name}\",\"value\":{},\"t_ms\":{t_ms}",
            self.source,
            format_milli(milli)
        );
        match duration_ms {
            Some(ms) => format!("{base},\"duration_ms\":{ms}}}"),
            None => format!("{base}}}"),
        }
    }

    /// The held-stage `set` line for the current stage at `t_ms`.
    pub fn stage_set_line(&self, t_ms: u64) -> String {
        self.event("set", STAGE_EVENT, self.stage.level_milli(), t_ms, None)
    }

    /// Apply one moment at its `t_ms`; returns the event lines it
    /// produces (zero or one).
    pub fn apply(&mut self, moment: Moment, t_ms: u64) -> Vec<String> {
        match moment {
            Moment::UserSpoke => Vec::new(),
            Moment::ReplyDelivered => vec![self.event(
                "pulse",
                REPLY_EVENT,
                self.stage.level_milli(),
                t_ms,
                Some(REPLY_PULSE_DURATION_MS),
            )],
            Moment::StageTransition(stage) => {
                self.stage = stage;
                vec![self.stage_set_line(t_ms)]
            }
        }
    }
}

/// Render a whole script to its event stream (the `--out` shape):
/// one JSON object per line, `t_ms` = each moment's `at_ms`.
pub fn render_stream(source: &str, moments: &[ScriptedMoment]) -> String {
    let mut dialogue = DialogueSource::new(source);
    let mut out = String::new();
    for m in moments {
        for line in dialogue.apply(m.moment, m.at_ms) {
            out.push_str(&line);
            out.push('\n');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stage_levels_are_the_canon_anchored_arc() {
        assert_eq!(Stage::Composed.level_milli(), 250);
        assert_eq!(Stage::Warming.level_milli(), 500);
        assert_eq!(Stage::Aroused.level_milli(), 750);
        assert_eq!(Stage::Peak.level_milli(), 950);
        assert_eq!(Stage::Afterglow.level_milli(), 150);
        for s in ["composed", "warming", "aroused", "peak", "afterglow"] {
            assert_eq!(Stage::parse(s).unwrap().name(), s);
        }
        assert!(Stage::parse("ecstatic").is_none());
    }

    #[test]
    fn milli_formatting_is_exact() {
        assert_eq!(format_milli(0), "0");
        assert_eq!(format_milli(150), "0.15");
        assert_eq!(format_milli(250), "0.25");
        assert_eq!(format_milli(500), "0.5");
        assert_eq!(format_milli(950), "0.95");
        assert_eq!(format_milli(1000), "1");
    }

    const SCRIPT: &str = "\
{\"at_ms\": 100, \"moment\": \"stage_transition\", \"stage\": \"warming\"}
{\"at_ms\": 400, \"moment\": \"user_spoke\"}
{\"at_ms\": 900, \"moment\": \"reply_delivered\"}
{\"at_ms\": 1500, \"moment\": \"stage_transition\", \"stage\": \"aroused\"}
{\"at_ms\": 2100, \"moment\": \"reply_delivered\"}
";

    #[test]
    fn script_renders_the_exact_event_stream() {
        let moments = parse_script(SCRIPT).unwrap();
        let stream = render_stream("lana-dialogue", &moments);
        let lines: Vec<&str> = stream.lines().collect();
        assert_eq!(
            lines,
            vec![
                r#"{"spec":"ache.game/v1","source":"lana-dialogue","kind":"set","name":"stage","value":0.5,"t_ms":100}"#,
                r#"{"spec":"ache.game/v1","source":"lana-dialogue","kind":"pulse","name":"reply.delivered","value":0.5,"t_ms":900,"duration_ms":300}"#,
                r#"{"spec":"ache.game/v1","source":"lana-dialogue","kind":"set","name":"stage","value":0.75,"t_ms":1500}"#,
                r#"{"spec":"ache.game/v1","source":"lana-dialogue","kind":"pulse","name":"reply.delivered","value":0.75,"t_ms":2100,"duration_ms":300}"#,
            ]
        );
    }

    #[test]
    fn one_reply_moment_is_exactly_one_pulse() {
        let moments = parse_script(SCRIPT).unwrap();
        let stream = render_stream("lana-dialogue", &moments);
        assert_eq!(stream.matches("\"kind\":\"pulse\"").count(), 2);
        assert_eq!(stream.matches("reply.delivered").count(), 2);
    }

    #[test]
    fn render_is_deterministic() {
        let moments = parse_script(SCRIPT).unwrap();
        assert_eq!(
            render_stream("lana-dialogue", &moments),
            render_stream("lana-dialogue", &moments)
        );
    }

    #[test]
    fn bad_scripts_are_refused_by_name() {
        assert!(
            parse_script("{\"at_ms\": 5, \"moment\": \"teleport\"}")
                .unwrap_err()
                .0
                .starts_with("unknown_moment")
        );
        assert!(
            parse_script("{\"at_ms\": 5, \"moment\": \"stage_transition\", \"stage\": \"ecstatic\"}")
                .unwrap_err()
                .0
                .starts_with("unknown_stage")
        );
        assert!(
            parse_script(
                "{\"at_ms\": 5, \"moment\": \"user_spoke\"}\n{\"at_ms\": 5, \"moment\": \"user_spoke\"}"
            )
            .unwrap_err()
            .0
            .starts_with("script_not_monotonic")
        );
        assert!(parse_script("").unwrap_err().0.starts_with("script_empty"));
        assert!(
            parse_script("not json").unwrap_err().0.starts_with("script_malformed")
        );
    }
}
