//! Single semantic source for agent-event projection (roadmap §20 P1+P2).
//!
//! Both the ACP `session/update` stream and `hf prompt --jsonl` render the
//! same events: this module maps [`AgentEvent`] onto target-neutral
//! [`SemanticEvent`]s once, and each surface renders those. Two independent
//! matchers would drift the moment one side learns an event the other
//! forgot.

use agent_client_protocol::v1::schema as acp;
use runtime::AgentEvent;

/// Tool category, target-neutral: ACP renders it as [`acp ToolKind`], JSONL as
/// a plain string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ToolCategory {
    Read,
    Search,
    Edit,
    Execute,
    Other,
}

impl ToolCategory {
    /// Stable wire name for the JSONL surface.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Search => "search",
            Self::Edit => "edit",
            Self::Execute => "execute",
            Self::Other => "other",
        }
    }
}

/// One projected event. Text carries no ANSI and no trailing newline policy of
/// its own — the surfaces decide.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SemanticEvent {
    /// `AgentEvent::TextDelta`: a piece of the assistant's answer.
    MessageChunk { text: String },
    /// `AgentEvent::ThinkingDelta`: a piece of the assistant's reasoning.
    ThoughtChunk { text: String },
    /// `AgentEvent::ToolUse`: a tool call was announced. `title` is a short
    /// human line; `input` is the raw JSON the tool will receive.
    ToolCallStart {
        id: String,
        name: String,
        title: String,
        category: ToolCategory,
        input: String,
    },
    /// `AgentEvent::ToolResult`: the call finished. `output` is the full
    /// result text (error text when `is_error`).
    ToolCallResult {
        id: String,
        is_error: bool,
        output: String,
    },
    /// `AgentEvent::Usage`: token accounting for the request so far.
    Usage {
        input_tokens: u32,
        output_tokens: u32,
        cache_read_tokens: u32,
    },
    /// `AgentEvent::Truncated` (§24): the provider cut the answer short. The
    /// streamed text is kept; this warns that the answer is partial.
    Notice { title: String, detail: String },
}

/// Project one event, or `None` when it carries nothing the streaming
/// surfaces show (`MessageStop` closes the turn via its own channel, `Error`
/// and `Steered` travel through the reply path, not the stream).
pub(crate) fn semantic(event: &AgentEvent) -> Option<SemanticEvent> {
    match event {
        AgentEvent::TextDelta(text) if !text.is_empty() => {
            Some(SemanticEvent::MessageChunk { text: text.clone() })
        }
        AgentEvent::ThinkingDelta(text) if !text.is_empty() => {
            Some(SemanticEvent::ThoughtChunk { text: text.clone() })
        }
        AgentEvent::ToolUse { id, name, input } => Some(SemanticEvent::ToolCallStart {
            id: id.clone(),
            name: name.clone(),
            title: tool_title(name, input),
            category: tool_category(name),
            input: input.clone(),
        }),
        AgentEvent::ToolResult {
            id,
            output,
            is_error,
            ..
        } => Some(SemanticEvent::ToolCallResult {
            id: id.clone(),
            is_error: *is_error,
            output: output.clone(),
        }),
        AgentEvent::Usage(usage) => Some(SemanticEvent::Usage {
            input_tokens: usage.input_tokens,
            output_tokens: usage.output_tokens,
            cache_read_tokens: usage.cache_read_input_tokens,
        }),
        AgentEvent::Truncated(detail) => Some(SemanticEvent::Notice {
            title: "output truncated".to_string(),
            detail: detail.clone(),
        }),
        _ => None,
    }
}

/// The wire names of the streaming events, shared by both surfaces so a
/// client never sees two spellings of one event.
pub(crate) mod names {
    pub(crate) const SESSION: &str = "session";
    pub(crate) const MESSAGE_CHUNK: &str = "text_delta";
    pub(crate) const THOUGHT_CHUNK: &str = "thinking_delta";
    pub(crate) const TOOL_START: &str = "tool_use";
    pub(crate) const TOOL_RESULT: &str = "tool_result";
    pub(crate) const USAGE: &str = "usage";
    pub(crate) const NOTICE: &str = "notice";
    pub(crate) const DONE: &str = "done";
    pub(crate) const ERROR: &str = "error";
}

/// Short human title of a tool call: the tool name plus a one-line digest of
/// the input when there is one (`bash: cargo test`, `edit_file:
/// src/main.rs`). Never the whole input — the raw JSON rides separately.
pub(crate) fn tool_title(name: &str, input: &str) -> String {
    let digest = first_input_line(input);
    if digest.is_empty() {
        return name.to_string();
    }
    let mut title = format!("{name}: {digest}");
    // Char-boundary truncation: tool inputs are often CJK paths or commands.
    if title.chars().count() > 72 {
        title = format!("{}…", title.chars().take(71).collect::<String>());
    }
    title
}

/// First human line of a tool input, JSON-shell noise stripped. The input is
/// the tool's JSON arguments, so a bare string like `"cargo test"` shows as
/// `cargo test` and an object shows its first string value; anything else
/// falls back to the raw text, collapsed to one line.
fn first_input_line(input: &str) -> String {
    let trimmed = input.trim();
    let digest = if let Ok(value) = serde_json::from_str::<serde_json::Value>(trimmed) {
        match &value {
            serde_json::Value::String(text) => Some(text.clone()),
            serde_json::Value::Object(map) => map
                .values()
                .find_map(|entry| entry.as_str().map(str::to_string)),
            _ => None,
        }
    } else {
        None
    };
    let line = digest.unwrap_or_else(|| trimmed.to_string());
    line.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Which category a tool call belongs to, by wire name. Unknown tools land in
/// [`ToolCategory::Other`] rather than guessing.
pub(crate) fn tool_category(name: &str) -> ToolCategory {
    match name {
        "read_file" | "glob_search" | "search_files" | "search_documents" | "verify_graphics"
        | "web_fetch" => ToolCategory::Read,
        "grep_search" | "web_search" => ToolCategory::Search,
        "write_file" | "edit_file" | "apply_patch" | "generate_image" => ToolCategory::Edit,
        "bash" => ToolCategory::Execute,
        _ => ToolCategory::Other,
    }
}

/// The text blocks of a prompt request, joined — the request text used for
/// turn-context matching (§27 T3) and the turn digest. ACP prompts may also
/// carry images and resources; [`prompt_blocks`] maps those onto turn blocks.
pub(crate) fn prompt_text(blocks: &[acp::ContentBlock]) -> String {
    blocks
        .iter()
        .filter_map(|block| match block {
            acp::ContentBlock::Text(content) => Some(content.text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Map a prompt request's content blocks onto hf turn blocks (§20 P1 follow-up,
/// codex-acp `build_prompt_items` as the reference shape). Text rides as-is;
/// images map 1:1 onto hf's inline image attachments; resource links and
/// embedded text resources fold to text the model can read (a link mention,
/// a `<context ref>` block) instead of being silently dropped. Audio and
/// embedded binary resources have no hf representation and are skipped —
/// the advertised prompt capabilities say image + embeddedContext so clients
/// do not send the rest.
pub(crate) fn prompt_blocks(blocks: &[acp::ContentBlock]) -> Vec<runtime::ContentBlock> {
    blocks
        .iter()
        .filter_map(|block| match block {
            acp::ContentBlock::Text(content) => Some(runtime::ContentBlock::Text {
                text: content.text.clone(),
            }),
            acp::ContentBlock::Image(image) => Some(runtime::ContentBlock::Image {
                media_type: image.mime_type.clone(),
                data: image.data.clone(),
            }),
            acp::ContentBlock::ResourceLink(link) => {
                let mention = match &link.title {
                    Some(title) => format!("[{title}]({})", link.uri),
                    None => format!("[{}]({})", link.name, link.uri),
                };
                Some(runtime::ContentBlock::Text { text: mention })
            }
            acp::ContentBlock::Resource(resource) => match &resource.resource {
                acp::EmbeddedResourceResource::TextResourceContents(text) => {
                    Some(runtime::ContentBlock::Text {
                        text: format!(
                            "<context ref=\"{}\">\n{}\n</context>",
                            text.uri, text.text
                        ),
                    })
                }
                // Binary blobs cannot ride as text (the model would see
                // base64 noise), and unknown resource payloads are skipped
                // rather than guessed at — same policy as audio.
                _ => None,
            },
            // The enum is non-exhaustive by design; unknown blocks are
            // skipped rather than guessed at.
            _ => None,
        })
        .collect()
}

/// The session's task ledger as an ACP plan, so plan-capable clients (Zed,
/// T3 Code, …) render hf's todo checklist natively. Only live work rides:
/// `paused` items belong to older request partitions and would read as
/// pending work that nobody is doing. hf's ledger carries no priority
/// dimension, so every entry is uniform `Medium`. Whole-list replace
/// semantics on the wire — the agent resends everything each update.
pub(crate) fn plan_from_tasks(tasks: &runtime::TaskState) -> acp::Plan {
    let entries = tasks
        .items
        .iter()
        .filter(|entry| entry.status != "paused")
        .map(|entry| {
            acp::PlanEntry::new(
                entry.content.clone(),
                acp::PlanEntryPriority::Medium,
                match entry.status.as_str() {
                    "in_progress" => acp::PlanEntryStatus::InProgress,
                    "completed" => acp::PlanEntryStatus::Completed,
                    _ => acp::PlanEntryStatus::Pending,
                },
            )
        })
        .collect();
    acp::Plan::new(entries)
}

/// A cheap change signature for a task ledger projection: content plus
/// status per live item, joined. Two ledgers with the same signature render
/// the same plan, so the ACP host can skip redundant `Plan` updates.
pub(crate) fn plan_signature(tasks: &runtime::TaskState) -> String {
    tasks
        .items
        .iter()
        .filter(|entry| entry.status != "paused")
        .map(|entry| format!("{}|{}", entry.content, entry.status))
        .collect::<Vec<_>>()
        .join("\u{1f}")
}

#[cfg(test)]
mod tests {
    use super::{names, prompt_text, semantic, SemanticEvent, ToolCategory};
    use agent_client_protocol::v1::schema as acp;
    use runtime::{AgentEvent, TokenUsage};

    #[test]
    fn streaming_events_project_with_the_shared_names() {
        let chunk = semantic(&AgentEvent::TextDelta("hello".to_string())).expect("chunk");
        match &chunk {
            SemanticEvent::MessageChunk { text } => assert_eq!(text, "hello"),
            other => panic!("unexpected projection: {other:?}"),
        }
        assert_eq!(names::MESSAGE_CHUNK, "text_delta");

        let thought =
            semantic(&AgentEvent::ThinkingDelta("reasoning".to_string())).expect("thought");
        assert!(matches!(thought, SemanticEvent::ThoughtChunk { .. }));
        assert_eq!(names::THOUGHT_CHUNK, "thinking_delta");

        let usage = semantic(&AgentEvent::Usage(TokenUsage {
            input_tokens: 10,
            output_tokens: 20,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 5,
        }))
        .expect("usage");
        assert!(matches!(
            usage,
            SemanticEvent::Usage {
                input_tokens: 10,
                output_tokens: 20,
                cache_read_tokens: 5,
            }
        ));
    }

    #[test]
    fn tool_calls_carry_title_category_and_their_result() {
        let start = semantic(&AgentEvent::ToolUse {
            id: "t1".to_string(),
            name: "bash".to_string(),
            input: "{\"command\":\"cargo test --workspace\"}".to_string(),
        })
        .expect("tool start");
        match &start {
            SemanticEvent::ToolCallStart {
                id,
                name,
                title,
                category,
                input,
            } => {
                assert_eq!(id, "t1");
                assert_eq!(name, "bash");
                assert_eq!(*category, ToolCategory::Execute);
                assert_eq!(input, "{\"command\":\"cargo test --workspace\"}");
                // The JSON shell is stripped from the title digest, not from
                // the raw input.
                assert_eq!(title, "bash: cargo test --workspace");
            }
            other => panic!("unexpected projection: {other:?}"),
        }
        assert_eq!(names::TOOL_START, "tool_use");

        let done = semantic(&AgentEvent::ToolResult {
            id: "t1".to_string(),
            name: "bash".to_string(),
            output: "ok".to_string(),
            is_error: false,
            duration_ms: None,
        })
        .expect("tool result");
        assert!(matches!(
            done,
            SemanticEvent::ToolCallResult {
                id,
                is_error: false,
                output,
            } if id == "t1" && output == "ok"
        ));
        assert_eq!(names::TOOL_RESULT, "tool_result");
    }

    #[test]
    fn truncation_becomes_a_notice_and_stop_travels_off_stream() {
        let notice = semantic(&AgentEvent::Truncated("cut at 4096".to_string())).expect("notice");
        assert!(matches!(
            notice,
            SemanticEvent::Notice { title, detail }
                if title == "output truncated" && detail == "cut at 4096"
        ));
        assert_eq!(names::NOTICE, "notice");
        // MessageStop closes the turn via the reply path; the stream never
        // carries it, or a slow client would see a stop without an outcome.
        assert!(semantic(&AgentEvent::MessageStop).is_none());
        assert!(semantic(&AgentEvent::Steered("s".to_string())).is_none());
    }

    #[test]
    fn prompt_text_keeps_only_text_blocks_in_order() {
        let blocks = vec![
            acp::ContentBlock::Text(acp::TextContent::new("first")),
            acp::ContentBlock::Image(acp::ImageContent::new("zz", "image/png")),
            acp::ContentBlock::Text(acp::TextContent::new("second")),
        ];
        assert_eq!(prompt_text(&blocks), "first\nsecond");
        assert_eq!(prompt_text(&[]), "");
    }

    #[test]
    fn prompt_blocks_map_images_and_resources_onto_turn_blocks() {
        let blocks = vec![
            acp::ContentBlock::Text(acp::TextContent::new("look at this")),
            acp::ContentBlock::Image(acp::ImageContent::new("zzz", "image/png")),
            acp::ContentBlock::ResourceLink(
                acp::ResourceLink::new("spec.md", "file:///w/spec.md").title("The spec"),
            ),
            acp::ContentBlock::Resource(acp::EmbeddedResource::new(
                acp::EmbeddedResourceResource::TextResourceContents(acp::TextResourceContents::new(
                    "embedded body",
                    "file:///w/notes.md",
                )),
            )),
            acp::ContentBlock::Resource(acp::EmbeddedResource::new(
                acp::EmbeddedResourceResource::BlobResourceContents(
                    acp::BlobResourceContents::new("aGk=", "file:///w/a.bin"),
                ),
            )),
        ];
        let mapped = super::prompt_blocks(&blocks);
        assert_eq!(mapped.len(), 4, "the binary blob is skipped");
        assert!(matches!(&mapped[0], runtime::ContentBlock::Text { text } if text == "look at this"));
        assert!(
            matches!(&mapped[1], runtime::ContentBlock::Image { media_type, data }
                if media_type == "image/png" && data == "zzz"),
            "images map 1:1 onto hf's inline attachments"
        );
        assert!(
            matches!(&mapped[2], runtime::ContentBlock::Text { text }
                if text == "[The spec](file:///w/spec.md)"),
            "resource links fold to a readable mention with the title"
        );
        assert!(
            matches!(&mapped[3], runtime::ContentBlock::Text { text }
                if text.contains("<context ref=\"file:///w/notes.md\">")
                    && text.contains("embedded body")),
            "embedded text resources arrive as a context block"
        );
        assert_eq!(super::prompt_blocks(&[]), Vec::new());
    }

    #[test]
    fn plan_from_tasks_skips_paused_and_maps_statuses() {
        let entry = |content: &str, status: &str| runtime::TaskEntry {
            id: String::new(),
            content: content.to_string(),
            status: status.to_string(),
            request_id: String::new(),
        };
        let tasks = runtime::TaskState {
            request_id: "r1".to_string(),
            items: vec![
                entry("write the parser", "in_progress"),
                entry("add tests", "pending"),
                entry("old partition item", "paused"),
                entry("done thing", "completed"),
            ],
        };
        let plan = super::plan_from_tasks(&tasks);
        assert_eq!(plan.entries.len(), 3, "paused items stay off the plan");
        assert_eq!(plan.entries[0].content, "write the parser");
        assert!(matches!(
            plan.entries[0].status,
            acp::PlanEntryStatus::InProgress
        ));
        assert!(matches!(plan.entries[1].status, acp::PlanEntryStatus::Pending));
        assert!(matches!(
            plan.entries[2].status,
            acp::PlanEntryStatus::Completed
        ));
        // Signature: paused items excluded, status changes produce a new one.
        let sig = super::plan_signature(&tasks);
        assert!(sig.contains("write the parser|in_progress"));
        assert!(!sig.contains("paused"));
        let mut changed = tasks.clone();
        changed.items[0].status = "completed".to_string();
        assert_ne!(sig, super::plan_signature(&changed));
    }

    #[test]
    fn tool_titles_digest_one_line_and_stay_bounded() {
        assert_eq!(
            super::tool_title("read_file", "{\"path\":\"src/main.rs\"}"),
            "read_file: src/main.rs"
        );
        // A bare JSON string argument strips to its content.
        assert_eq!(
            super::tool_title("bash", "\"cargo test\""),
            "bash: cargo test"
        );
        let long = "x".repeat(200);
        let title = super::tool_title("bash", &long);
        assert_eq!(title.chars().count(), 72, "title is capped at 72 chars");
        assert!(title.ends_with('…'));
        // No input at all: the tool name alone.
        assert_eq!(super::tool_title("todo_write", ""), "todo_write");
    }
}
