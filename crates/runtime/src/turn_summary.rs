//! Deterministic per-turn summaries (roadmap §26 P2.7/P2.8).
//!
//! A brief summary is a *structured projection* of one finished turn, built
//! only from facts already in the transcript: the user's opening request, the
//! tool calls the model made, their results, the remaining todo items, and
//! the assistant's final conclusion. No extra model call, no invention, and
//! never a write into `AGENTS.md` / `MEMORY.md` — those are operator-owned and
//! only the user may approve a change there.
//!
//! Records are stamped into the session snapshot by the save path and
//! restored on runtime build (the same shared-state pattern as the task
//! ledger). The newest few render into a short "already done, do not redo"
//! section for fresh contexts; the renderer caps both count and size so a
//! long session cannot slowly crowd out the current request.

use serde::{Deserialize, Serialize};

use crate::compact::truncate_chars;
use crate::conversation::{TurnStop, TurnSummary};
use crate::session::{ContentBlock, MessageRole, TaskState};

/// Cap on records carried in a session. Old entries are dropped by time, not
/// summarized into each other — "summary of summaries" is explicitly out.
const MAX_RECORDS: usize = 20;
/// Newest records injected into a fresh context (§26 P2.8 recommendation ≤5).
const MAX_INJECT: usize = 5;
/// Per-field character caps; together they keep one rendered record ≤1KB.
const GOAL_CHARS: usize = 160;
const PATH_CHARS: usize = 120;
const COMMAND_CHARS: usize = 120;
const NEXT_CHARS: usize = 240;
const MAX_PATHS: usize = 12;
const MAX_COMMANDS: usize = 8;
const MAX_OPEN: usize = 8;

/// One finished turn, reduced to durable facts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnSummaryRecord {
    /// Creation time (ms since epoch), used for ordering and TTL eviction.
    #[serde(default)]
    pub at: u64,
    /// The request that opened the turn, truncated.
    pub goal: String,
    /// Paths the turn's write tools touched (from tool inputs, not guessed).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changed: Vec<String>,
    /// Commands run with their pass/fail verdict, e.g. `cargo test (ok)`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub commands: Vec<String>,
    /// Todo items left unfinished at turn end.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub open: Vec<String>,
    /// The assistant's final conclusion, or a failure marker.
    #[serde(default)]
    pub next: String,
}

/// Pull a short path out of a tool's JSON input. Write tools use `path`;
/// `apply_patch` nests paths under `changes[].path`. Absent or malformed input
/// yields nothing — a summary never guesses a file the transcript didn't name.
fn paths_from_input(input: &str) -> Vec<String> {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(input) else {
        return Vec::new();
    };
    let mut paths = Vec::new();
    if let Some(path) = value.get("path").and_then(serde_json::Value::as_str) {
        paths.push(path.to_string());
    }
    if let Some(changes) = value.get("changes").and_then(serde_json::Value::as_array) {
        for change in changes {
            if let Some(path) = change.get("path").and_then(serde_json::Value::as_str) {
                paths.push(path.to_string());
            }
        }
    }
    paths
}

/// The command string from a `bash` tool call's JSON input.
fn command_from_input(input: &str) -> Option<String> {
    let value = serde_json::from_str::<serde_json::Value>(input).ok()?;
    value
        .get("command")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(|text| truncate_chars(text, COMMAND_CHARS))
}

/// Push a value into a bounded, de-duplicated list.
fn push_capped(target: &mut Vec<String>, value: String, cap: usize) {
    if target.len() >= cap || target.iter().any(|existing| existing == &value) {
        return;
    }
    target.push(value);
}

/// Build a brief record from one finished turn. Every field is traceable to
/// `summary`'s messages or the supplied request/task state.
#[must_use]
pub fn build_brief_record(
    request: &str,
    summary: &TurnSummary,
    tasks: &TaskState,
    at: u64,
) -> TurnSummaryRecord {
    let goal = truncate_chars(request.trim(), GOAL_CHARS);

    let mut changed = Vec::new();
    // Map tool_use id -> the short label we want on its result, so commands
    // carry a verdict without re-reading the (large) result body.
    let mut labels: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    for message in &summary.assistant_messages {
        for block in &message.blocks {
            if let ContentBlock::ToolUse { id, name, input } = block {
                if matches!(name.as_str(), "write_file" | "edit_file" | "apply_patch") {
                    for path in paths_from_input(input) {
                        push_capped(&mut changed, truncate_chars(&path, PATH_CHARS), MAX_PATHS);
                    }
                } else if name == "bash" {
                    if let Some(command) = command_from_input(input) {
                        // `labels` holds the bare command; the verdict is
                        // appended when its ToolResult arrives below.
                        labels.insert(id.clone(), command);
                    }
                }
            }
        }
    }

    let mut commands = Vec::new();
    for message in summary
        .tool_results
        .iter()
        .chain(summary.assistant_messages.iter())
    {
        for block in &message.blocks {
            if let ContentBlock::ToolResult {
                tool_use_id,
                tool_name,
                is_error,
                ..
            } = block
            {
                if tool_name == "bash" {
                    let verdict = if *is_error { "error" } else { "ok" };
                    let command = labels
                        .get(tool_use_id)
                        .cloned()
                        .unwrap_or_else(|| "bash".to_string());
                    push_capped(
                        &mut commands,
                        truncate_chars(&format!("{command} ({verdict})"), COMMAND_CHARS + 10),
                        MAX_COMMANDS,
                    );
                }
            }
        }
    }

    let mut open = Vec::new();
    for entry in tasks.open_items() {
        push_capped(
            &mut open,
            truncate_chars(&entry.content, PATH_CHARS),
            MAX_OPEN,
        );
    }

    let conclusion = summary
        .assistant_messages
        .iter()
        .rev()
        .find(|message| message.role == MessageRole::Assistant)
        .and_then(|message| {
            message.blocks.iter().find_map(|block| match block {
                ContentBlock::Text { text } if !text.trim().is_empty() => {
                    Some(truncate_chars(text.trim(), NEXT_CHARS))
                }
                _ => None,
            })
        })
        .unwrap_or_else(|| "(no concluding text)".to_string());
    // A budget stop is a fact about the whole turn, not only about its last
    // message: a resumed session reading "Recent work" has to see that the
    // turn was cut, or it takes a half-finished task for a finished one.
    let next = match summary.stop {
        TurnStop::Completed => conclusion,
        TurnStop::StepBudget { max } => {
            format!("[stopped by the step budget, {max}/{max} steps] {conclusion}")
        }
        TurnStop::TokenBudget { budget } => {
            format!("[stopped by the turn token budget, {budget} tokens] {conclusion}")
        }
    };

    TurnSummaryRecord {
        at,
        goal,
        changed,
        commands,
        open,
        next,
    }
}

/// Append a record, evicting the oldest when the cap is reached. If two
/// identical records arrive back-to-back (an empty no-op turn), keep one.
pub fn push_record(records: &mut Vec<TurnSummaryRecord>, record: TurnSummaryRecord) {
    if records.last() == Some(&record) {
        return;
    }
    records.push(record);
    if records.len() > MAX_RECORDS {
        let excess = records.len() - MAX_RECORDS;
        records.drain(..excess);
    }
}

/// Render one record as a human-readable block (`brief`). The caller prints
/// this before persisting, so the summary is visible and inspectable.
#[must_use]
pub fn render_brief(record: &TurnSummaryRecord) -> String {
    let mut lines = vec![format!("Goal: {}", record.goal)];
    if !record.changed.is_empty() {
        lines.push(format!("Changed: {}", record.changed.join(", ")));
    }
    if !record.commands.is_empty() {
        lines.push(format!("Ran: {}", record.commands.join("; ")));
    }
    if !record.open.is_empty() {
        lines.push(format!("Open: {}", record.open.join("; ")));
    }
    lines.push(format!("Next: {}", record.next));
    lines.join("\n")
}

/// The fresh-context section built from the newest records. Returns `None`
/// when there is nothing to inject, so an untouched session keeps its bytes.
#[must_use]
pub fn recent_section(records: &[TurnSummaryRecord]) -> Option<String> {
    if records.is_empty() {
        return None;
    }
    let newest = records.len().saturating_sub(MAX_INJECT);
    let mut blocks = Vec::new();
    for record in &records[newest..] {
        blocks.push(render_brief(record));
    }
    Some(format!(
        "Recent work (already done, do not redo):\n{}",
        blocks.join("\n\n")
    ))
}

#[cfg(test)]
mod tests {
    use super::{build_brief_record, push_record, recent_section, render_brief, MAX_RECORDS};
    use crate::conversation::TurnStop;
    use crate::session::{ContentBlock, ConversationMessage, MessageRole, TaskEntry, TaskState};
    use crate::usage::TokenUsage;
    use crate::TurnSummary;

    fn tool_use(id: &str, name: &str, input: &str) -> ConversationMessage {
        ConversationMessage {
            role: MessageRole::Assistant,
            blocks: vec![ContentBlock::ToolUse {
                id: id.to_string(),
                name: name.to_string(),
                input: input.to_string(),
            }],
            usage: None,
            pinned: false,
            protected: false,
        }
    }

    fn tool_result(id: &str, name: &str, is_error: bool) -> ConversationMessage {
        ConversationMessage {
            role: MessageRole::Tool,
            blocks: vec![ContentBlock::ToolResult {
                tool_use_id: id.to_string(),
                tool_name: name.to_string(),
                output: String::new(),
                is_error,
            }],
            usage: None,
            pinned: false,
            protected: false,
        }
    }

    fn summary(
        assistant: Vec<ConversationMessage>,
        results: Vec<ConversationMessage>,
    ) -> TurnSummary {
        TurnSummary {
            assistant_messages: assistant,
            tool_results: results,
            iterations: 1,
            continuations: 0,
            stop: TurnStop::Completed,
            turn_usage: TokenUsage::default(),
            duration_ms: 100,
            tool_time_ms: 50,
        }
    }

    #[test]
    fn brief_record_uses_only_transcript_facts() {
        let assistant = vec![
            tool_use(
                "w1",
                "write_file",
                r#"{"path":"src/main.rs","content":"x"}"#,
            ),
            tool_use("b1", "bash", r#"{"command":"cargo test -p heartflow"}"#),
            ConversationMessage {
                role: MessageRole::Assistant,
                blocks: vec![ContentBlock::Text {
                    text: "All tests pass; next is the docs sync.".to_string(),
                }],
                usage: None,
                pinned: false,
                protected: false,
            },
        ];
        let results = vec![tool_result("b1", "bash", false)];
        let tasks = TaskState {
            request_id: "r1".to_string(),
            items: vec![TaskEntry {
                id: "t1".to_string(),
                content: "sync docs".to_string(),
                status: "pending".to_string(),
                request_id: "r1".to_string(),
            }],
        };
        let record = build_brief_record(
            "Ship the turn summary",
            &summary(assistant, results),
            &tasks,
            42,
        );
        assert_eq!(record.at, 42);
        assert_eq!(record.goal, "Ship the turn summary");
        assert_eq!(record.changed, vec!["src/main.rs".to_string()]);
        assert_eq!(
            record.commands,
            vec!["cargo test -p heartflow (ok)".to_string()]
        );
        assert_eq!(record.open, vec!["sync docs".to_string()]);
        assert!(record.next.contains("docs sync"));
        let rendered = render_brief(&record);
        assert!(rendered.contains("Goal: Ship the turn summary"));
        assert!(rendered.len() < 1024);
    }

    /// KI-015: a turn cut by a budget must read as cut in "Recent work", or a
    /// resumed session takes a half-finished task for a finished one.
    #[test]
    fn budget_stopped_turn_is_marked_in_the_record() {
        let text = ConversationMessage {
            role: MessageRole::Assistant,
            blocks: vec![ContentBlock::Text {
                text: "Half done.".to_string(),
            }],
            usage: None,
            pinned: false,
            protected: false,
        };
        let tasks = TaskState {
            request_id: "r1".to_string(),
            items: Vec::new(),
        };
        let mut cut = summary(vec![text.clone()], Vec::new());
        cut.stop = TurnStop::StepBudget { max: 64 };
        let record = build_brief_record("Write the doc", &cut, &tasks, 1);
        assert_eq!(
            record.next,
            "[stopped by the step budget, 64/64 steps] Half done."
        );
        cut.stop = TurnStop::TokenBudget { budget: 5_000 };
        let record = build_brief_record("Write the doc", &cut, &tasks, 1);
        assert_eq!(
            record.next,
            "[stopped by the turn token budget, 5000 tokens] Half done."
        );
        // A turn that ended on its own carries no marker.
        let record =
            build_brief_record("Write the doc", &summary(vec![text], Vec::new()), &tasks, 1);
        assert_eq!(record.next, "Half done.");
    }

    #[test]
    fn recent_section_caps_count_and_skips_empty() {
        assert_eq!(recent_section(&[]), None);
        let mut records = Vec::new();
        for index in 0..12 {
            push_record(
                &mut records,
                crate::TurnSummaryRecord {
                    at: index,
                    goal: format!("task {index}"),
                    changed: Vec::new(),
                    commands: Vec::new(),
                    open: Vec::new(),
                    next: String::new(),
                },
            );
        }
        assert_eq!(records.len(), 12);
        let section = recent_section(&records).expect("non-empty");
        assert!(section.contains("task 7"));
        assert!(!section.contains("task 6"));
        assert!(section.starts_with("Recent work (already done, do not redo):"));
    }

    #[test]
    fn records_are_bounded_without_nesting() {
        let mut records = Vec::new();
        for index in 0..(MAX_RECORDS + 5) {
            push_record(
                &mut records,
                crate::TurnSummaryRecord {
                    at: index as u64,
                    goal: format!("task {index}"),
                    changed: Vec::new(),
                    commands: Vec::new(),
                    open: Vec::new(),
                    next: String::new(),
                },
            );
        }
        assert_eq!(records.len(), MAX_RECORDS);
        assert_eq!(records.first().map(|record| record.at), Some(5));
    }
}
