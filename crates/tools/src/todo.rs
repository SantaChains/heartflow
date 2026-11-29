use std::sync::{Mutex, MutexGuard, PoisonError};

use serde::Deserialize;
use serde_json::json;

use crate::ToolSpec;

const MAX_TODOS: usize = 64;

/// Error returned by [`TodoLedger::write`]; the message is the user-facing
/// reason the write was rejected (bad JSON, empty content, unknown status, or
/// over the per-ledger cap).
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct TodoError(String);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TodoStatus {
    Pending,
    InProgress,
    Completed,
    /// An unfinished item from a previous user request. Kept for lookup and
    /// audit, but it no longer drives loop continuation (§26 P0).
    Paused,
}

/// Stable per-task identifier, derived from plan/ledger order (1-based).
#[must_use]
pub fn task_id(index: usize) -> String {
    format!("t{}", index + 1)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TodoItem {
    pub id: String,
    pub content: String,
    pub status: TodoStatus,
    /// Which user request this item belongs to. Not exposed to the model's
    /// `todo_write` schema — the runtime assigns it at write time.
    pub request_id: String,
}

#[derive(Default)]
struct TodoLedgerState {
    items: Vec<TodoItem>,
    current_request_id: String,
    next_request: u64,
}

/// Shared plan ledger behind the `todo_write` tool. The runtime reads the
/// unfinished count to decide whether the agent should keep iterating on its
/// own plan instead of ending the turn. Items are partitioned by request so a
/// fresh question does not inherit the previous request's todo list.
#[derive(Default)]
pub struct TodoLedger {
    state: Mutex<TodoLedgerState>,
}

impl TodoLedger {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Replace the whole list; the model always writes the full plan.
    /// Returns a compact transcript summary.
    ///
    /// # Errors
    /// Fails when the input is not valid JSON for the todo schema, an entry
    /// has empty content or an unknown status, or the list exceeds the
    /// per-ledger cap.
    pub fn write(&self, input: &str) -> Result<String, TodoError> {
        let parsed: TodoWriteInput = serde_json::from_str(input)
            .map_err(|error| TodoError(format!("invalid todo input: {error}")))?;
        let mut items = parsed.into_items()?;
        if items.len() > MAX_TODOS {
            return Err(TodoError(format!("todo list exceeds {MAX_TODOS} items")));
        }
        let mut state = self.lock();
        for item in &mut items {
            item.request_id = state.current_request_id.clone();
        }
        let summary = render_summary(&items);
        state.items = items;
        Ok(summary)
    }

    /// Open a new request: unfinished items of the previous request become
    /// paused and stop driving loop continuation. Returns a short hint for the
    /// runtime to surface, or `None` when nothing was left behind.
    #[must_use]
    pub fn begin_request(&self) -> Option<String> {
        let mut state = self.lock();
        let current = state.current_request_id.clone();
        let mut paused = 0usize;
        for item in &mut state.items {
            if item.request_id == current
                && item.status != TodoStatus::Completed
                && item.status != TodoStatus::Paused
            {
                item.status = TodoStatus::Paused;
                paused += 1;
            }
        }
        state.next_request = state.next_request.saturating_add(1);
        state.current_request_id = format!("r{}", state.next_request);
        (paused > 0).then(|| {
            format!("previous request had {paused} unfinished task(s); paused. Focus on the current request.")
        })
    }

    /// Unfinished tasks of the *current* request; drives loop continuation.
    #[must_use]
    pub fn pending_tasks(&self) -> usize {
        let state = self.lock();
        state
            .items
            .iter()
            .filter(|item| {
                item.request_id.as_str() == state.current_request_id.as_str()
                    && item.status != TodoStatus::Completed
                    && item.status != TodoStatus::Paused
            })
            .count()
    }

    /// Status of one task by id; used by the task-loop orchestrator to verify
    /// a task finished without inspecting the whole ledger.
    #[must_use]
    pub fn status_of(&self, id: &str) -> Option<TodoStatus> {
        self.lock()
            .items
            .iter()
            .find(|item| item.id == id)
            .map(|item| item.status)
    }

    /// Clone of the current ledger, for the orchestrator to build reflections.
    #[must_use]
    pub fn snapshot(&self) -> Vec<TodoItem> {
        self.lock().items.clone()
    }

    fn lock(&self) -> MutexGuard<'_, TodoLedgerState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[derive(Deserialize)]
struct TodoWriteInput {
    todos: Vec<TodoEntry>,
}

#[derive(Deserialize)]
struct TodoEntry {
    #[serde(default)]
    id: Option<String>,
    content: String,
    status: String,
}

impl TodoWriteInput {
    fn into_items(self) -> Result<Vec<TodoItem>, TodoError> {
        self.todos
            .into_iter()
            .enumerate()
            .map(|(index, entry)| {
                let content = entry.content.trim().to_string();
                if content.is_empty() {
                    return Err(TodoError("todo content must not be empty".to_string()));
                }
                let status = match entry.status.as_str() {
                    "pending" => TodoStatus::Pending,
                    "in_progress" => TodoStatus::InProgress,
                    "completed" => TodoStatus::Completed,
                    other => return Err(TodoError(format!("unknown todo status: {other}"))),
                };
                // Prefer a supplied id; otherwise derive a stable positional one
                // so the task-loop orchestrator can track the same task across
                // the plan document, the ledger, and its reflection record.
                let id = entry
                    .id
                    .map(|value| value.trim().to_string())
                    .filter(|value| !value.is_empty())
                    .unwrap_or_else(|| task_id(index));
                Ok(TodoItem {
                    id,
                    content,
                    status,
                    request_id: String::new(),
                })
            })
            .collect()
    }
}

fn render_summary(items: &[TodoItem]) -> String {
    let count = |status: TodoStatus| items.iter().filter(|item| item.status == status).count();
    let mut lines = vec![format!(
        "Todo list updated: {} items ({} in progress, {} pending, {} completed)",
        items.len(),
        count(TodoStatus::InProgress),
        count(TodoStatus::Pending),
        count(TodoStatus::Completed),
    )];
    for item in items {
        let mark = match item.status {
            TodoStatus::Pending => "[ ]",
            TodoStatus::InProgress => "[~]",
            TodoStatus::Completed => "[x]",
            TodoStatus::Paused => "[p]",
        };
        lines.push(format!("{mark} [{}] {}", item.id, item.content));
    }
    lines.join("\n")
}

#[must_use]
pub fn todo_tool_spec() -> ToolSpec {
    ToolSpec {
        name: "todo_write",
        description: "Maintain the plan for multi-step work. Write the full task list (task setting), keep exactly one task in_progress, mark tasks completed as you finish them, and keep going until every task is completed.",
        input_schema: json!({
            "type": "object",
            "properties": {
                "todos": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "id": { "type": "string" },
                            "content": { "type": "string" },
                            "status": {
                                "type": "string",
                                "enum": ["pending", "in_progress", "completed"]
                            }
                        },
                        "required": ["content", "status"],
                        "additionalProperties": false
                    }
                }
            },
            "required": ["todos"],
            "additionalProperties": false
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::{task_id, todo_tool_spec, TodoLedger, TodoStatus};

    #[test]
    fn writes_ledger_and_counts_unfinished_tasks() {
        let ledger = TodoLedger::new();
        let summary = ledger
            .write(
                r#"{"todos":[
                    {"content":"set up env","status":"completed"},
                    {"content":"write code","status":"in_progress"},
                    {"content":"add tests","status":"pending"}
                ]}"#,
            )
            .expect("valid input should be accepted");

        assert!(summary.contains("3 items (1 in progress, 1 pending, 1 completed)"));
        assert!(summary.contains("[~] [t2] write code"));
        assert_eq!(ledger.pending_tasks(), 2);
    }

    #[test]
    fn ids_default_by_position_and_honor_supplied() {
        let ledger = TodoLedger::new();
        ledger
            .write(
                r#"{"todos":[
                    {"id":"custom","content":"a","status":"pending"},
                    {"content":"b","status":"pending"}
                ]}"#,
            )
            .expect("valid input");
        let snap = ledger.snapshot();
        assert_eq!(snap[0].id, "custom");
        assert_eq!(snap[1].id, task_id(1));
        assert_eq!(snap[1].id, "t2");
    }

    #[test]
    fn status_of_tracks_completion() {
        let ledger = TodoLedger::new();
        ledger
            .write(r#"{"todos":[{"id":"t1","content":"a","status":"in_progress"}]}"#)
            .expect("seed");
        assert_eq!(ledger.status_of("t1"), Some(TodoStatus::InProgress));
        ledger
            .write(r#"{"todos":[{"id":"t1","content":"a","status":"completed"}]}"#)
            .expect("complete");
        assert_eq!(ledger.status_of("t1"), Some(TodoStatus::Completed));
        assert_eq!(ledger.status_of("missing"), None);
        assert_eq!(ledger.pending_tasks(), 0);
    }

    #[test]
    fn rejects_invalid_entries() {
        let ledger = TodoLedger::new();
        let error = ledger
            .write(r#"{"todos":[{"content":"x","status":"done"}]}"#)
            .expect_err("unknown status should be rejected");
        assert!(error.to_string().contains("unknown todo status"));

        let error = ledger
            .write(r#"{"todos":[{"content":"   ","status":"pending"}]}"#)
            .expect_err("blank content should be rejected");
        assert!(error.to_string().contains("must not be empty"));
    }

    #[test]
    fn empty_list_clears_the_plan() {
        let ledger = TodoLedger::new();
        ledger
            .write(r#"{"todos":[{"content":"a","status":"pending"}]}"#)
            .expect("seed ledger");
        ledger.write(r#"{"todos":[]}"#).expect("clear ledger");
        assert_eq!(ledger.pending_tasks(), 0);
    }

    #[test]
    fn completed_items_do_not_block_the_loop() {
        let ledger = TodoLedger::new();
        ledger
            .write(r#"{"todos":[{"content":"a","status":"completed"}]}"#)
            .expect("write completed");
        assert_eq!(ledger.pending_tasks(), 0);
    }

    #[test]
    fn begin_request_pauses_unfinished_tasks_from_the_previous_request() {
        let ledger = TodoLedger::new();
        ledger
            .write(
                r#"{"todos":[
                    {"content":"finished","status":"completed"},
                    {"content":"in flight","status":"in_progress"},
                    {"content":"not started","status":"pending"}
                ]}"#,
            )
            .expect("seed");
        assert_eq!(ledger.pending_tasks(), 2);

        let hint = ledger.begin_request().expect("paused tasks hint");
        assert!(hint.contains("2 unfinished"));
        assert!(hint.contains("paused"));
        assert_eq!(ledger.pending_tasks(), 0, "old list no longer continues");
        let snapshot = ledger.snapshot();
        assert_eq!(snapshot.len(), 3);
        assert_eq!(snapshot[0].status, TodoStatus::Completed);
        assert_eq!(snapshot[1].status, TodoStatus::Paused);
        assert_eq!(snapshot[2].status, TodoStatus::Paused);

        ledger
            .write(r#"{"todos":[{"content":"new ask","status":"pending"}]}"#)
            .expect("new request");
        assert_eq!(ledger.pending_tasks(), 1, "new list drives continuation");
        let new_snapshot = ledger.snapshot();
        assert_eq!(new_snapshot.len(), 1);
        assert_ne!(new_snapshot[0].request_id, snapshot[1].request_id);

        // The next request pauses the new list too; render marks paused items.
        assert!(ledger.begin_request().is_some());
        assert!(super::render_summary(&ledger.snapshot()).contains("[p]"));
        assert_eq!(ledger.pending_tasks(), 0);
    }

    #[test]
    fn spec_advertises_the_schema() {
        let spec = todo_tool_spec();
        assert_eq!(spec.name, "todo_write");
        assert_eq!(spec.input_schema["required"][0], "todos");
        assert_eq!(
            spec.input_schema["properties"]["todos"]["items"]["properties"]["status"]["enum"][0],
            "pending"
        );
    }
}
