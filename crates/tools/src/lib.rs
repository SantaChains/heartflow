use runtime::{
    apply_patch, edit_file, execute_bash, glob_search, grep_search, read_file, search_documents,
    search_files, write_file, BashCommandInput, DocSearchInput, GrepSearchInput, PatchChange,
};
use schemars::generate::SchemaSettings;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{json, Value};

mod graphics;
mod image;
mod memory;
mod search;
mod site_policy;
mod todo;
mod web;

pub use graphics::{verify_graphics, GraphicsReport};
pub use image::{
    attachment_media_type, generate_image, read_image_attachment, GenerateImageInput,
    GenerateImageReport, ImageConfig,
};
pub use memory::{
    memory_tool_specs, run_memory_append, run_memory_delete, run_memory_replace, MemoryAppendInput,
    MemoryDeleteInput, MemoryReplaceInput,
};
pub use todo::{task_id, todo_tool_spec, TodoItem, TodoLedger, TodoStatus};
pub use web::{
    web_fetch, web_search, web_search_with, WebFetchInput, WebFetchReport, WebSearchHit,
    WebSearchInput, WebSearchOptions, WebSearchReport,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolManifestEntry {
    pub name: String,
    pub source: ToolSource,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolSource {
    Base,
    Conditional,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToolRegistry {
    entries: Vec<ToolManifestEntry>,
}

impl ToolRegistry {
    #[must_use]
    pub fn new(entries: Vec<ToolManifestEntry>) -> Self {
        Self { entries }
    }

    #[must_use]
    pub fn entries(&self) -> &[ToolManifestEntry] {
        &self.entries
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolSpec {
    pub name: &'static str,
    pub description: &'static str,
    pub input_schema: Value,
}

/// Render a `T`'s schemars-derived schema into a provider-ready JSON-Schema
/// object: no `$schema` keyword and subschemas inlined (no `$defs`/`$ref`), so
/// it drops straight into a tool's `input_schema`. Used for the newer tools so
/// their field docs and the wire schema can never drift apart.
fn tool_input_schema<T: JsonSchema>() -> Value {
    let settings = SchemaSettings::default().with(|s| {
        s.meta_schema = None;
        s.inline_subschemas = true;
    });
    let schema = settings.into_generator().into_root_schema_for::<T>();
    serde_json::to_value(schema).unwrap_or_else(|_| json!({ "type": "object" }))
}

/// Input to `search_files`. Field docs become the schema descriptions.
#[derive(Debug, Deserialize, JsonSchema)]
struct SearchFilesInput {
    /// Fuzzy query matched against each file path (folder and file name),
    /// ranked like `fzf`. Non-interactive: returns text, never a picker UI.
    query: String,
    /// Directory to search under; defaults to the current working directory.
    #[serde(default)]
    path: Option<String>,
    /// Maximum number of best-ranked paths to return (default 50, max 500).
    #[serde(default)]
    limit: Option<usize>,
}

/// One edit in an `apply_patch` batch.
#[derive(Debug, Deserialize, JsonSchema)]
struct ApplyPatchChange {
    /// File to create or edit.
    path: String,
    /// Exact text to locate. Leave empty to write `new_string` as the whole file.
    #[serde(default)]
    old_string: String,
    /// Replacement text, or the full file content when `old_string` is empty.
    new_string: String,
    /// Replace every match of `old_string` (default: it must match exactly once).
    #[serde(default)]
    replace_all: bool,
}

/// Input to `apply_patch`: an ordered, atomic batch of edits across files.
#[derive(Debug, Deserialize, JsonSchema)]
struct ApplyPatchInput {
    /// Edits to apply together. All are validated first; if any `old_string`
    /// is missing or ambiguous nothing is written.
    changes: Vec<ApplyPatchChange>,
}

/// Glob search accepts one pattern or an array; arrays match in a single
/// crawl via globset, so cost grows with files visited, not pattern count.
#[must_use]
fn glob_search_tool_spec() -> ToolSpec {
    ToolSpec {
        name: "glob_search",
        description: "Find files by glob pattern. Accepts one glob string or an array of globs; an array matches all patterns in a single crawl, so prefer [\"**/*.rs\", \"**/*.toml\"] over two calls. Gitignore'd trees (build output) are skipped.",
        input_schema: json!({
            "type": "object",
            "properties": {
                "pattern": {
                    "anyOf": [
                        { "type": "string" },
                        { "type": "array", "items": { "type": "string" }, "minItems": 1 }
                    ]
                },
                "path": { "type": "string" }
            },
            "required": ["pattern"],
            "additionalProperties": false
        }),
    }
}

#[must_use]
pub fn mvp_tool_specs() -> Vec<ToolSpec> {
    let mut specs = vec![
        ToolSpec {
            name: "bash",
            description: "Execute a shell command in the current workspace. Uses PowerShell on Windows (pwsh preferred) and sh elsewhere; write portable commands. Match the real platform before assuming a binary exists: on Windows the interpreter is `python` (not `python3`) and the shell is PowerShell, elsewhere `python3`/sh; prefer `uv` for Python environments when present. stdout/stderr come back in separate fields with the real exit code: do NOT append `2>&1` to capture errors (on PowerShell 7.2+ that reroutes error records and can drop them). Exit code 141/143 usually means the downstream pipe closed or the timeout fired (SIGPIPE/SIGTERM), not that the command logic failed — check the output fields before retrying.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "command": { "type": "string" },
                    "timeout": { "type": "integer", "minimum": 1 },
                    "description": { "type": "string" },
                    "run_in_background": { "type": "boolean" },
                    "dangerouslyDisableSandbox": { "type": "boolean" }
                },
                "required": ["command"],
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "read_file",
            description: "Read a text file from the workspace. When you already know the region you need, pass offset and limit to read only those lines instead of the whole file; locate code with grep_search or search_files first.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "offset": { "type": "integer", "minimum": 0 },
                    "limit": { "type": "integer", "minimum": 1 }
                },
                "required": ["path"],
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "write_file",
            description: "Write a text file in the workspace.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "content": { "type": "string" }
                },
                "required": ["path", "content"],
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "edit_file",
            description: "Replace text in a workspace file. `old_string` must appear exactly once unless `replace_all` is true; when it appears several times the call is refused (rather than editing the first hit), so either make it unique — include surrounding lines — or set `replace_all`. Read the file first and copy `old_string` verbatim, including indentation. Use write_file to replace a file whole, and apply_patch for several coordinated edits.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "old_string": { "type": "string" },
                    "new_string": { "type": "string" },
                    "replace_all": { "type": "boolean" }
                },
                "required": ["path", "old_string", "new_string"],
                "additionalProperties": false
            }),
        },
        glob_search_tool_spec(),
        ToolSpec {
            name: "grep_search",
            description: "Search file contents with a regex pattern. Searches plain-text source files only; it cannot see inside binaries, PDFs, Office files or archives. For text inside zip/tar/docx/pdf documents use search_documents when it is offered.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "pattern": { "type": "string" },
                    "path": { "type": "string" },
                    "glob": { "type": "string" },
                    "output_mode": {
                        "type": "string",
                        "enum": ["files_with_matches", "content", "count"],
                        "description": "files_with_matches (default) lists paths, content prints matching lines, count returns per-file match counts."
                    },
                    "-B": { "type": "integer", "minimum": 0 },
                    "-A": { "type": "integer", "minimum": 0 },
                    "-C": { "type": "integer", "minimum": 0 },
                    "context": { "type": "integer", "minimum": 0 },
                    "-n": { "type": "boolean" },
                    "-i": { "type": "boolean" },
                    "type": { "type": "string" },
                    "head_limit": { "type": "integer", "minimum": 1 },
                    "offset": { "type": "integer", "minimum": 0 },
                    "multiline": { "type": "boolean" }
                },
                "required": ["pattern"],
                "additionalProperties": false
            }),
        },
        search_files_tool_spec(),
        apply_patch_tool_spec(),
    ];
    // §33 P0: the agent's self-edit path into MEMORY.md sections. Gated as
    // writers (see `permissions.rs`), so approval still applies.
    specs.extend(memory_tool_specs());
    specs
}

/// `search_documents` spec: regex search through document/archive content via
/// an external `rga` (ripgrep-all), which owns the parsing and its cache.
/// Registered only when `rga` is on PATH, so the model never sees (and never
/// calls) a tool that cannot run; without it, plain-text search stays on
/// `grep_search`.
#[must_use]
pub fn search_documents_tool_spec() -> ToolSpec {
    ToolSpec {
        name: "search_documents",
        description: "Search the extracted text INSIDE documents and archives (zip, tar, tar.gz, tgz, gz, docx, pdf, epub and more) with a regex. Powered by the external `rga` (ripgrep-all) binary; only registered when it is on PATH. Hits inside archives are reported as `archive.zip!inner/path` with line numbers. Use grep_search for plain source files and this for specifications, manuals, changelogs or backups shipped as documents.",
        input_schema: json!({
            "type": "object",
            "properties": {
                "pattern": { "type": "string" },
                "path": { "type": "string" },
                "case_insensitive": { "type": "boolean" },
                "glob": { "type": "string" },
                "head_limit": { "type": "integer", "minimum": 1, "maximum": 500 }
            },
            "required": ["pattern", "path"],
            "additionalProperties": false
        }),
    }
}

/// `apply_patch` spec: schema generated from `ApplyPatchInput` via schemars.
#[must_use]
fn apply_patch_tool_spec() -> ToolSpec {
    ToolSpec {
        name: "apply_patch",
        description: "Apply a batch of edits across one or more files in a single call. Each change is a precise string replacement (or a whole-file write when old_string is empty); multiple changes may touch the same file. All changes are validated before any write, so a missing or ambiguous old_string aborts the whole batch. Prefer this over many edit_file calls for a coordinated multi-file change; it returns a real diff per file.",
        input_schema: tool_input_schema::<ApplyPatchInput>(),
    }
}

/// `search_files` spec: its `input_schema` is generated from `SearchFilesInput`
/// via schemars. Split out so `mvp_tool_specs` stays within the line budget.
#[must_use]
fn search_files_tool_spec() -> ToolSpec {
    ToolSpec {
        name: "search_files",
        description: "Find files by fuzzy-matching a query against their paths, best match first. Use when you roughly remember a name and want the closest files; honours .gitignore. Returns plain text paths (no interactive picker).",
        input_schema: tool_input_schema::<SearchFilesInput>(),
    }
}

/// Ask-the-user tool: the model pauses and requests a decision from the human.
/// Execution lives in the CLI layer (it needs a real terminal); this crate
/// only owns the wire spec.
#[must_use]
pub fn ask_user_tool_spec() -> ToolSpec {
    ToolSpec {
        name: "ask_user",
        description: "Ask the user a question and wait for their answer. Use when a decision needs human judgment: ambiguous requirements, destructive actions, or missing information that cannot be inferred. Offer concise options when possible; the user can always answer in free text.",
        input_schema: json!({
            "type": "object",
            "properties": {
                "question": { "type": "string" },
                "options": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "label": { "type": "string" },
                            "description": { "type": "string" }
                        },
                        "required": ["label"],
                        "additionalProperties": false
                    }
                },
                "multi": { "type": "boolean" }
            },
            "required": ["question"],
            "additionalProperties": false
        }),
    }
}

/// Session-recall tools (roadmap §18 S1): the agent's read-only window onto
/// the user's saved conversation history. Execution lives in the CLI layer —
/// the history store and the compaction archive are CLI-owned storage — so
/// this crate owns only the wire specs, the same split as `ask_user`.
#[must_use]
pub fn session_search_tool_spec() -> ToolSpec {
    ToolSpec {
        name: "session_search",
        description: "Search the user's saved conversation history and return matching snippets, each with the conversation it belongs to and its position there. Covers every heartflow session saved on this machine, including messages that were later compacted out of a session. Use it to recall what was discussed, decided or attempted before — in this or an earlier session — instead of guessing or asking again. The query is matched as one literal phrase, not as separate keywords, so search a distinctive word or short phrase. Hits are listed most recent conversation first and, inside one, oldest message first. Read the surrounding exchange afterwards with session_read.",
        input_schema: json!({
            "type": "object",
            "properties": {
                "query": { "type": "string" },
                "limit": { "type": "integer", "minimum": 1, "maximum": 50 },
                "session_id": {
                    "type": "string",
                    "description": "Restrict the search to one conversation. Omit to search every conversation."
                }
            },
            "required": ["query"],
            "additionalProperties": false
        }),
    }
}

/// `session_read` spec: one page of a saved conversation, oldest first.
#[must_use]
pub fn session_read_tool_spec() -> ToolSpec {
    ToolSpec {
        name: "session_read",
        description: "Read part of a saved conversation, oldest first: the user's messages, the assistant's replies, and each tool call with its result. With no session_id it reads the current conversation. A long conversation may have had its earlier part compacted out of the current transcript; that history is kept and is read with source=\"archive\", so work you can no longer see in your context can be recovered here. Set compact=true to skim many messages as one line each. Each page reports the offset to pass next.",
        input_schema: json!({
            "type": "object",
            "properties": {
                "session_id": {
                    "type": "string",
                    "description": "Conversation to read; its id appears in session_search and session_read output. Omit for the current conversation."
                },
                "source": {
                    "type": "string",
                    "enum": ["live", "archive"],
                    "description": "live (default) reads the conversation's current transcript; archive reads the earlier messages a compaction removed from it."
                },
                "offset": { "type": "integer", "minimum": 0 },
                "limit": { "type": "integer", "minimum": 1, "maximum": 100 },
                "compact": { "type": "boolean" }
            },
            "additionalProperties": false
        }),
    }
}

/// Structural check for model-generated graphic files: magic bytes for real
/// images, XML parsing for SVG, tag balance for HTML.
#[must_use]
pub fn verify_graphics_tool_spec() -> ToolSpec {
    ToolSpec {
        name: "verify_graphics",
        description: "Verify a graphic file you produced: image signatures and real dimensions (png/jpg/gif/webp/bmp), strict XML parsing for SVG, tag balance for HTML. Always run this after writing a graphic artifact; you cannot see the file, this can.",
        input_schema: json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" }
            },
            "required": ["path"],
            "additionalProperties": false
        }),
    }
}

/// Fetch an external URL over HTTP(S) and return extracted text. SSRF-guarded:
/// only http/https, and loopback/private/link-local/metadata hosts are rejected.
#[must_use]
pub fn web_fetch_tool_spec() -> ToolSpec {
    ToolSpec {
        name: "web_fetch",
        description: "Fetch a URL over HTTP(S) and return its text as lightweight markdown (headings, list items, and links preserved as [text](url), not one flattened line). Use to read documentation, APIs, or web pages when you need external information. Non-http(s) URLs and private/loopback/cloud-metadata hosts are refused for safety; sites on the blocked list fail with their reason. Long pages are selected by blocks: pass `query` (what you want from this page) so the surviving blocks are the ones that match it — if nothing matched, the report says so instead of pretending the query steered it. A truncated report names `nextOffset`; fetch the same URL again with offset=<nextOffset> for the next part (query keeps biasing page one, later pages are plain windows). A cached reply says so in its text with its age; pass refresh=true to force the wire. Set raw=true for the untransformed body. Successful fetches are cached with a TTL (search pages 30 min, docs/API 7 days, others 6 hours); robots.txt is honoured, same-host requests are paced, and 429/502/503/504 back off automatically honouring Retry-After.",
        input_schema: json!({
            "type": "object",
            "properties": {
                "url": { "type": "string" },
                "raw": { "type": "boolean" },
                "query": { "type": "string" },
                "refresh": { "type": "boolean" },
                "offset": { "type": "integer", "minimum": 0, "description": "block to start from on a truncated page; use nextOffset from the previous report" }
            },
            "required": ["url"],
            "additionalProperties": false
        }),
    }
}

/// Search the web and return ranked (title, URL, snippet) references. Pairs with
/// `web_fetch`: search to discover the right page, then fetch the URL you want.
#[must_use]
pub fn web_search_tool_spec() -> ToolSpec {
    ToolSpec {
        name: "web_search",
        description: "Search the web with a text query and return ranked results as (title, URL, snippet) references, not page bodies. Use it to discover which page answers a question, then web_fetch the URL you want. Asks several keyless engines at once and merges them: each hit lists its engines and rank in each, so a URL several engines agree on is the safer pick. Engines that fail are named in `failed`, never silently replaced; an engine that answered off-topic (at most half of the query's terms in its results) stands aside into `failed` too when another engine is on-topic, and every engine off-topic keeps the results with a note. Links on the blocked-site list (anti-bot walls, JS-only shells — web_fetch cannot read them) are removed before ranking and counted in `excluded`; do not try to fetch those. Default engines are ddg and bing; HEARTFLOW_SEARCH_ENGINES may add structured endpoints that skip HTML scraping entirely: hn (Hacker News via its official API — dated and scored, the right first stop for tech-current events and community discussions), arxiv, github, crossref, wayback, wikipedia[:lang], searxng:<instance>. The default pair scrapes HTML SERPs: Bing routes by mkt (a CN exit no longer pins the query to the Chinese index) but still answers with whatever its market index ranks, and DuckDuckGo is frequently bot-gated from datacenter IPs. For facts and recency, prefer a structured engine over scraping: `hn` for discussions/news, the site adapters for papers/code/citations, and web_fetch on the official source you already know. max_results defaults to 8, capped at 25.",
        input_schema: json!({
            "type": "object",
            "properties": {
                "query": { "type": "string" },
                "max_results": { "type": "integer", "minimum": 1, "maximum": 25 },
                "freshness": {
                    "type": "string",
                    "enum": ["day", "week", "month", "year"],
                    "description": "Restrict to recently published/updated pages when the engine supports a server-side time filter (searxng, hn); HTML SERPs ignore it."
                }
            },
            "required": ["query"],
            "additionalProperties": false
        }),
    }
}

/// Dispatch one tool by wire name and return its serialized output.
///
/// # Errors
/// Fails when the tool name is unknown, the input JSON does not deserialize
/// into the tool's schema, or the underlying tool execution fails (each tool
/// reports its own failure modes as the error string).
pub fn execute_tool(name: &str, input: &Value) -> Result<String, String> {
    match name {
        "bash" => from_value::<BashCommandInput>(input).and_then(run_bash),
        "read_file" => from_value::<ReadFileInput>(input).and_then(run_read_file),
        "write_file" => from_value::<WriteFileInput>(input).and_then(run_write_file),
        "edit_file" => from_value::<EditFileInput>(input).and_then(run_edit_file),
        "glob_search" => from_value::<GlobSearchInputValue>(input).and_then(run_glob_search),
        "grep_search" => from_value::<GrepSearchInput>(input).and_then(run_grep_search),
        "search_files" => from_value::<SearchFilesInput>(input).and_then(run_search_files),
        "search_documents" => from_value::<DocSearchInput>(input).and_then(run_search_documents),
        "apply_patch" => from_value::<ApplyPatchInput>(input).and_then(run_apply_patch),
        "verify_graphics" => from_value::<VerifyGraphicsInput>(input).and_then(run_verify_graphics),
        "web_fetch" => from_value::<WebFetchInput>(input).and_then(run_web_fetch),
        "web_search" => from_value::<WebSearchInput>(input).and_then(run_web_search),
        "memory_append" => from_value::<MemoryAppendInput>(input).and_then(run_memory_append),
        "memory_replace" => from_value::<MemoryReplaceInput>(input).and_then(run_memory_replace),
        "memory_delete" => from_value::<MemoryDeleteInput>(input).and_then(run_memory_delete),
        "generate_image" => from_value::<GenerateImageInput>(input).and_then(run_generate_image),
        _ => Err(format!("unsupported tool: {name}")),
    }
}

fn from_value<T: for<'de> Deserialize<'de>>(input: &Value) -> Result<T, String> {
    serde_json::from_value(input.clone()).map_err(|error| error.to_string())
}

fn run_bash(input: BashCommandInput) -> Result<String, String> {
    serde_json::to_string_pretty(&execute_bash(input).map_err(|error| error.to_string())?)
        .map_err(|error| error.to_string())
}

#[allow(clippy::needless_pass_by_value)]
fn run_read_file(input: ReadFileInput) -> Result<String, String> {
    to_pretty_json(read_file(&input.path, input.offset, input.limit).map_err(|e| io_to_string(&e))?)
}

#[allow(clippy::needless_pass_by_value)]
fn run_write_file(input: WriteFileInput) -> Result<String, String> {
    let output = write_file(&input.path, &input.content).map_err(|e| io_to_string(&e))?;
    let changed = vec![std::path::PathBuf::from(&input.path)];
    attach_post_edit_diagnostics(output, &changed)
}

#[allow(clippy::needless_pass_by_value)]
fn run_edit_file(input: EditFileInput) -> Result<String, String> {
    let output = edit_file(
        &input.path,
        &input.old_string,
        &input.new_string,
        input.replace_all.unwrap_or(false),
    )
    .map_err(|e| io_to_string(&e))?;
    let changed = vec![std::path::PathBuf::from(&input.path)];
    attach_post_edit_diagnostics(output, &changed)
}

#[allow(clippy::needless_pass_by_value)]
fn run_glob_search(input: GlobSearchInputValue) -> Result<String, String> {
    to_pretty_json(
        glob_search(&input.pattern.patterns(), input.path.as_deref())
            .map_err(|e| io_to_string(&e))?,
    )
}

#[allow(clippy::needless_pass_by_value)]
fn run_grep_search(input: GrepSearchInput) -> Result<String, String> {
    to_pretty_json(grep_search(&input).map_err(|e| io_to_string(&e))?)
}

#[allow(clippy::needless_pass_by_value)]
fn run_search_files(input: SearchFilesInput) -> Result<String, String> {
    to_pretty_json(
        search_files(&input.query, input.path.as_deref(), input.limit)
            .map_err(|e| io_to_string(&e))?,
    )
}

#[allow(clippy::needless_pass_by_value)]
fn run_search_documents(input: DocSearchInput) -> Result<String, String> {
    to_pretty_json(search_documents(&input).map_err(|error| error.to_string())?)
}

#[allow(clippy::needless_pass_by_value)]
fn run_apply_patch(input: ApplyPatchInput) -> Result<String, String> {
    let changed: Vec<std::path::PathBuf> = input
        .changes
        .iter()
        .map(|change| std::path::PathBuf::from(&change.path))
        .collect();
    let changes: Vec<PatchChange> = input
        .changes
        .into_iter()
        .map(|change| PatchChange {
            path: change.path,
            old_string: change.old_string,
            new_string: change.new_string,
            replace_all: change.replace_all,
        })
        .collect();
    let output = apply_patch(&changes).map_err(|e| io_to_string(&e))?;
    attach_post_edit_diagnostics(output, &changed)
}

/// Roadmap §6 "write-after diagnosis": on a Rust-relevant change, run
/// `cargo check --message-format=short` and fold the verdict into the same
/// tool result the model reads. A check that could not run is either absent
/// (`None`, nothing to say) or reported under `degraded` - it never fails the
/// tool call, and every skip lands in the bounded ledger `hf doctor` shows.
fn attach_post_edit_diagnostics<T: serde::Serialize>(
    output: T,
    changed: &[std::path::PathBuf],
) -> Result<String, String> {
    let mut value = serde_json::to_value(&output).map_err(|error| error.to_string())?;
    if let Some(diagnostics) = runtime::run_post_edit_diagnostics(changed) {
        value["postEditDiagnostics"] =
            serde_json::to_value(&diagnostics).map_err(|error| error.to_string())?;
    }
    serde_json::to_string_pretty(&value).map_err(|error| error.to_string())
}

fn to_pretty_json<T: serde::Serialize>(value: T) -> Result<String, String> {
    serde_json::to_string_pretty(&value).map_err(|error| error.to_string())
}

fn io_to_string(error: &std::io::Error) -> String {
    error.to_string()
}

#[derive(Debug, Deserialize)]
struct ReadFileInput {
    path: String,
    offset: Option<usize>,
    limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
struct WriteFileInput {
    path: String,
    content: String,
}

#[derive(Debug, Deserialize)]
struct EditFileInput {
    path: String,
    old_string: String,
    new_string: String,
    replace_all: Option<bool>,
}

/// `pattern` accepts one glob string or an array of them; arrays match in a
/// single crawl via globset (cost grows with files visited, not patterns).
#[derive(Debug, Deserialize)]
struct GlobSearchInputValue {
    pattern: GlobPattern,
    path: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum GlobPattern {
    One(String),
    Many(Vec<String>),
}

impl GlobPattern {
    fn patterns(&self) -> Vec<String> {
        match self {
            GlobPattern::One(pattern) => vec![pattern.clone()],
            GlobPattern::Many(patterns) => patterns.clone(),
        }
    }
}

#[derive(Debug, Deserialize)]
struct VerifyGraphicsInput {
    path: String,
}

#[allow(clippy::needless_pass_by_value)]
fn run_verify_graphics(input: VerifyGraphicsInput) -> Result<String, String> {
    to_pretty_json(verify_graphics(&input.path).map_err(|error| error.to_string())?)
}

#[allow(clippy::needless_pass_by_value)]
fn run_web_fetch(input: WebFetchInput) -> Result<String, String> {
    to_pretty_json(web_fetch(&input).map_err(|error| error.to_string())?)
}

#[allow(clippy::needless_pass_by_value)]
fn run_web_search(input: WebSearchInput) -> Result<String, String> {
    to_pretty_json(web_search(&input).map_err(|error| error.to_string())?)
}

/// Text-to-image tool spec. Provider-agnostic: uses an OpenAI-compatible
/// `/images/generations` endpoint configured through the environment, so it stays
/// opt-in and never shadows the chat provider's credentials.
#[must_use]
pub fn generate_image_tool_spec() -> ToolSpec {
    ToolSpec {
        name: "generate_image",
        description: "Generate an image from a text prompt via an OpenAI-compatible image endpoint and save it to a file. Only available when the operator configures HEARTFLOW_IMAGE_API_KEY (optional HEARTFLOW_IMAGE_BASE_URL, default model/size). Returns the written path; follow up with verify_graphics to confirm the file. Do not claim an image was produced unless this tool returns a path.",
        input_schema: json!({
            "type": "object",
            "properties": {
                "prompt": { "type": "string" },
                "model": { "type": "string" },
                "size": { "type": "string", "description": "e.g. 1024x1024" },
                "output_path": { "type": "string" }
            },
            "required": ["prompt"],
            "additionalProperties": false
        }),
    }
}

#[allow(clippy::needless_pass_by_value)]
fn run_generate_image(input: GenerateImageInput) -> Result<String, String> {
    to_pretty_json(generate_image(&input).map_err(|error| error.to_string())?)
}

#[cfg(test)]
mod tests {
    use super::{execute_tool, mvp_tool_specs};
    use serde_json::json;

    #[test]
    fn exposes_mvp_tools() {
        let names = mvp_tool_specs()
            .into_iter()
            .map(|spec| spec.name)
            .collect::<Vec<_>>();
        assert!(names.contains(&"bash"));
        assert!(names.contains(&"read_file"));
    }

    #[test]
    fn rejects_unknown_tool_names() {
        let error = execute_tool("nope", &json!({})).expect_err("tool should be rejected");
        assert!(error.contains("unsupported tool"));
    }

    #[test]
    fn search_files_schema_is_provider_ready() {
        let spec = mvp_tool_specs()
            .into_iter()
            .find(|spec| spec.name == "search_files")
            .expect("search_files should be advertised");
        let schema = &spec.input_schema;
        // schemars output must be a bare object schema: no `$schema` keyword and
        // `query` required, so it drops into an Anthropic tool definition as-is.
        assert_eq!(schema["type"], json!("object"));
        assert!(schema.get("$schema").is_none(), "$schema must be stripped");
        assert_eq!(schema["required"], json!(["query"]));
        assert!(schema["properties"]["query"]["description"].is_string());
    }
}
