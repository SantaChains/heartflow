//! Tool routing and MCP connection glue (cli-thinning). Holds the CLI's
//! [`ToolExecutor`] implementations — [`NativeToolExecutor`] for the built-in
//! tools and [`AgentToolExecutor`] wrapping it plus the connected MCP servers —
//! and the connect helpers that build a [`McpToolset`] from config. Extracted
//! from `main.rs` so the assembly layer stays focused on wiring.
//!
//! The toolset is shared behind an `Arc`: the multi-section shell connects
//! every server once and hands the same handle to each section, so N sections
//! cost one set of MCP server processes rather than N. [`McpClient`] serializes
//! requests per connection (internal mutex), so sharing stays correct even once
//! sections run turns concurrently.

use std::collections::HashMap;
use std::env;
use std::fmt::Write as _;
use std::path::Path;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use mcp::{HttpTransport, McpClient, McpTool, StdioTransport, Transport};
use runtime::{normalize_tool_schema, ToolError, ToolExecutor, ToolSpec};
use tools::{todo_tool_spec, TodoLedger};

use crate::config::{load_merged_mcp, McpServerConfig};
use crate::interact::{QuestionOption, UserQuestioner};
use crate::session_tools::{self, HistoryScope};
use crate::SessionShared;

/// Network-research availability for the web tools (roadmap C-1 联网三态):
/// `On` = normal; `Off` = web tools removed from the advertisement and
/// rejected on call; `Local` = web off but local knowledge retrieval
/// (`search_documents`/grep family) untouched.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum WebAccess {
    #[default]
    On,
    Off,
    Local,
}

impl WebAccess {
    pub(crate) fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "on" => Some(Self::On),
            "off" => Some(Self::Off),
            "local" => Some(Self::Local),
            _ => None,
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::On => "on",
            Self::Off => "off",
            Self::Local => "local",
        }
    }

    pub(crate) fn web_enabled(self) -> bool {
        self == Self::On
    }

    pub(crate) fn as_u8(self) -> u8 {
        self as u8
    }

    pub(crate) fn from_u8(raw: u8) -> Self {
        match raw {
            1 => Self::Off,
            2 => Self::Local,
            _ => Self::On,
        }
    }
}

/// §27 P5 read ledger (2026-12-01 session audit): the audited agent session
/// spent over half of its 63 `read_file` calls re-reading identical windows of
/// unchanged files — the model cannot see its own redundancy from inside the
/// transcript. The ledger records every successful read as
/// (canonical path, start line, window length) → (mtime, size, times seen), so
/// an identical re-read of an unchanged file is tagged in the tool result with
/// a `readLedger` banner: the model still receives the full content (zero
/// behavior risk), but now sees that it already has it, and the transcript
/// carries a machine-countable marker for `scripts/audit_session.py`.
///
/// Session-lifetime state, never persisted: a resumed session legitimately
/// re-reads (its earlier transcript was replayed, not guaranteed visible).
#[derive(Debug, Default)]
pub(crate) struct ReadLedger {
    records: Mutex<HashMap<ReadWindowKey, ReadRecord>>,
}

/// One distinct read window. `start_line`/`num_lines` come from the read
/// output itself, so the default window (`{"path": p}`) and the explicit
/// equivalent (`{"offset": 0, "limit": 2000}`) share one key.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ReadWindowKey {
    path: String,
    start_line: usize,
    num_lines: usize,
}

#[derive(Debug, Clone, Copy)]
struct ReadRecord {
    mtime: SystemTime,
    size: u64,
    times: u64,
}

impl ReadLedger {
    /// Record a successful read and report whether it duplicates a previous
    /// read of the same window on an unchanged file (mtime+size match), as
    /// `Some(times_seen)`. A re-read after the file changed is legitimate and
    /// merely refreshes the stamp; unreadable metadata records nothing (the
    /// file vanished between read and stat — no duplicate can be claimed).
    fn observe(&self, output: &serde_json::Value) -> Option<u64> {
        let file = output.get("file")?;
        let path = file.get("filePath")?.as_str()?.to_string();
        let start_line = usize::try_from(file.get("startLine")?.as_u64()?).ok()?;
        let num_lines = usize::try_from(file.get("numLines")?.as_u64()?).ok()?;
        let metadata = std::fs::metadata(&path).ok()?;
        let mtime = metadata.modified().ok()?;
        let size = metadata.len();
        let key = ReadWindowKey {
            path,
            start_line,
            num_lines,
        };
        let mut records = self
            .records
            .lock()
            // Poison recovery, not `expect`: the ledger's entries are mutually
            // independent (the 工具入参校验缓存 family), so a panicked sibling
            // cannot make a recovered guard lie — same idiom as
            // `storage.rs::lock_state`.
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match records.get_mut(&key) {
            Some(record) if record.mtime == mtime && record.size == size => {
                record.times += 1;
                Some(record.times)
            }
            Some(record) => {
                record.mtime = mtime;
                record.size = size;
                record.times = 1;
                None
            }
            None => {
                records.insert(
                    key,
                    ReadRecord {
                        mtime,
                        size,
                        times: 1,
                    },
                );
                None
            }
        }
    }

    /// §40 promotion: per-path re-read totals (summed across windows of the
    /// same file), hottest first, for files whose window count crossed
    /// `threshold`. A threshold hit is "the session keeps opening this file"
    /// — the raw material of the promotion pipeline's hot-file source.
    pub(crate) fn hot_entries(&self, threshold: u64) -> Vec<(String, u64)> {
        let records = self
            .records
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut totals: HashMap<String, u64> = HashMap::new();
        for (key, record) in records.iter() {
            if record.times >= threshold {
                *totals.entry(key.path.clone()).or_default() += record.times;
            }
        }
        let mut out: Vec<(String, u64)> = totals.into_iter().collect();
        out.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        out
    }
}

pub(crate) struct NativeToolExecutor {
    todo: Arc<TodoLedger>,
    questioner: Option<Arc<dyn UserQuestioner>>,
    /// §27 P5: duplicate-read detector; see [`ReadLedger`]. Shared with
    /// `SessionState` so the §40 promotion pipeline reads the same ledger.
    reads: Arc<ReadLedger>,
    /// Shared with `SessionState` so the 联网三态 flips from anywhere (REPL
    /// command or TUI keybind) without a runtime rebuild: the model sees the
    /// new tool advertisement on its very next request.
    web_access: Arc<AtomicU8>,
    /// §18 S1: the active conversation's state, read by the session-recall
    /// tools for the current conversation's id (the `session_read` default)
    /// and archive location. Nothing is written through it here.
    state: SessionShared,
}

impl NativeToolExecutor {
    pub(crate) fn new(
        questioner: Option<Arc<dyn UserQuestioner>>,
        web_access_arc: Arc<AtomicU8>,
        todo: Arc<TodoLedger>,
        reads: Arc<ReadLedger>,
        state: SessionShared,
    ) -> Self {
        Self {
            // §26 P1: the ledger lives in `SessionState`, so the save path can
            // stamp its projection into snapshots and a resume can restore it.
            todo,
            reads,
            web_access: web_access_arc,
            questioner,
            state,
        }
    }

    fn web_enabled(&self) -> bool {
        WebAccess::from_u8(self.web_access.load(Ordering::Relaxed)).web_enabled()
    }

    /// `session_search` / `session_read` (§18 S1). The two identity fields are
    /// copied off the shared state in one short lock; the history is then read
    /// without holding it, so a concurrent save is never held up by a search.
    fn run_session_tool(&self, tool_name: &str, input: &str) -> Result<String, ToolError> {
        session_tools::run(tool_name, input, &HistoryScope::of(&self.state))
    }

    fn run_ask_user(&self, input: &str) -> Result<String, ToolError> {
        let questioner = self.questioner.as_ref().ok_or_else(|| {
            ToolError::new("ask_user requires an interactive session".to_string())
        })?;
        let value: serde_json::Value = serde_json::from_str(input)
            .map_err(|error| ToolError::new(format!("invalid tool input JSON: {error}")))?;
        let question = value
            .get("question")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| ToolError::new("ask_user needs a question".to_string()))?;
        let options: Vec<QuestionOption> = value
            .get("options")
            .and_then(serde_json::Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|item| QuestionOption {
                        label: item
                            .get("label")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        description: item
                            .get("description")
                            .and_then(serde_json::Value::as_str)
                            .map(str::to_string),
                    })
                    .collect()
            })
            .unwrap_or_default();
        let multi = value
            .get("multi")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        questioner
            .ask(question, &options, multi)
            .map_err(ToolError::new)
    }

    /// `read_file` with the §27 P5 duplicate-read banner: on success the
    /// ledger observes the output and, for an identical re-read of an
    /// unchanged file, appends a top-level `readLedger` field. The content
    /// itself is never withheld or trimmed — the banner is advisory only.
    fn run_read_file_ledgered(&self, input: &str) -> Result<String, ToolError> {
        let value: serde_json::Value = serde_json::from_str(input).map_err(|error| {
            ToolError::with_hint(
                format!("invalid tool input JSON: {error}"),
                "arguments must be one JSON object matching the tool's input_schema; check quote escaping and trailing commas",
            )
        })?;
        let output = tools::execute_tool("read_file", &value).map_err(ToolError::new)?;
        if let Ok(mut parsed) = serde_json::from_str::<serde_json::Value>(&output) {
            if let Some(times_seen) = self.reads.observe(&parsed) {
                if let Some(object) = parsed.as_object_mut() {
                    object.insert(
                        "readLedger".to_string(),
                        serde_json::json!({
                            "duplicateOfPreviousRead": true,
                            "timesSeen": times_seen,
                            "note": "this exact window of an unchanged file was already returned earlier in this session; its content is still in your transcript unless a compaction happened since - prefer reusing it over reading again",
                        }),
                    );
                }
                return serde_json::to_string_pretty(&parsed)
                    .map_err(|error| ToolError::new(error.to_string()));
            }
        }
        Ok(output)
    }
}

impl ToolExecutor for NativeToolExecutor {
    fn execute(&self, tool_name: &str, input: &str) -> Result<String, ToolError> {
        if tool_name == "todo_write" {
            return self
                .todo
                .write(input)
                .map_err(|e| ToolError::new(e.to_string()));
        }
        if tool_name == "ask_user" {
            return self.run_ask_user(input);
        }
        if tool_name == "read_file" {
            return self.run_read_file_ledgered(input);
        }
        if matches!(tool_name, "session_search" | "session_read") {
            return self.run_session_tool(tool_name, input);
        }
        if !self.web_enabled() && matches!(tool_name, "web_search" | "web_fetch") {
            return Err(ToolError::new(format!(
                "web access is {} for this session; use /web on to re-enable",
                WebAccess::from_u8(self.web_access.load(Ordering::Relaxed)).label()
            )));
        }
        let value = serde_json::from_str(input).map_err(|error| {
            ToolError::with_hint(
                format!("invalid tool input JSON: {error}"),
                "arguments must be one JSON object matching the tool's input_schema; check quote escaping and trailing commas",
            )
        })?;
        tools::execute_tool(tool_name, &value).map_err(ToolError::new)
    }

    fn specs(&self) -> Vec<ToolSpec> {
        let mut tool_specs = tools::mvp_tool_specs();
        tool_specs.push(todo_tool_spec());
        tool_specs.push(tools::ask_user_tool_spec());
        // §18 S1: recall over saved conversations. Read-only and local, so
        // they are always advertised.
        tool_specs.push(tools::session_search_tool_spec());
        tool_specs.push(tools::session_read_tool_spec());
        tool_specs.push(tools::verify_graphics_tool_spec());
        // The web pair rides the 联网三态 switch: filtered out entirely when
        // the session runs with web access off/local.
        if self.web_enabled() {
            tool_specs.push(tools::web_fetch_tool_spec());
            tool_specs.push(tools::web_search_tool_spec());
        }
        tool_specs.push(tools::generate_image_tool_spec());
        // Document search needs the external rga binary; advertise the
        // tool only when it exists so the model never sees a dead entry.
        if runtime::rga_available() {
            tool_specs.push(tools::search_documents_tool_spec());
        }
        tool_specs
            .into_iter()
            .map(|spec| ToolSpec {
                name: spec.name.to_string(),
                description: spec.description.to_string(),
                input_schema: spec.input_schema,
            })
            .collect()
    }

    fn pending_tasks(&self) -> usize {
        self.todo.pending_tasks()
    }

    fn begin_request(&self) {
        if let Some(hint) = self.todo.begin_request() {
            // Structured log, not stdout: the TUI owns the terminal while a
            // turn runs and a printed line would corrupt its frame.
            tracing::info!(target: "heartflow::todo", %hint, "previous request's todo list paused");
        }
    }

    fn is_concurrent_safe(&self, tool_name: &str) -> bool {
        // Pure reads, searches and a network fetch mutate no workspace state, so
        // several may overlap. bash and write/edit/patch/generate_image touch the
        // workspace, todo_write mutates the shared ledger, and ask_user needs the
        // terminal; each must run alone. The session-recall tools only read the
        // saved history (§18 S1).
        matches!(
            tool_name,
            "read_file"
                | "glob_search"
                | "grep_search"
                | "search_files"
                | "search_documents"
                | "verify_graphics"
                | "web_fetch"
                | "web_search"
                | "session_search"
                | "session_read"
        )
    }

    fn seed_plan(&self, input: &str) -> Result<String, ToolError> {
        self.todo
            .write(input)
            .map_err(|e| ToolError::new(e.to_string()))
    }
}

/// One connected MCP server with its advertised tools.
struct McpServerTools {
    name: String,
    client: McpClient,
    tools: Vec<McpTool>,
    /// `[mcp.servers.NAME] read_only = true`: force every tool here to be
    /// treated as read-only, overriding the server's own annotations.
    config_read_only: bool,
}

/// MCP tool namespace: every tool is exposed as `mcp__<server>__<tool>` so
/// native tools keep precedence and names stay collision-free.
pub(crate) struct McpToolset {
    servers: Vec<McpServerTools>,
}

impl McpToolset {
    /// Namespaced names of every MCP tool that is safe to expose in
    /// `read-only`/`plan` modes: those the server annotates `readOnlyHint`, plus
    /// every tool of a server the config marks `read_only`.
    pub(crate) fn read_only_tool_names(&self) -> Vec<String> {
        self.servers
            .iter()
            .flat_map(|server| server.tools.iter().map(move |tool| (server, tool)))
            .filter(|(server, tool)| server.config_read_only || tool.read_only)
            .map(|(server, tool)| format!("mcp__{}__{}", server.name, tool.name))
            .collect()
    }

    /// Total advertised tools across every connected server (§27 P2): the
    /// input to the deferral predicate.
    pub(crate) fn tool_count(&self) -> usize {
        self.servers.iter().map(|server| server.tools.len()).sum()
    }
}

/// Routes tool calls between the native tools and connected MCP servers. The
/// toolset is shared (`Arc`) so the multi-section shell connects every server
/// once and every section routes through the same handles.
pub(crate) struct AgentToolExecutor {
    native: NativeToolExecutor,
    mcp: Arc<McpToolset>,
    /// §41: the lifecycle hook bus — `tool_pre` gates every execution here
    /// (exit 2 denies), `tool_post` observes the outcome. An unconfigured
    /// workspace holds an empty bus, which spawns nothing.
    hooks: Arc<crate::hooks::HookBus>,
}

impl AgentToolExecutor {
    pub(crate) fn new(
        mcp: Arc<McpToolset>,
        questioner: Option<Arc<dyn UserQuestioner>>,
        web_access_arc: Arc<AtomicU8>,
        todo: Arc<TodoLedger>,
        hooks: Arc<crate::hooks::HookBus>,
        state: SessionShared,
    ) -> Self {
        // The read ledger belongs to the session, not to one executor: a
        // runtime rebuild (/effort, /model) constructs a fresh executor that
        // must keep counting against the same duplicate-read history. Cloned
        // in its own statement — the state lock is never held across the
        // construction below (the debug tripwire forbids it).
        let reads = crate::storage::lock_state(&state).read_ledger.clone();
        Self {
            native: NativeToolExecutor::new(questioner, web_access_arc, todo, reads, state),
            mcp,
            hooks,
        }
    }

    /// Shared handle to the plan ledger. The task-loop orchestrator reads this
    /// to verify completion without going through the model.
    pub(crate) fn todo_ledger(&self) -> Arc<TodoLedger> {
        Arc::clone(&self.native.todo)
    }

    /// Namespaced read-only MCP tool names, so a rebuilt permission policy can
    /// keep them usable under `read-only`/`plan` after a mode switch.
    pub(crate) fn mcp_read_only_names(&self) -> Vec<String> {
        self.mcp.read_only_tool_names()
    }

    fn call_mcp(&self, route: &str, input: &str) -> Result<String, ToolError> {
        let (server_name, tool_name) = route
            .split_once("__")
            .ok_or_else(|| ToolError::new(format!("malformed mcp tool name: mcp__{route}")))?;
        let server = self
            .mcp
            .servers
            .iter()
            .find(|server| server.name == server_name)
            .ok_or_else(|| ToolError::new(format!("unknown mcp server: {server_name}")))?;
        let arguments = serde_json::from_str(input)
            .map_err(|error| ToolError::new(format!("invalid tool input JSON: {error}")))?;
        let result = server
            .client
            .call_tool(tool_name, &arguments)
            .map_err(|error| ToolError::new(error.to_string()))?;
        if result.is_error {
            Err(ToolError::new(result.text))
        } else {
            Ok(result.text)
        }
    }
}

/// MCP tools above this count are deferred (roadmap §27 P2): their schemas
/// leave the per-request tools array and are materialized only through
/// `search_tools`, so the prompt stops growing linearly with server tool
/// counts. Native tools are the always-loaded core.
pub(crate) const MCP_DEFERRED_THRESHOLD: usize = 24;
/// Default number of matches `search_tools` returns.
const SEARCH_TOOLS_DEFAULT_LIMIT: usize = 5;

/// The §27 P2 discovery metatool: keyword search over deferred MCP tools that
/// returns each hit's full call schema. Follows the Codex `tool_search`
/// protocol: the result text carries everything needed to call the tool, and
/// the tools array is not rebuilt — the model relies on the transcript.
fn search_tools_spec() -> ToolSpec {
    ToolSpec {
        name: "search_tools".to_string(),
        description: "Search deferred MCP tools by keyword. Returns each matching tool's full \
             definition (name and input schema) so it can be called directly afterwards. \
             mcp__ tools beyond the always-loaded core are deferred and must be discovered \
             here before first use."
            .to_string(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "query": {
                    "type": "string",
                    "description": "Keywords matched against tool names, descriptions and schema fields."
                },
                "limit": {
                    "type": "integer",
                    "description": "Maximum matches to return (default 5)."
                }
            },
            "required": ["query"]
        }),
    }
}

/// One deferred tool's searchable text: namespaced name, description and a
/// flattened projection of the schema's property names and enum values, so a
/// query on a parameter concept finds the tool that takes it.
fn deferred_haystack(server: &str, tool: &McpTool) -> String {
    let mut hay = format!("mcp__{server}__{} {}", tool.name, tool.description);
    if let Some(properties) = tool
        .input_schema
        .get("properties")
        .and_then(|value| value.as_object())
    {
        for (key, value) in properties {
            hay.push(' ');
            hay.push_str(key);
            hay.push(' ');
            hay.push_str(&value.to_string());
        }
    }
    hay.to_lowercase()
}

impl AgentToolExecutor {
    /// Total MCP tool count across servers.
    fn mcp_tool_count(&self) -> usize {
        self.mcp.tool_count()
    }

    /// Deferred flag: MCP schemas leave the request once the total crosses the
    /// threshold. Never partial — either every MCP tool is advertised or the
    /// set is deferred wholesale, so the model never sees an arbitrary subset.
    fn mcp_deferred(&self) -> bool {
        self.mcp_tool_count() > MCP_DEFERRED_THRESHOLD
    }

    /// `search_tools(query, limit)`: rank deferred tools by keyword overlap and
    /// render the winners with their full input schemas.
    fn run_search_tools(&self, input: &str) -> Result<String, ToolError> {
        let views: Vec<(&str, &[McpTool])> = self
            .mcp
            .servers
            .iter()
            .map(|server| (server.name.as_str(), server.tools.as_slice()))
            .collect();
        search_deferred_tools(&views, input)
    }
}

/// Pure core of `search_tools`, split out so tests can drive it without an
/// MCP connection. Parses `{query, limit}`, ranks by keyword overlap over the
/// searchable haystacks and renders complete call definitions.
fn search_deferred_tools(servers: &[(&str, &[McpTool])], input: &str) -> Result<String, ToolError> {
    let value: serde_json::Value = serde_json::from_str(input)
        .map_err(|error| ToolError::new(format!("invalid tool input JSON: {error}")))?;
    let query = value
        .get("query")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if query.is_empty() {
        return Err(ToolError::new(
            "search_tools needs a non-empty query".to_string(),
        ));
    }
    let limit = value
        .get("limit")
        .and_then(serde_json::Value::as_u64)
        .map_or(SEARCH_TOOLS_DEFAULT_LIMIT, |limit| {
            limit.clamp(1, 20) as usize
        });
    let tokens: Vec<&str> = query
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .filter(|token| token.len() >= 2)
        .collect();
    if tokens.is_empty() {
        return Err(ToolError::new(format!(
            "query {query:?} has no searchable keywords"
        )));
    }
    let mut scored: Vec<(usize, String, &McpTool)> = servers
        .iter()
        .flat_map(|(server, tools)| tools.iter().map(move |tool| (*server, tool)))
        .map(|(server, tool)| {
            let hay = deferred_haystack(server, tool);
            let score = tokens
                .iter()
                .map(|token| hay.matches(token).take(4).count())
                .sum();
            (score, format!("mcp__{server}__{}", tool.name), tool)
        })
        .filter(|(score, _, _)| *score > 0)
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    if scored.is_empty() {
        return Ok(format!(
            "No deferred MCP tool matches {query:?}. Deferred tools stay hidden until \
             discovered here; the always-loaded native tools cover common operations."
        ));
    }
    let mut out = String::from("Matching tools (call by name; schemas are complete):");
    for (_, name, tool) in scored.into_iter().take(limit) {
        let _ = write!(
            out,
            "\n\n{name} — {}\ninput_schema: {}",
            tool.description,
            serde_json::to_string(&tool.input_schema).unwrap_or_else(|_| "{}".to_string())
        );
    }
    Ok(out)
}

impl ToolExecutor for AgentToolExecutor {
    fn set_web_access(&self, access: u8) {
        self.native.web_access.store(access, Ordering::Relaxed);
    }

    fn mcp_read_only_names(&self) -> Vec<String> {
        self.mcp_read_only_names()
    }

    fn execute(&self, tool_name: &str, input: &str) -> Result<String, ToolError> {
        // Host-reserved name: an MCP server can never shadow it because every
        // MCP tool is namespaced behind the `mcp__` prefix checked below.
        if tool_name == "search_tools" {
            return self.run_search_tools(input);
        }
        // §41: the hook gate runs before every execution, native and MCP
        // alike. Exit 2 denies and its stderr becomes the refusal; anything
        // else fails open. An empty bus returns at once, costing nothing.
        self.hooks
            .pre_tool(tool_name, input)
            .map_err(ToolError::new)?;
        let started = std::time::Instant::now();
        let result = if let Some(route) = tool_name.strip_prefix("mcp__") {
            self.call_mcp(route, input)
        } else {
            self.native.execute(tool_name, input)
        };
        self.hooks.post_tool(
            tool_name,
            result.is_err(),
            started.elapsed().as_millis() as u64,
        );
        result
    }

    fn pending_tasks(&self) -> usize {
        self.native.pending_tasks()
    }

    fn begin_request(&self) {
        self.native.begin_request();
    }

    fn seed_plan(&self, input: &str) -> Result<String, ToolError> {
        self.native.seed_plan(input)
    }

    fn is_concurrent_safe(&self, tool_name: &str) -> bool {
        if tool_name == "search_tools" {
            // Pure read over the in-memory deferred catalog.
            return true;
        }
        if tool_name.starts_with("mcp__") {
            // A namespaced MCP tool overlaps only when it (or its server) is
            // annotated read-only; mutating tools run alone. Reuses the same
            // read-only set the permission policy relies on.
            self.mcp
                .read_only_tool_names()
                .iter()
                .any(|name| name == tool_name)
        } else {
            self.native.is_concurrent_safe(tool_name)
        }
    }

    fn specs(&self) -> Vec<ToolSpec> {
        let mut specs = self.native.specs();
        // §27 P2: past the threshold, MCP schemas stop riding every request.
        // `search_tools` materializes them on demand instead; the prompt stops
        // growing linearly with the server fleet.
        if self.mcp_deferred() {
            specs.push(search_tools_spec());
            return specs;
        }
        for server in &self.mcp.servers {
            for tool in &server.tools {
                let mut input_schema = tool.input_schema.clone();
                normalize_tool_schema(&mut input_schema);
                specs.push(ToolSpec {
                    name: format!("mcp__{}__{}", server.name, tool.name),
                    description: format!("[mcp:{}] {}", server.name, tool.description),
                    input_schema,
                });
            }
        }
        specs
    }
}

/// Connect every configured MCP server; failures isolate to one server and
/// never block startup.
pub(crate) fn connect_mcp_servers(cwd: &Path, home: &Path) -> McpToolset {
    connect_mcp_servers_with(cwd, home, &[])
}

/// [`connect_mcp_servers`] with caller-provided additions (§43 批次 C: an
/// ACP client's `mcpServers` ride the session/new request). Extra entries
/// win on name collision — the client explicitly named what it wants.
pub(crate) fn connect_mcp_servers_with(
    cwd: &Path,
    home: &Path,
    extra: &[(String, McpServerConfig)],
) -> McpToolset {
    let mut settings = load_merged_mcp(cwd, home);
    for (name, config) in extra {
        settings.servers.insert(name.clone(), config.clone());
    }
    let mut servers = Vec::new();
    for (name, config) in settings.servers {
        match connect_mcp_server(&name, &config) {
            Ok(handle) => {
                tracing::debug!(server = %name, tools = handle.tools.len(), "mcp server connected");
                servers.push(handle);
            }
            Err(error) => {
                tracing::warn!(server = %name, error = %error, "mcp server failed; skipped");
            }
        }
    }
    McpToolset { servers }
}

fn connect_mcp_server(name: &str, config: &McpServerConfig) -> Result<McpServerTools, String> {
    // The handshake (`initialize` + `tools/list`) is idempotent, so it is safe
    // to retry with backoff on a transient failure. Tool *calls* are not
    // retried here: they can mutate state, so a failure is surfaced to the
    // model, which decides whether to try again.
    const MAX_ATTEMPTS: u32 = 3;
    let mut last_error = String::from("mcp server connection failed");
    for attempt in 0..MAX_ATTEMPTS {
        if attempt > 0 {
            std::thread::sleep(std::time::Duration::from_millis(200 * u64::from(attempt)));
        }
        match try_connect_mcp(name, config) {
            Ok(server) => return Ok(server),
            Err(error) => last_error = error,
        }
    }
    Err(last_error)
}

fn try_connect_mcp(name: &str, config: &McpServerConfig) -> Result<McpServerTools, String> {
    let transport = build_mcp_transport(config)?;
    let client = McpClient::connect(transport).map_err(|error| error.to_string())?;
    let tools = client.list_tools().map_err(|error| error.to_string())?;
    Ok(McpServerTools {
        name: name.to_string(),
        client,
        tools,
        config_read_only: config.read_only,
    })
}

/// Pick the transport from the config: an `url` selects Streamable-HTTP, else
/// spawn the stdio `command`. HTTP header values may reference `${VAR}`.
fn build_mcp_transport(config: &McpServerConfig) -> Result<Box<dyn Transport>, String> {
    if let Some(url) = &config.url {
        let headers = config
            .headers
            .iter()
            .map(|(key, value)| (key.clone(), expand_env_vars(value)))
            .collect();
        let bearer = config
            .bearer_token_env
            .as_ref()
            .and_then(|var| env::var(var).ok())
            .filter(|token| !token.is_empty());
        HttpTransport::new(url.clone(), headers, bearer)
            .map(|transport| Box::new(transport) as Box<dyn Transport>)
            .map_err(|error| error.to_string())
    } else {
        StdioTransport::spawn(&config.command, &config.args, &config.env)
            .map(|transport| Box::new(transport) as Box<dyn Transport>)
            .map_err(|error| error.to_string())
    }
}

/// Substitute every `${NAME}` in `value` with the environment variable, using
/// an empty string when it is unset (so a missing secret yields an empty
/// header rather than a literal placeholder).
pub(crate) fn expand_env_vars(value: &str) -> String {
    let mut out = String::new();
    let mut rest = value;
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        if let Some(end) = after.find('}') {
            let name = &after[..end];
            out.push_str(&env::var(name).unwrap_or_default());
            rest = &after[end + 1..];
        } else {
            out.push_str("${");
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod deferred_tests {
    use super::{search_deferred_tools, search_tools_spec, MCP_DEFERRED_THRESHOLD};
    use mcp::McpTool;

    fn tool(name: &str, description: &str, schema: serde_json::Value) -> McpTool {
        McpTool {
            name: name.to_string(),
            description: description.to_string(),
            input_schema: schema,
            read_only: false,
        }
    }

    fn fleet(count: usize) -> Vec<McpTool> {
        (0..count)
            .map(|index| {
                tool(
                    &format!("tool_{index}"),
                    &format!("utility number {index}"),
                    serde_json::json!({"type": "object", "properties": {}}),
                )
            })
            .collect()
    }

    #[test]
    fn finds_tool_by_name_description_and_schema_field() {
        let tools = vec![
            tool(
                "send_email",
                "Send an email via SMTP",
                serde_json::json!({
                    "type": "object",
                    "properties": {"recipient": {"type": "string"}}
                }),
            ),
            tool(
                "resize_image",
                "Scale a picture",
                serde_json::json!({"type": "object"}),
            ),
        ];
        let servers = vec![("mailer", tools.as_slice())];
        let by_name = search_deferred_tools(&servers, r#"{"query":"send_email"}"#).expect("ok");
        assert!(by_name.contains("mcp__mailer__send_email"));
        let by_schema = search_deferred_tools(&servers, r#"{"query":"recipient"}"#).expect("ok");
        assert!(by_schema.contains("send_email"));
        assert!(!by_schema.contains("resize_image"));
    }

    #[test]
    fn renders_complete_schema_and_respects_limit() {
        let tools: Vec<McpTool> = (0..8)
            .map(|index| {
                tool(
                    &format!("query_database_{index}"),
                    "database search",
                    serde_json::json!({"type": "object"}),
                )
            })
            .collect();
        let servers = vec![("db", tools.as_slice())];
        let out = search_deferred_tools(&servers, r#"{"query":"database","limit":2}"#).expect("ok");
        assert_eq!(out.matches("mcp__db__query_database_").count(), 2);
        assert!(out.contains("input_schema"));
    }

    #[test]
    fn no_match_reports_silence_not_error() {
        let tools = fleet(3);
        let servers = vec![("x", tools.as_slice())];
        let out = search_deferred_tools(&servers, r#"{"query":"nonexistent"}"#).expect("ok");
        assert!(out.contains("No deferred MCP tool matches"));
    }

    #[test]
    fn empty_query_is_an_error() {
        let tools = fleet(3);
        let servers = vec![("x", tools.as_slice())];
        assert!(search_deferred_tools(&servers, r#"{"query":""}"#).is_err());
        assert!(search_deferred_tools(&servers, r#"{}"#).is_err());
    }

    #[test]
    fn metatool_schema_requires_query() {
        let spec = search_tools_spec();
        assert_eq!(spec.name, "search_tools");
        assert_eq!(
            spec.input_schema
                .get("required")
                .and_then(|value| value.as_array()),
            Some(&vec![serde_json::Value::String("query".to_string())])
        );
    }

    #[test]
    fn threshold_is_conservative_but_not_aggressive() {
        // The deferral contract must engage well before prompt growth becomes
        // the dominant cost, yet small fleets (the common case) stay verbatim.
        assert!((16..=48).contains(&MCP_DEFERRED_THRESHOLD));
    }
}

#[cfg(test)]
mod read_ledger_tests {
    use super::NativeToolExecutor;
    use runtime::ToolExecutor;
    use std::sync::atomic::AtomicU8;
    use std::sync::Arc;

    fn executor() -> NativeToolExecutor {
        NativeToolExecutor::new(
            None,
            Arc::new(AtomicU8::new(0)),
            Arc::new(tools::TodoLedger::new()),
            Arc::new(super::ReadLedger::default()),
            crate::storage::new_session_state(),
        )
    }

    /// §41 wiring invariant, executor-level half: a `tool_pre` hook exit 2
    /// surfaces as a tool error through [`AgentToolExecutor::execute`] —
    /// the gate runs before any dispatch, native and MCP alike. The other
    /// half (the policy denies first, so a denied tool never reaches this
    /// gate) is the runtime's authorize-then-execute order, pinned by the
    /// permissions tests.
    #[test]
    fn a_denying_hook_surfaces_as_a_tool_error_through_the_executor() {
        let bus = crate::hooks::HookBus::from_rules(&[provider::HookRule {
            event: Some("tool_pre".to_string()),
            command: Some(if cfg!(windows) {
                "$host.ui.WriteErrorLine('blocked by audit'); exit 2".to_string()
            } else {
                // Quoted: the assertion below matches the spaced text, and an
                // unquoted hyphenated literal fails it on unix (CI 2026-12-13).
                "echo 'blocked by audit' >&2; exit 2".to_string()
            }),
            matcher: None,
            timeout_ms: None,
        }]);
        let exec = super::AgentToolExecutor::new(
            Arc::new(super::McpToolset {
                servers: Vec::new(),
            }),
            None,
            Arc::new(AtomicU8::new(0)),
            Arc::new(tools::TodoLedger::new()),
            Arc::new(bus),
            crate::storage::new_session_state(),
        );
        let error = exec.execute("glob_search", "{}").expect_err("hook denies");
        assert!(error.to_string().contains("blocked by audit"), "{error}");
        // And the empty bus passes everything through untouched — whatever
        // the native outcome, it carries no hook refusal.
        let clean = super::AgentToolExecutor::new(
            Arc::new(super::McpToolset {
                servers: Vec::new(),
            }),
            None,
            Arc::new(AtomicU8::new(0)),
            Arc::new(tools::TodoLedger::new()),
            Arc::new(crate::hooks::HookBus::default()),
            crate::storage::new_session_state(),
        );
        match clean.execute("glob_search", "{}") {
            Ok(_) => {}
            Err(error) => assert!(
                !error.to_string().contains("blocked by audit"),
                "an empty bus never denies: {error}"
            ),
        }
    }

    fn temp_file(tag: &str, content: &str) -> String {
        let path =
            std::env::temp_dir().join(format!("hf_read_ledger_{}_{}.txt", std::process::id(), tag));
        std::fs::write(&path, content).expect("write temp file");
        path.to_string_lossy().into_owned()
    }

    fn read(executor: &NativeToolExecutor, path: &str, extra: &str) -> String {
        let input = format!(r#"{{"path": "{}"{}}}"#, path.replace('\\', "\\\\"), extra);
        executor
            .execute("read_file", &input)
            .expect("read_file must succeed")
    }

    #[test]
    fn identical_reread_is_tagged_with_times_seen() {
        let executor = executor();
        let path = temp_file("dup", "alpha\nbeta\ngamma\n");
        let first = read(&executor, &path, "");
        assert!(
            !first.contains("readLedger"),
            "first read must not carry the duplicate banner"
        );
        let second = read(&executor, &path, "");
        assert!(second.contains("\"duplicateOfPreviousRead\": true"));
        assert!(second.contains("\"timesSeen\": 2"));
        // Content is preserved verbatim: the banner is advisory only.
        assert!(second.contains("gamma"));
    }

    #[test]
    fn changed_file_reread_is_not_tagged_and_resets_the_streak() {
        let executor = executor();
        let path = temp_file("changed", "one\n");
        read(&executor, &path, "");
        std::fs::write(&path, "one\ntwo\n").expect("rewrite temp file");
        let after_change = read(&executor, &path, "");
        assert!(
            !after_change.contains("readLedger"),
            "a re-read after the file changed is legitimate"
        );
        let second = read(&executor, &path, "");
        assert!(second.contains("\"timesSeen\": 2"));
    }

    #[test]
    fn a_different_window_is_not_a_duplicate() {
        let executor = executor();
        let path = temp_file("window", "l1\nl2\nl3\nl4\nl5\n");
        read(&executor, &path, "");
        let other = read(&executor, &path, r#", "offset": 1, "limit": 2"#);
        assert!(
            !other.contains("readLedger"),
            "a different (start_line, num_lines) window is a distinct key"
        );
        // The identical-window duplicate from the second read still counts.
        let repeat = read(&executor, &path, "");
        assert!(repeat.contains("\"timesSeen\": 2"));
    }

    #[test]
    fn default_and_explicit_equivalent_window_share_one_key() {
        let executor = executor();
        let path = temp_file("normalize", "a\nb\nc\n");
        // First read uses the default window; the second spells out the
        // equivalent (offset 0, limit 2000 = the runtime default). Both land
        // on the same (start_line, num_lines) key because the key comes from
        // the output payload, not the raw arguments.
        read(&executor, &path, "");
        let explicit = read(&executor, &path, r#", "offset": 0, "limit": 2000"#);
        assert!(explicit.contains("\"duplicateOfPreviousRead\": true"));
    }
}
