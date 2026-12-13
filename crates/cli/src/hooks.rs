//! Lifecycle hooks (§41 A-level #2, the trust face follows §44 P1): external
//! commands run at a few lifecycle events, fed the event as JSON on stdin.
//! The event set is deliberately small — nine names, of which seven bury in
//! this batch; `permission_denied` and `compact` need runtime-side visibility
//! (the policy and compaction live inside the runtime loop) and are a later
//! small batch, so rules naming them today never fire.
//!
//! Trust follows the source, never the rule (ironclaw's fixed-trust
//! criterion): a rule in a config file is operator-installed and gets the
//! observe sink, plus the deny sink on `tool_pre` only — exit code 2 blocks
//! the tool call and its stderr becomes the refusal the model sees. A rule
//! cannot claim more. Every spawn failure, timeout or non-deny non-zero exit
//! degrades to a tracing warning: a broken hook must never stop the work
//! (fail-open), because the hook is an advisor, not the authority — the
//! permission policy stays exactly what it was.
//!
//! Nothing here runs until a config file installs a rule: an empty rule set
//! is a no-op bus, and an unconfigured workspace pays nothing.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use provider::HookRule;

/// Wall-clock ceiling per hook when the rule does not name one.
const DEFAULT_TIMEOUT_MS: u64 = 5_000;
/// Poll interval while waiting for a hook child.
const WAIT_POLL_MS: u64 = 50;
/// stdin payload ceiling: a pipe nobody drains would block the writer, so
/// oversized payloads drop `tool_input` rather than risk a full pipe.
const PAYLOAD_CEILING_BYTES: usize = 56 * 1024;
/// How much of a hook's stderr a denial carries to the model.
const DENY_MESSAGE_CHARS: usize = 500;
/// How much of a raw (non-JSON) tool input rides in the payload.
const RAW_INPUT_CHARS: usize = 2_000;

/// The events a hook can subscribe to. Mirrors `provider::HOOK_EVENTS`;
/// the config parser already skips unknown names, so parse here is a total
/// mirror kept for direct callers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HookEvent {
    TurnStart,
    TurnEnd,
    ToolPre,
    ToolPost,
    PermissionDenied,
    BudgetStop,
    Compact,
    SessionStart,
    SessionEnd,
}

impl HookEvent {
    fn as_str(self) -> &'static str {
        match self {
            Self::TurnStart => "turn_start",
            Self::TurnEnd => "turn_end",
            Self::ToolPre => "tool_pre",
            Self::ToolPost => "tool_post",
            Self::PermissionDenied => "permission_denied",
            Self::BudgetStop => "budget_stop",
            Self::Compact => "compact",
            Self::SessionStart => "session_start",
            Self::SessionEnd => "session_end",
        }
    }

    fn parse(name: &str) -> Option<Self> {
        match name {
            "turn_start" => Some(Self::TurnStart),
            "turn_end" => Some(Self::TurnEnd),
            "tool_pre" => Some(Self::ToolPre),
            "tool_post" => Some(Self::ToolPost),
            "permission_denied" => Some(Self::PermissionDenied),
            "budget_stop" => Some(Self::BudgetStop),
            "compact" => Some(Self::Compact),
            "session_start" => Some(Self::SessionStart),
            "session_end" => Some(Self::SessionEnd),
            _ => None,
        }
    }
}

/// One installed hook, config resolved with defaults applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct InstalledHook {
    pub event: HookEvent,
    pub command: String,
    pub matcher: Option<String>,
    pub timeout: Duration,
}

/// What one hook run came to. `Denied` only ever applies to `tool_pre`.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Outcome {
    Ok,
    Denied(String),
    Failed(String),
}

/// The bus for one runtime/workspace: parsed rules, spawn on emit. Stateless
/// beyond the rules, so construction sites can rebuild freely (a config hot
/// reload then takes effect on the next build).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct HookBus {
    rules: Vec<InstalledHook>,
}

impl HookBus {
    /// Parse the merged config layers for the workspace at `cwd`. The
    /// testable core is [`from_rules`]; this shell only resolves settings.
    pub(crate) fn for_cwd(cwd: &Path) -> Self {
        let settings = provider::load_merged_settings(cwd, &crate::storage::home_dir());
        Self::from_rules(&settings.hooks.rules)
    }

    /// Install rules from parsed config. Entries naming an unknown event, or
    /// carrying a blank command, are dropped here too, so a direct caller
    /// cannot bypass the parser's validation.
    pub(crate) fn from_rules(rules: &[HookRule]) -> Self {
        let installed = rules
            .iter()
            .filter_map(|rule| {
                let event = HookEvent::parse(rule.event.as_deref().unwrap_or(""))?;
                let command = rule.command.as_deref().map(str::trim).unwrap_or("");
                if command.is_empty() {
                    return None;
                }
                Some(InstalledHook {
                    event,
                    command: command.to_string(),
                    matcher: rule.matcher.clone(),
                    timeout: Duration::from_millis(rule.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS)),
                })
            })
            .collect();
        Self { rules: installed }
    }

    /// Fire-and-forget: run every matching hook, warn on anything that is not
    /// a clean exit. Never returns a denial — observe hooks cannot block.
    pub(crate) fn observe(&self, event: HookEvent, payload: &Value) {
        for rule in self.matching(event, tool_name_of(payload)) {
            if let Outcome::Failed(where_) = self.run(rule, event, payload) {
                tracing::warn!(event = event.as_str(), %where_, "hook failed; ignored");
            }
        }
    }

    /// The `tool_pre` gate: `Err(message)` when a matching hook exits 2 —
    /// the message is the hook's stderr, made for the model to read. Any
    /// other outcome is observe semantics (fail-open).
    pub(crate) fn pre_tool(&self, tool_name: &str, input: &str) -> Result<(), String> {
        let payload = tool_payload(HookEvent::ToolPre, tool_name, Some(input));
        for rule in self.matching(HookEvent::ToolPre, Some(tool_name)) {
            if let Outcome::Denied(message) = self.run(rule, HookEvent::ToolPre, &payload) {
                return Err(message);
            }
        }
        Ok(())
    }

    /// The `tool_post` observation: outcome and wall time, best-effort.
    pub(crate) fn post_tool(&self, tool_name: &str, is_error: bool, duration_ms: u64) {
        let payload = json!({
            "event": HookEvent::ToolPost.as_str(),
            "timestamp_ms": now_ms(),
            "cwd": cwd_string(),
            "tool_name": tool_name,
            "is_error": is_error,
            "duration_ms": duration_ms,
        });
        self.observe(HookEvent::ToolPost, &payload);
    }

    /// `turn_start` with a truncated request preview — the payload should
    /// say what the turn is about without shipping the whole prompt.
    pub(crate) fn turn_started(&self, input_text: &str) {
        let payload = json!({
            "event": HookEvent::TurnStart.as_str(),
            "timestamp_ms": now_ms(),
            "cwd": cwd_string(),
            "input": truncate_chars(input_text.trim(), RAW_INPUT_CHARS),
        });
        self.observe(HookEvent::TurnStart, &payload);
    }

    /// `turn_end` on either exit path: `stop` names the soft landing
    /// (step_budget / token_budget, the KI-015 vocabulary), `error_class`
    /// the failure kind when the turn errored outright.
    pub(crate) fn turn_finished(&self, ok: bool, stop: Option<&str>, interrupted: bool) {
        let payload = json!({
            "event": HookEvent::TurnEnd.as_str(),
            "timestamp_ms": now_ms(),
            "cwd": cwd_string(),
            "ok": ok,
            "stop": stop,
            "interrupted": interrupted,
        });
        self.observe(HookEvent::TurnEnd, &payload);
    }

    /// `budget_stop`: a turn the step or token budget cut short (KI-015).
    pub(crate) fn budget_stopped(&self, stop: &str) {
        let payload = json!({
            "event": HookEvent::BudgetStop.as_str(),
            "timestamp_ms": now_ms(),
            "cwd": cwd_string(),
            "stop": stop,
        });
        self.observe(HookEvent::BudgetStop, &payload);
    }

    /// `session_start` — buried beside the journal's start line, the shared
    /// burying point the §41 design calls one burial, two consumers.
    pub(crate) fn session_started(&self, model: &str, cwd: &Path) {
        let payload = json!({
            "event": HookEvent::SessionStart.as_str(),
            "timestamp_ms": now_ms(),
            "cwd": cwd.display().to_string(),
            "model": model,
        });
        self.observe(HookEvent::SessionStart, &payload);
    }

    /// `session_end`; `saved` says whether the exit path got the snapshot
    /// written before the process went away.
    pub(crate) fn session_ended(&self, saved: bool, cwd: &Path) {
        let payload = json!({
            "event": HookEvent::SessionEnd.as_str(),
            "timestamp_ms": now_ms(),
            "cwd": cwd.display().to_string(),
            "saved": saved,
        });
        self.observe(HookEvent::SessionEnd, &payload);
    }

    /// Rules that fire for `event`, narrowed by the tool matcher when the
    /// caller is a tool event.
    fn matching(&self, event: HookEvent, tool_name: Option<&str>) -> Vec<&InstalledHook> {
        self.rules
            .iter()
            .filter(|rule| rule.event == event)
            .filter(|rule| match (&rule.matcher, tool_name) {
                (Some(matcher), Some(name)) => matcher == name,
                (Some(_), None) => false,
                (None, _) => true,
            })
            .collect()
    }

    /// Run one hook: spawn through the bash tool's shell contract, feed the
    /// payload on stdin, wait out the rule's ceiling. The outcome decides the
    /// sink: exit 2 denies (stderr is the message), anything else observes.
    fn run(&self, rule: &InstalledHook, event: HookEvent, payload: &Value) -> Outcome {
        let mut payload_value = payload.clone();
        cap_payload(&mut payload_value);
        let body = serde_json::to_string(&payload_value).unwrap_or_default();
        let (program, args) = runtime::resolve_shell(
            std::env::var("HEARTFLOW_SHELL").ok().as_deref(),
            cfg!(windows),
        );
        let mut child = match Command::new(&program)
            .args(args)
            .arg(&rule.command)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
        {
            Ok(child) => child,
            Err(error) => return Outcome::Failed(format!("spawn failed: {error}")),
        };
        // The writer end goes away on failure (child exited first, pipe full
        // after the ceiling cap) — a half-written payload is the child's
        // problem, never ours.
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(body.as_bytes());
        }
        // Drain stderr on a thread: a chatty hook must not fill the pipe and
        // deadlock the wait below.
        let drainer = child.stderr.take().map(|mut pipe| {
            std::thread::spawn(move || {
                let mut buffer = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    match pipe.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) if buffer.len() < 64 * 1024 => buffer.extend_from_slice(&chunk[..n]),
                        Ok(_) => {}
                    }
                }
                buffer
            })
        });
        let deadline = Instant::now() + rule.timeout;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Some(status),
                Ok(None) if Instant::now() >= deadline => break None,
                Ok(None) => std::thread::sleep(Duration::from_millis(WAIT_POLL_MS)),
                Err(error) => return Outcome::Failed(format!("wait failed: {error}")),
            }
        };
        let status = match status {
            Some(status) => status,
            None => {
                let _ = child.kill();
                let _ = child.wait();
                return Outcome::Failed(format!("timed out after {}ms", rule.timeout.as_millis()));
            }
        };
        let stderr = drainer
            .and_then(|handle| handle.join().ok())
            .map(|buffer| String::from_utf8_lossy(&buffer).to_string())
            .unwrap_or_default();
        match (status.code(), event) {
            (Some(2), HookEvent::ToolPre) => {
                Outcome::Denied(truncate_chars(stderr.trim(), DENY_MESSAGE_CHARS))
            }
            _ => {
                if !status.success() {
                    tracing::warn!(
                        event = event.as_str(),
                        code = status.code(),
                        "hook exited non-zero; ignored"
                    );
                }
                Outcome::Ok
            }
        }
    }
}

fn tool_name_of(payload: &Value) -> Option<&str> {
    payload.get("tool_name").and_then(Value::as_str)
}

fn tool_payload(event: HookEvent, tool_name: &str, input: Option<&str>) -> Value {
    let input_value = match input {
        Some(raw) => match serde_json::from_str::<Value>(raw) {
            Ok(parsed) => parsed,
            Err(_) => Value::String(truncate_chars(raw, RAW_INPUT_CHARS)),
        },
        None => Value::Null,
    };
    json!({
        "event": event.as_str(),
        "timestamp_ms": now_ms(),
        "cwd": cwd_string(),
        "tool_name": tool_name,
        "tool_input": input_value,
    })
}

/// Drop `tool_input` when the serialized payload would risk filling a pipe
/// nobody drains fast enough; everything else stays.
fn cap_payload(payload: &mut Value) {
    let size = serde_json::to_string(payload)
        .map(|text| text.len())
        .unwrap_or(0);
    if size <= PAYLOAD_CEILING_BYTES {
        return;
    }
    if let Some(tool) = payload.get_mut("tool_input") {
        *tool = Value::String("<payload too large; omitted>".to_string());
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn cwd_string() -> String {
    std::env::current_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .display()
        .to_string()
}

fn truncate_chars(text: &str, cap: usize) -> String {
    if text.chars().count() <= cap {
        return text.to_string();
    }
    let cut: String = text.chars().take(cap).collect();
    format!("{cut}…")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn rule(event: &str, command: &str) -> HookRule {
        HookRule {
            event: Some(event.to_string()),
            command: Some(command.to_string()),
            matcher: None,
            timeout_ms: None,
        }
    }

    fn matched_rule(event: &str, command: &str, matcher: &str) -> HookRule {
        HookRule {
            event: Some(event.to_string()),
            command: Some(command.to_string()),
            matcher: Some(matcher.to_string()),
            timeout_ms: None,
        }
    }

    /// stdin capture: write everything the hook receives to the marker file.
    fn capture_command(marker: &Path) -> String {
        if cfg!(windows) {
            format!(
                r#"$input | Out-File -Encoding utf8 -FilePath '{}'"#,
                marker.display()
            )
        } else {
            format!(r#"cat > '{}'"#, marker.display())
        }
    }

    fn sleep_command(seconds: u32) -> String {
        if cfg!(windows) {
            format!("Start-Sleep -Seconds {seconds}")
        } else {
            format!("sleep {seconds}")
        }
    }

    fn exit_stderr_command(code: i32, message: &str) -> String {
        if cfg!(windows) {
            format!("$host.ui.WriteErrorLine('{message}'); exit {code}")
        } else {
            format!("echo '{message}' >&2; exit {code}")
        }
    }

    fn temp_dir(tag: &str) -> PathBuf {
        // The thread name is deliberately not part of the path: test thread
        // names carry `::`, which no Windows path component may contain.
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "hf-hooks-{}-{tag}-{}",
            std::process::id(),
            SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");
        dir
    }

    #[test]
    fn unknown_events_and_empty_commands_never_install() {
        let rules = vec![
            rule("tool_pre", "echo hi"),
            rule("martian_landing", "echo hi"),
            rule("tool_post", "  "),
            HookRule::default(),
        ];
        let bus = HookBus::from_rules(&rules);
        assert_eq!(bus.rules.len(), 1, "{bus:?}");
        assert_eq!(bus.rules[0].event, HookEvent::ToolPre);
    }

    #[test]
    fn observe_delivers_the_payload_as_json_on_stdin() {
        let dir = temp_dir("observe");
        let marker = dir.join("payload.json");
        let bus = HookBus::from_rules(&[rule("turn_start", &capture_command(&marker))]);
        bus.observe(
            HookEvent::TurnStart,
            &json!({"event": "turn_start", "timestamp_ms": 1, "cwd": ".", "tool_name": null, "tool_input": null}),
        );
        let body = fs::read_to_string(&marker).unwrap_or_default();
        assert!(body.contains("\"event\":\"turn_start\""), "{body}");
        assert!(body.contains("timestamp_ms"), "{body}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn no_matching_rule_means_no_spawn_at_all() {
        let dir = temp_dir("nos_spawn");
        let marker = dir.join("payload.json");
        let bus = HookBus::from_rules(&[rule("turn_end", &capture_command(&marker))]);
        bus.observe(
            HookEvent::TurnStart,
            &json!({"event": "turn_start", "timestamp_ms": 1}),
        );
        assert!(!marker.exists(), "a non-matching rule must not spawn");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_matcher_narrows_tool_events_by_name() {
        let dir = temp_dir("matcher");
        let marker = dir.join("payload.json");
        let bus =
            HookBus::from_rules(&[matched_rule("tool_pre", &capture_command(&marker), "bash")]);
        // The capture command exits 0, so the matched tool passes the gate —
        // and the marker proves the hook actually spawned.
        assert!(bus.pre_tool("bash", "{}").is_ok());
        assert!(marker.exists(), "matched tool must fire");
        fs::remove_file(&marker).expect("clean");
        assert!(!bus.pre_tool("read_file", "{}").is_err());
        assert!(!marker.exists(), "unmatched tool must not fire");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn exit_two_on_tool_pre_denies_with_stderr_as_the_message() {
        let bus = HookBus::from_rules(&[rule(
            "tool_pre",
            &exit_stderr_command(2, "blocked by audit policy"),
        )]);
        let error = bus.pre_tool("bash", "{}").expect_err("exit 2 denies");
        assert!(error.contains("blocked by audit policy"), "{error}");
    }

    #[test]
    fn other_nonzero_exits_fail_open() {
        let bus =
            HookBus::from_rules(&[rule("tool_pre", &exit_stderr_command(1, "just a warning"))]);
        assert!(bus.pre_tool("bash", "{}").is_ok(), "exit 1 never denies");
        // The same exit code denies nothing on observe events either.
        bus.observe(HookEvent::TurnEnd, &json!({"event": "turn_end"}));
    }

    #[test]
    fn a_hung_hook_is_killed_at_the_ceiling_and_fail_open() {
        let rules = vec![HookRule {
            event: Some("tool_pre".to_string()),
            command: Some(sleep_command(30)),
            matcher: None,
            timeout_ms: Some(300),
        }];
        let started = Instant::now();
        let bus = HookBus::from_rules(&rules);
        assert!(bus.pre_tool("bash", "{}").is_ok(), "timeout fails open");
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "the ceiling, not the sleep, bounds the wait"
        );
    }

    #[test]
    fn oversized_tool_input_is_dropped_not_deadlocked() {
        let dir = temp_dir("cap");
        let marker = dir.join("payload.json");
        let bus = HookBus::from_rules(&[rule("tool_pre", &capture_command(&marker))]);
        let huge = "x".repeat(200_000);
        let input = format!(r#"{{"content": "{huge}"}}"#);
        assert!(bus.pre_tool("bash", &input).is_ok());
        let body = fs::read_to_string(&marker).unwrap_or_default();
        assert!(
            body.contains("payload too large"),
            "the oversized input is replaced: {} bytes",
            body.len()
        );
        assert!(body.len() < PAYLOAD_CEILING_BYTES * 2, "{}", body.len());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn post_tool_and_the_empty_bus_cost_nothing() {
        let empty = HookBus::default();
        assert!(empty.rules.is_empty());
        empty.observe(HookEvent::SessionStart, &json!({"event": "session_start"}));
        empty.post_tool("bash", true, 12);
        assert!(empty.pre_tool("bash", "{}").is_ok());
    }
}
