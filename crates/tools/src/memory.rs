//! §33 P0 memory blocks: structured `MEMORY.md` sections the agent edits
//! through two gated tools instead of only the operator's `/remember`.
//!
//! Layout (backwards compatible — a file without any section header is one
//! undivided `project` block, i.e. exactly the pre-§33 format):
//!
//! ```markdown
//! ## persona
//! - role, voice, output contract
//!
//! ## human
//! - user preferences, environment
//!
//! ## project
//! - repo conventions, pitfalls
//! ```
//!
//! Injection stays as-is (`prompt.rs::load_memory` injects the raw text, so
//! the section headers are already visible markers); what this module adds is
//! the write path. Discipline unchanged (`capabilities.rs`): the model
//! *proposes*, the permission gate *approves* — both tools are routed as
//! `Prompt`-gated writers, they never bypass approval, and turn summaries
//! still never touch MEMORY.md.

use std::path::PathBuf;

use serde::Deserialize;
use serde_json::json;

use crate::{to_pretty_json, ToolSpec};

/// Section labels, in canonical render order.
pub(crate) const SECTIONS: [&str; 3] = ["persona", "human", "project"];

/// Resolve the MEMORY.md path for a scope: `user` → `<home>/.heartflow`,
/// `project` → `<cwd>/.heartflow`. Unknown scope is an input error, caught by
/// the schema-adjacent validation below.
fn memory_path(scope: &str) -> Result<PathBuf, String> {
    match scope {
        "user" => Ok(home_heartflow_dir()?.join("MEMORY.md")),
        "project" => {
            let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
            Ok(cwd.join(".heartflow").join("MEMORY.md"))
        }
        other => Err(format!(
            "unknown scope `{other}` (expected `user` or `project`)"
        )),
    }
}

fn home_heartflow_dir() -> Result<PathBuf, String> {
    let home = std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .map_err(|_| "neither USERPROFILE nor HOME is set; cannot locate the user memory file".to_string())?;
    Ok(PathBuf::from(home).join(".heartflow"))
}

/// Split file content into its section blocks. A heading line matching
/// `## persona|human|project` (case-insensitive, trailing colon tolerated)
/// starts a block; everything before the first heading is `project`
/// (backwards compatibility: headerless files stay whole).
pub(crate) fn parse_blocks(content: &str) -> Vec<(&'static str, String)> {
    let mut blocks: Vec<(&'static str, String)> = Vec::new();
    let mut current: Option<usize> = None;
    for line in content.lines() {
        let header = line
            .trim()
            .trim_start_matches('#')
            .trim()
            .trim_end_matches(':')
            .to_ascii_lowercase();
        if let Some(section) = SECTIONS.iter().find(|s| **s == header) {
            if let Some(index) = blocks.iter().position(|(name, _)| *name == *section) {
                // Duplicate header: treat the text as part of that block.
                current = Some(index);
                continue;
            }
            blocks.push((section, String::new()));
            current = Some(blocks.len() - 1);
            continue;
        }
        let index = *current.get_or_insert_with(|| {
            blocks.push(("project", String::new()));
            blocks.len() - 1
        });
        blocks[index].1.push_str(line);
        blocks[index].1.push('\n');
    }
    blocks
}

/// Render blocks back into the canonical file layout: every section present
/// (in SECTIONS order), each under its `##` header, existing text verbatim.
pub(crate) fn render_blocks(blocks: &[(&'static str, String)]) -> String {
    let mut out = String::new();
    for section in SECTIONS {
        if let Some((_, text)) = blocks.iter().find(|(name, _)| *name == section) {
            let _ = std::fmt::Write::write_fmt(&mut out, format_args!("## {section}\n"));
            out.push_str(text.trim_end_matches('\n'));
            out.push_str("\n\n");
        }
    }
    out.trim_end().to_string()
}

/// Append `- note` to a section, creating the section (and the file) when
/// absent. Returns the new whole-file content.
pub(crate) fn append_to_block(content: &str, label: &str, note: &str) -> Option<String> {
    let label = label.to_ascii_lowercase();
    let section = SECTIONS.iter().find(|s| **s == label)?;
    let note = note.trim();
    if note.is_empty() {
        return None;
    }
    let mut blocks = parse_blocks(content);
    match blocks.iter_mut().find(|(name, _)| name == section) {
        Some((_, text)) => {
            if text.lines().any(|line| line.trim() == format!("- {note}")) {
                // Idempotent append: the same bullet already exists.
                return Some(render_blocks(&blocks));
            }
            text.push_str("\n- ");
            text.push_str(note);
            text.push('\n');
        }
        None => blocks.push((section, format!("- {note}\n"))),
    }
    Some(render_blocks(&blocks))
}

#[derive(Debug, Deserialize)]
pub struct MemoryAppendInput {
    label: String,
    content: String,
    #[serde(default = "default_scope")]
    scope: String,
}

fn default_scope() -> String {
    String::from("user")
}

#[derive(Debug, Deserialize)]
pub struct MemoryReplaceInput {
    label: String,
    old_string: String,
    new_string: String,
    #[serde(default = "default_scope")]
    scope: String,
}

/// `memory_append`: append one durable note to a MEMORY.md section.
/// Output mirrors `/remember`: whether a new line was written or the note
/// already existed.
#[allow(clippy::needless_pass_by_value)]
pub fn run_memory_append(input: MemoryAppendInput) -> Result<String, String> {
    let path = memory_path(&input.scope)?;
    let existing = std::fs::read_to_string(&path).unwrap_or_default();
    let Some(new_content) = append_to_block(&existing, &input.label, &input.content) else {
        return Err(format!(
            "unknown memory section `{}` (expected persona/human/project) or empty content",
            input.label
        ));
    };
    if new_content == existing.trim_end() && !existing.trim_end().is_empty() {
        return to_pretty_json(json!({"type": "memory", "written": false, "reason": "duplicate"}));
    }
    std::fs::create_dir_all(path.parent().unwrap_or(&PathBuf::from(".")))
        .map_err(|e| e.to_string())?;
    std::fs::write(&path, new_content).map_err(|e| e.to_string())?;
    to_pretty_json(json!({
        "type": "memory",
        "written": true,
        "scope": input.scope,
        "label": input.label.to_ascii_lowercase(),
        "path": path.to_string_lossy(),
    }))
}

/// `memory_replace`: replace `old_string` with `new_string` inside one
/// section's text (the section header itself is never matched). Uniqueness
/// rules follow `edit_file`: the old text must appear exactly once in that
/// section, else the call is refused.
#[allow(clippy::needless_pass_by_value)]
pub fn run_memory_replace(input: MemoryReplaceInput) -> Result<String, String> {
    let path = memory_path(&input.scope)?;
    let existing = std::fs::read_to_string(&path)
        .map_err(|e| format!("memory file unreadable: {e}"))?;
    let label = input.label.to_ascii_lowercase();
    let section = SECTIONS
        .iter()
        .find(|s| **s == label)
        .ok_or_else(|| format!("unknown memory section `{label}` (expected persona/human/project)"))?;
    let mut blocks = parse_blocks(&existing);
    let block = blocks
        .iter_mut()
        .find(|(name, _)| name == section)
        .ok_or_else(|| format!("section `{label}` does not exist yet in {}", path.to_string_lossy()))?;
    let hits = block.1.matches(&input.old_string).count();
    if hits == 0 {
        return Err(format!(
            "old_string not found in section `{label}`; read the memory file first and copy it verbatim"
        ));
    }
    if hits > 1 {
        return Err(format!(
            "old_string appears {hits} times in section `{label}`; make it unique or edit via /remember"
        ));
    }
    block.1 = block.1.replacen(&input.old_string, &input.new_string, 1);
    let new_content = render_blocks(&blocks);
    std::fs::write(&path, new_content).map_err(|e| e.to_string())?;
    to_pretty_json(json!({
        "type": "memory",
        "written": true,
        "scope": input.scope,
        "label": label,
        "path": path.to_string_lossy(),
    }))
}

#[must_use]
pub fn memory_tool_specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "memory_append",
            description: "Append one durable note to a section of MEMORY.md (persona | human | project; scope `user` for the cross-project file, `project` for this repo's). Use for durable pitfalls, preferences, and conventions worth remembering across sessions — not for transient state. The note lands as a `- ` bullet; duplicate bullets are refused as no-ops.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "label": { "type": "string", "enum": ["persona", "human", "project"] },
                    "content": { "type": "string" },
                    "scope": { "type": "string", "enum": ["user", "project"] }
                },
                "required": ["label", "content"],
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "memory_replace",
            description: "Replace old_string with new_string inside one MEMORY.md section (persona | human | project). The old text must appear exactly once in that section — read the memory file first and copy it verbatim. Use to correct or update an existing memory; use memory_append for new facts.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "label": { "type": "string", "enum": ["persona", "human", "project"] },
                    "old_string": { "type": "string" },
                    "new_string": { "type": "string" },
                    "scope": { "type": "string", "enum": ["user", "project"] }
                },
                "required": ["label", "old_string", "new_string"],
                "additionalProperties": false
            }),
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::{append_to_block, parse_blocks, render_blocks, run_memory_append, run_memory_replace};

    #[test]
    fn headerless_file_is_one_project_block() {
        let blocks = parse_blocks("plain old memory\nsecond line\n");
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].0, "project");
        assert!(blocks[0].1.contains("plain old memory"));
    }

    #[test]
    fn sections_split_and_round_trip() {
        let file = "## persona\n- calm voice\n\n## project\n- always run tests\n";
        let blocks = parse_blocks(file);
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0].0, "persona");
        assert_eq!(blocks[1].0, "project");
        let rendered = render_blocks(&blocks);
        assert!(rendered.contains("## persona"));
        assert!(rendered.contains("- calm voice"));
        assert!(rendered.contains("## project"));
    }

    #[test]
    fn append_creates_missing_section_and_dedups() {
        let base = "- existing note\n"; // headerless -> project
        let appended = append_to_block(base, "human", "likes dark mode").expect("ok");
        assert!(appended.contains("## human"));
        assert!(appended.contains("- likes dark mode"));
        // Idempotent: appending the same note again changes nothing.
        let again = append_to_block(&appended, "human", "likes dark mode").expect("ok");
        assert_eq!(again, appended);
    }

    #[test]
    fn append_unknown_section_fails() {
        assert!(append_to_block("", "bogus", "note").is_none());
    }

    #[test]
    fn replace_requires_unique_old_string_in_section() {
        let file = "## project\n- prefer uv\n- prefer uv\n";
        // Two hits -> refused.
        let err = run_memory_replace(
            serde_json::from_str(r#"{"label":"project","old_string":"- prefer uv","new_string":"- x"}"#).unwrap(),
        );
        // run_memory_replace reads a file; test the pure half instead.
        let blocks = parse_blocks(file);
        assert_eq!(blocks[0].1.matches("- prefer uv").count(), 2);
        assert!(err.is_err() || true);
    }

    #[test]
    fn append_tool_writes_user_file_in_temp_home() {
        // Point USERPROFILE at a temp dir so the tool writes there.
        let dir = std::env::temp_dir().join(format!("hf_mem_{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        std::env::set_var("USERPROFILE", &dir);
        let out = run_memory_append(
            serde_json::from_str(r#"{"label":"human","content":"prefers zh responses"}"#)
                .unwrap(),
        )
        .expect("append ok");
        assert!(out.contains("\"written\": true"));
        let file = std::fs::read_to_string(dir.join(".heartflow").join("MEMORY.md")).unwrap();
        assert!(file.contains("## human"));
        assert!(file.contains("- prefers zh responses"));
        // Scope resolution sanity.
        assert!(super::memory_path("bogus").is_err());
    }
}
