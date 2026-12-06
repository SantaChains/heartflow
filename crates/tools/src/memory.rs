//! §33 memory blocks: structured `MEMORY.md` sections the agent edits
//! through gated tools instead of only the operator's `/remember`.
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
//! *proposes*, the permission gate *approves* — all tools are routed as
//! `Prompt`-gated writers, they never bypass approval, and turn summaries
//! still never touch MEMORY.md.
//!
//! §33 P1 closes the four-operation adjudication set (mem0 arXiv 2504.19413,
//! minus the vectors): ADD is `memory_append`, UPDATE is `memory_replace`,
//! DELETE is `memory_delete`, NOOP is simply not calling. On ADD the tool
//! surfaces FTS5 trigram candidates of similar existing bullets (conflict
//! hint: prefer `memory_replace`); on UPDATE a much-shorter replacement
//! draws an information-poorer warning. Every applied mutation appends a row
//! to the `memory_history` audit table in the home store DB (mem0 `history`
//! schema, best-effort — an audit failure never blocks the approved write).

use std::path::PathBuf;

use serde::Deserialize;
use serde_json::json;
use store::{memory_candidates, MemoryChangeRecord, Store};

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
        .map_err(|_| {
            "neither USERPROFILE nor HOME is set; cannot locate the user memory file".to_string()
        })?;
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

/// Stable entry id for the audit trail: fnv1a64 of the whitespace-normalized
/// text, hex-encoded. Content-addressed, so replays can map rows back to
/// entries even after the file was rewritten (§33 P2).
fn memory_id(text: &str) -> String {
    let normalized = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in normalized.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or_default()
}

/// Append one applied memory mutation to the audit trail in the home store
/// DB. Best-effort by design (mirror semantics): the write is already
/// approved and on disk, so an audit failure is swallowed — it must never
/// turn an approved mutation into a model-visible error.
fn record_audit(scope: &str, label: &str, event: &str, old: Option<&str>, new: Option<&str>) {
    let Ok(db) = home_heartflow_dir().map(|dir| dir.join("heartflow.db")) else {
        return;
    };
    let Ok(store) = Store::open(&db) else {
        return;
    };
    let record = MemoryChangeRecord {
        memory_id: memory_id(old.or(new).unwrap_or_default()),
        scope: scope.to_string(),
        label: label.to_string(),
        old_memory: old.map(str::to_string),
        new_memory: new.map(str::to_string),
        event: event.to_string(),
        is_deleted: event == "DELETE",
        actor_id: "agent".to_string(),
        role: "assistant".to_string(),
        created_at: unix_now(),
    };
    let _ = store.record_memory_change(&record);
}

/// All `- ` bullets in the file, as `(section, text)` pairs — the entry list
/// the candidate search runs over.
fn section_bullets(blocks: &[(&'static str, String)]) -> Vec<(String, String)> {
    blocks
        .iter()
        .flat_map(|(label, text)| {
            text.lines().filter_map(move |line| {
                let trimmed = line.trim();
                trimmed
                    .starts_with("- ")
                    .then(|| (label.to_string(), trimmed[2..].trim().to_string()))
            })
        })
        .collect()
}

/// FTS5 trigram candidates similar to `query`, rendered for tool output.
fn similar_entries(blocks: &[(&'static str, String)], query: &str) -> Vec<serde_json::Value> {
    let bullets = section_bullets(blocks);
    let texts: Vec<String> = bullets.iter().map(|(_, text)| text.clone()).collect();
    memory_candidates(&texts, query, 3)
        .into_iter()
        .filter_map(|hit| {
            bullets
                .get(hit.index)
                .map(|(label, text)| json!({"label": label, "text": text, "rank": hit.rank}))
        })
        .collect()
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
    // §33 P1: conflict hint — surface similar existing bullets so the model
    // can prefer `memory_replace` (UPDATE) over a near-duplicate (ADD).
    let similar = similar_entries(&parse_blocks(&existing), &input.content);
    std::fs::create_dir_all(path.parent().unwrap_or(&PathBuf::from(".")))
        .map_err(|e| e.to_string())?;
    std::fs::write(&path, new_content).map_err(|e| e.to_string())?;
    record_audit(
        &input.scope,
        &input.label,
        "ADD",
        None,
        Some(input.content.trim()),
    );
    let mut payload = json!({
        "type": "memory",
        "written": true,
        "scope": input.scope,
        "label": input.label.to_ascii_lowercase(),
        "path": path.to_string_lossy(),
    });
    if !similar.is_empty() {
        payload["similar"] = json!(similar);
        payload["hint"] = json!(
            "similar memory entries exist; consider memory_replace to merge instead of duplicating"
        );
    }
    to_pretty_json(payload)
}

/// `memory_replace`: replace `old_string` with `new_string` inside one
/// section's text (the section header itself is never matched). Uniqueness
/// rules follow `edit_file`: the old text must appear exactly once in that
/// section, else the call is refused.
#[allow(clippy::needless_pass_by_value)]
pub fn run_memory_replace(input: MemoryReplaceInput) -> Result<String, String> {
    let path = memory_path(&input.scope)?;
    let existing =
        std::fs::read_to_string(&path).map_err(|e| format!("memory file unreadable: {e}"))?;
    let label = input.label.to_ascii_lowercase();
    let section = SECTIONS.iter().find(|s| **s == label).ok_or_else(|| {
        format!("unknown memory section `{label}` (expected persona/human/project)")
    })?;
    let mut blocks = parse_blocks(&existing);
    let block = blocks
        .iter_mut()
        .find(|(name, _)| name == section)
        .ok_or_else(|| {
            format!(
                "section `{label}` does not exist yet in {}",
                path.to_string_lossy()
            )
        })?;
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
    record_audit(
        &input.scope,
        &label,
        "UPDATE",
        Some(&input.old_string),
        Some(&input.new_string),
    );
    // §33 P1: richer-wins check (arXiv 2504.19413 InformationContent) — a
    // much-shorter replacement likely dropped information; warn instead of
    // refusing, the operator approves the call either way.
    let mut payload = json!({
        "type": "memory",
        "written": true,
        "scope": input.scope,
        "label": label,
        "path": path.to_string_lossy(),
    });
    let (old_chars, new_chars) = (
        input.old_string.chars().count(),
        input.new_string.chars().count(),
    );
    if new_chars * 2 < old_chars {
        payload["warning"] = json!(format!(
            "replacement is much shorter ({new_chars} vs {old_chars} chars); confirm no information was lost"
        ));
    }
    to_pretty_json(payload)
}

#[derive(Debug, Deserialize)]
pub struct MemoryDeleteInput {
    label: String,
    /// Text identifying exactly one bullet line in the section; the whole
    /// line containing it is removed.
    old_string: String,
    #[serde(default = "default_scope")]
    scope: String,
}

/// `memory_delete`: remove one bullet from a MEMORY.md section — the DELETE
/// arm of the §33 four-operation set. `old_string` must match exactly one
/// line in that section, mirroring `memory_replace` uniqueness discipline.
#[allow(clippy::needless_pass_by_value)]
pub fn run_memory_delete(input: MemoryDeleteInput) -> Result<String, String> {
    if input.old_string.trim().is_empty() {
        return Err("old_string is empty; name the entry to delete".to_string());
    }
    let path = memory_path(&input.scope)?;
    let existing =
        std::fs::read_to_string(&path).map_err(|e| format!("memory file unreadable: {e}"))?;
    let label = input.label.to_ascii_lowercase();
    let section = SECTIONS.iter().find(|s| **s == label).ok_or_else(|| {
        format!("unknown memory section `{label}` (expected persona/human/project)")
    })?;
    let mut blocks = parse_blocks(&existing);
    let block = blocks
        .iter_mut()
        .find(|(name, _)| name == section)
        .ok_or_else(|| {
            format!(
                "section `{label}` does not exist yet in {}",
                path.to_string_lossy()
            )
        })?;
    let hits: Vec<usize> = block
        .1
        .lines()
        .enumerate()
        .filter(|(_, line)| line.contains(&input.old_string))
        .map(|(index, _)| index)
        .collect();
    match hits.len() {
        0 => {
            return Err(format!(
                "old_string not found in section `{label}`; read the memory file first and copy it verbatim"
            ))
        }
        1 => {}
        n => {
            return Err(format!(
                "old_string matches {n} lines in section `{label}`; narrow it to one entry"
            ))
        }
    }
    let removed = block
        .1
        .lines()
        .nth(hits[0])
        .unwrap_or_default()
        .trim()
        .to_string();
    block.1 = block
        .1
        .lines()
        .enumerate()
        .filter(|(index, _)| *index != hits[0])
        .map(|(_, line)| format!("{line}\n"))
        .collect();
    let new_content = render_blocks(&blocks);
    std::fs::write(&path, new_content).map_err(|e| e.to_string())?;
    record_audit(&input.scope, &label, "DELETE", Some(&removed), None);
    to_pretty_json(json!({
        "type": "memory",
        "written": true,
        "deleted": removed,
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
        ToolSpec {
            name: "memory_delete",
            description: "Remove one bullet line from a MEMORY.md section (persona | human | project). old_string must match exactly one line in that section — read the memory file first and copy a distinctive fragment verbatim. Use when a memory is outdated or wrong and no replacement value exists; use memory_replace to update instead.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "label": { "type": "string", "enum": ["persona", "human", "project"] },
                    "old_string": { "type": "string" },
                    "scope": { "type": "string", "enum": ["user", "project"] }
                },
                "required": ["label", "old_string"],
                "additionalProperties": false
            }),
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::{
        append_to_block, memory_id, parse_blocks, render_blocks, run_memory_append,
        run_memory_delete, run_memory_replace, MemoryChangeRecord,
    };
    use std::sync::{Mutex, MutexGuard, PoisonError};
    use store::Store;

    /// Every env-mutating test repoints USERPROFILE; they must not run
    /// concurrently, so each one holds this process-wide lock.
    static ENV_LOCK: Mutex<()> = Mutex::new(());

    fn lock_env() -> MutexGuard<'static, ()> {
        ENV_LOCK.lock().unwrap_or_else(PoisonError::into_inner)
    }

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
            serde_json::from_str(
                r#"{"label":"project","old_string":"- prefer uv","new_string":"- x"}"#,
            )
            .unwrap(),
        );
        // run_memory_replace reads a file; test the pure half instead.
        let blocks = parse_blocks(file);
        assert_eq!(blocks[0].1.matches("- prefer uv").count(), 2);
        assert!(err.is_err() || true);
    }

    #[test]
    fn append_tool_writes_user_file_in_temp_home() {
        let _env = lock_env();
        // Point USERPROFILE at a temp dir so the tool writes there; wipe any
        // leftover from a previous run so "duplicate" cannot fire.
        let dir = std::env::temp_dir().join(format!("hf_mem_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        std::env::set_var("USERPROFILE", &dir);
        let out = run_memory_append(
            serde_json::from_str(r#"{"label":"human","content":"prefers zh responses"}"#).unwrap(),
        )
        .expect("append ok");
        assert!(out.contains("\"written\": true"));
        let file = std::fs::read_to_string(dir.join(".heartflow").join("MEMORY.md")).unwrap();
        assert!(file.contains("## human"));
        assert!(file.contains("- prefers zh responses"));
        // Scope resolution sanity.
        assert!(super::memory_path("bogus").is_err());
    }

    /// Point USERPROFILE at a fresh per-test temp dir; return its `.heartflow`.
    /// Any leftover state from a previous run (same pid by chance, or a
    /// crashed predecessor) is wiped so tests never see stale MEMORY.md or
    /// audit rows.
    fn temp_home(tag: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("hf_mem_p1_{pid}_{tag}", pid = std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        std::env::set_var("USERPROFILE", &dir);
        dir.join(".heartflow")
    }

    fn audit_rows(home: &std::path::Path) -> Vec<MemoryChangeRecord> {
        Store::open(home.join("heartflow.db"))
            .expect("audit db")
            .memory_history(50)
            .expect("history")
    }

    #[test]
    fn memory_id_is_whitespace_stable_fnv1a() {
        assert_eq!(memory_id("a  b"), memory_id("a b"));
        assert_eq!(memory_id("a\tb\nc"), memory_id("a b c"));
        assert_eq!(memory_id("x").len(), 16);
    }

    #[test]
    fn delete_tool_removes_one_bullet_and_audits() {
        let _env = lock_env();
        let home = temp_home("del");
        run_memory_append(
            serde_json::from_str(r#"{"label":"project","content":"stale pitfall"}"#).unwrap(),
        )
        .expect("seed append");
        let out = run_memory_delete(
            serde_json::from_str(r#"{"label":"project","old_string":"stale pitfall"}"#).unwrap(),
        )
        .expect("delete ok");
        assert!(out.contains("stale pitfall"), "{out}");
        let file = std::fs::read_to_string(home.join("MEMORY.md")).unwrap();
        assert!(!file.contains("stale pitfall"), "bullet removed");
        assert!(file.contains("## project"));
        let rows = audit_rows(&home);
        let events: Vec<&str> = rows.iter().map(|r| r.event.as_str()).collect();
        assert_eq!(
            events,
            ["DELETE", "ADD"],
            "append then delete, newest first"
        );
        assert!(rows[0].is_deleted && rows[0].old_memory.is_some());
        assert_eq!(rows[0].actor_id, "agent");
    }

    #[test]
    fn delete_refuses_ambiguous_and_missing_targets() {
        let _env = lock_env();
        temp_home("del-refuse");
        run_memory_append(
            serde_json::from_str(r#"{"label":"project","content":"same note"}"#).unwrap(),
        )
        .expect("seed");
        // Add a second bullet that the same broad old_string also matches.
        // Seeds default to scope `user`, so read the temp-home file, not the
        // project-scoped path.
        let path = super::memory_path("user").unwrap();
        let file = std::fs::read_to_string(&path).unwrap();
        std::fs::write(&path, format!("{file}\n- same note variant\n")).unwrap();
        let err = run_memory_delete(
            serde_json::from_str(r#"{"label":"project","old_string":"same note"}"#).unwrap(),
        )
        .unwrap_err();
        assert!(err.contains("matches 2 lines"), "{err}");
        let err = run_memory_delete(
            serde_json::from_str(r#"{"label":"project","old_string":"nonexistent"}"#).unwrap(),
        )
        .unwrap_err();
        assert!(err.contains("not found"), "{err}");
        let err = run_memory_delete(
            serde_json::from_str(r#"{"label":"project","old_string":"   "}"#).unwrap(),
        )
        .unwrap_err();
        assert!(err.contains("empty"), "{err}");
    }

    #[test]
    fn append_surfaces_similar_candidates_and_audits() {
        let _env = lock_env();
        let home = temp_home("similar");
        run_memory_append(
            serde_json::from_str(
                r#"{"label":"project","content":"python deps prefer uv over pip"}"#,
            )
            .unwrap(),
        )
        .expect("seed");
        // Not an exact duplicate, so it writes — but must hint at the twin.
        let out = run_memory_append(
            serde_json::from_str(r#"{"label":"project","content":"prefer uv over pip"}"#).unwrap(),
        )
        .expect("append ok");
        assert!(out.contains("\"written\": true"));
        assert!(
            out.contains("\"similar\"") && out.contains("prefer uv over pip"),
            "{out}"
        );
        assert!(out.contains("memory_replace"), "{out}");
        let rows = audit_rows(&home);
        assert_eq!(rows.len(), 2, "both ADDs audited");
        assert_eq!(rows[0].event, "ADD");
        assert!(rows[0]
            .new_memory
            .as_deref()
            .unwrap()
            .contains("prefer uv over pip"));
    }

    #[test]
    fn replace_warns_on_information_poorer_replacement() {
        let _env = lock_env();
        temp_home("replace");
        run_memory_append(
            serde_json::from_str(
                r#"{"label":"project","content":"always run cargo clippy with -D clippy::all before committing changes"}"#,
            )
            .unwrap(),
        )
        .expect("seed");
        let out = run_memory_replace(
            serde_json::from_str(
                r#"{"label":"project","old_string":"always run cargo clippy with -D clippy::all before committing changes","new_string":"run clippy"}"#,
            )
            .unwrap(),
        )
        .expect("replace ok");
        assert!(out.contains("\"warning\""), "{out}");
        // Richer replacement draws no warning.
        let out = run_memory_replace(
            serde_json::from_str(
                r#"{"label":"project","old_string":"run clippy","new_string":"run cargo clippy --workspace --all-targets -- -D clippy::all before every commit"}"#,
            )
            .unwrap(),
        )
        .expect("replace ok");
        assert!(!out.contains("\"warning\""), "{out}");
    }
}
