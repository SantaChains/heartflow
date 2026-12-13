use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use api::SamplingParams;
use proxy::ProxyConfig;
use tracing::{debug, warn};

pub const DEFAULT_MODEL: &str = "mimo-v2.5-pro";
/// The output ceiling when nothing narrows it (§24 P3: raised from 4096 —
/// a real session had a tool_use argument cut exactly at 4096, wasting the
/// whole turn; under usage-based billing the ceiling does not change what is
/// actually billed, only how much room long tool inputs get).
pub const DEFAULT_MAX_TOKENS: u32 = 8192;

/// Config schema version. Readers accept older files (missing fields default),
/// tolerate unknown fields (forward compatibility), and skip broken fields.
pub const CONFIG_VERSION: u32 = 1;

const DEEPSEEK_BASE_URL: &str = "https://api.deepseek.com/v1";
const ANTHROPIC_BASE_URL: &str = "https://api.anthropic.com";
const ZAI_BASE_URL: &str = "https://api.z.ai/api/paas/v4";

/// Wire protocol spoken by a provider endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderProtocol {
    /// Anthropic `/v1/messages` dialect (also used by bridged endpoints).
    Anthropic,
    /// `OpenAI` `chat/completions` dialect (`DeepSeek` native among others).
    OpenAi,
    /// `OpenAI` `Responses` (`/v1/responses`) dialect.
    OpenAiResponses,
}

impl ProviderProtocol {
    pub(crate) fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "anthropic" => Some(Self::Anthropic),
            "openai" | "openai-compatible" | "openai_compat" => Some(Self::OpenAi),
            "openai-responses" | "responses" | "openai_responses" => Some(Self::OpenAiResponses),
            _ => None,
        }
    }

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Anthropic => "anthropic",
            Self::OpenAi => "openai",
            Self::OpenAiResponses => "openai-responses",
        }
    }
}

/// Fully resolved transport configuration for one provider.
#[derive(Debug, Clone, PartialEq)]
pub struct ProviderProfile {
    pub protocol: ProviderProtocol,
    pub base_url: String,
    pub api_key: String,
    pub auth_token: Option<String>,
    pub model: String,
    pub max_tokens: u32,
    pub reasoning_effort: Option<String>,
    /// Model context window in tokens, used to drive window-based compaction.
    /// `None` leaves window compaction off unless the env var sets it.
    pub context_window: Option<u32>,
    /// User-configured sampling knobs; an all-None value changes nothing.
    pub sampling: SamplingParams,
    /// Where `api_key` came from (§12 P-A: the credential source is part of
    /// the provider identity). Identity surfaces print this — masked, the
    /// value never — so a config-layer endpoint paired with a builtin-layer
    /// key env (the observed 401 cross-wiring) is visible at a glance.
    pub credential_source: CredentialSource,
}

/// Provenance of the active `api_key` (§12 P-A). The two-source guardrail in
/// [`materialize`] guarantees one of exactly two variants — env-var-wins-then
/// inline — so `Missing` is unreachable there and exists only for
/// hand-constructed profiles (tests, cassettes) that skip resolution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CredentialSource {
    /// The environment variable named by `api_key_env` supplied the key.
    Env { var: String },
    /// An inline `[provider] api_key` in a config file supplied the key.
    Inline,
    /// No credential (never produced by `materialize`).
    Missing,
}

impl CredentialSource {
    /// Masked one-line description for identity surfaces (`/model`, doctor):
    /// names the source, never the value.
    #[must_use]
    pub fn describe(&self) -> String {
        match self {
            Self::Env { var } => format!("env var {var}"),
            Self::Inline => String::from("inline [provider] api_key"),
            Self::Missing => String::from("missing"),
        }
    }
}

/// What the CLI resolved for the API transport before constructing a client.
#[derive(Debug, Clone, PartialEq)]
// Transient config carrier moved a handful of times per session; boxing the
// heavy variant would add indirection churn across every match for no
// observable gain.
#[allow(clippy::large_enum_variant)]
pub enum ProviderSelection {
    /// Legacy environment-driven setup (`ANTHROPIC_BASE_URL` / `ANTHROPIC_API_KEY`).
    Env {
        model: String,
    },
    Profile(ProviderProfile),
}

impl ProviderSelection {
    #[must_use]
    pub fn model(&self) -> &str {
        match self {
            Self::Env { model } => model,
            Self::Profile(profile) => &profile.model,
        }
    }

    pub fn set_model(&mut self, model: impl Into<String>) {
        let model = model.into();
        match self {
            Self::Env { model: slot } => *slot = model,
            Self::Profile(profile) => profile.model = model,
        }
    }

    /// The resolved endpoint for surface checks (`/provider` switch residue
    /// warnings). Env-driven selections resolve their endpoint at client-build
    /// time from env/builtin, not from a stored field — hence no value here.
    #[must_use]
    pub fn base_url(&self) -> Option<&str> {
        match self {
            Self::Env { .. } => None,
            Self::Profile(profile) => Some(&profile.base_url),
        }
    }

    /// The active reasoning-effort knob, if the selection carries one.
    #[must_use]
    pub fn reasoning_effort(&self) -> Option<&str> {
        match self {
            Self::Env { .. } => None,
            Self::Profile(profile) => profile.reasoning_effort.as_deref(),
        }
    }

    /// The output ceiling the active transport sends (`[provider] max_tokens`,
    /// defaulting to [`DEFAULT_MAX_TOKENS`]); `None` in env mode, which has no
    /// configured ceiling. Feeds the §24 P2 usage display (`out N/ceiling`).
    #[must_use]
    pub fn max_tokens(&self) -> Option<u32> {
        match self {
            Self::Env { .. } => None,
            Self::Profile(profile) => Some(profile.max_tokens),
        }
    }

    /// Adopt an endpoint-reported context window (e.g. a `/bootstrap` probe):
    /// keeps the ctx bar and auto-compact budget honest for the model actually
    /// in use, instead of whatever window the previous provider configured.
    /// Env-driven selections have no window knob; nothing to set there.
    pub fn set_context_window(&mut self, window: Option<u64>) {
        if let Self::Profile(profile) = self {
            profile.context_window = window.and_then(|value| u32::try_from(value).ok());
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct BuiltinProvider {
    protocol: ProviderProtocol,
    base_url: &'static str,
    api_key_env: &'static str,
    model: Option<&'static str>,
}

fn builtin_provider(name: &str) -> Option<BuiltinProvider> {
    match name {
        // 2026-11 refresh: `deepseek-flash` is the official current id
        // (V4.1-Flash); `deepseek-v4-flash` is retired-but-served and
        // `deepseek-chat`/`deepseek-reasoner` died 2026-07-24.
        "deepseek" => Some(BuiltinProvider {
            protocol: ProviderProtocol::OpenAi,
            base_url: DEEPSEEK_BASE_URL,
            api_key_env: "DEEPSEEK_API_KEY",
            model: Some("deepseek-flash"),
        }),
        "anthropic" => Some(BuiltinProvider {
            protocol: ProviderProtocol::Anthropic,
            base_url: ANTHROPIC_BASE_URL,
            api_key_env: "ANTHROPIC_API_KEY",
            model: None,
        }),
        // Domestic OpenAI-compatible flagships. Endpoints and ids verified
        // against vendor docs 2026-11; `hf models`/`/models` discovery keeps
        // the lists honest as vendors rename.
        "zhipu" => Some(BuiltinProvider {
            protocol: ProviderProtocol::OpenAi,
            base_url: "https://open.bigmodel.cn/api/paas/v4",
            api_key_env: "ZHIPU_API_KEY",
            model: Some("glm-5.3"),
        }),
        // Zhipu's international endpoint. Same GLM family as the mainland
        // `zhipu` entry under its own key namespace; model ids mirror the
        // mainland catalog and `hf models` discovery keeps them honest.
        "zai" => Some(BuiltinProvider {
            protocol: ProviderProtocol::OpenAi,
            base_url: ZAI_BASE_URL,
            api_key_env: "ZAI_API_KEY",
            model: Some("glm-5.3"),
        }),
        "kimi" => Some(BuiltinProvider {
            protocol: ProviderProtocol::OpenAi,
            base_url: "https://api.moonshot.cn/v1",
            api_key_env: "MOONSHOT_API_KEY",
            model: Some("kimi-k3.1-pro"),
        }),
        "qwen" => Some(BuiltinProvider {
            protocol: ProviderProtocol::OpenAi,
            base_url: "https://dashscope.aliyuncs.com/compatible-mode/v1",
            api_key_env: "DASHSCOPE_API_KEY",
            model: Some("qwen3.8-max"),
        }),
        "openai" => Some(BuiltinProvider {
            protocol: ProviderProtocol::OpenAi,
            base_url: "https://api.openai.com/v1",
            api_key_env: "OPENAI_API_KEY",
            model: Some("gpt-5.5"),
        }),
        _ => None,
    }
}

/// The builtin provider names, in presentation order. `/provider` lists these
/// plus any `[provider]`-configured custom transport; completion draws the
/// first-argument pool from this list, so a new builtin becomes switchable and
/// completable without touching the CLI.
#[must_use]
pub fn builtin_provider_names() -> &'static [&'static str] {
    &[
        "deepseek",
        "zai",
        "zhipu",
        "kimi",
        "qwen",
        "openai",
        "anthropic",
    ]
}

/// The endpoint a builtin provider name resolves to. The `/provider` completion
/// uses it to key into the model catalog (`provider.toml` is host-keyed), so
/// the second argument pool is that provider's known models.
#[must_use]
pub fn builtin_base_url(name: &str) -> Option<&'static str> {
    builtin_provider(name).map(|provider| provider.base_url)
}

/// The `[status]` table from `config.toml`: which segments the per-turn status
/// line shows. Every field is optional — absent means "on", reproducing the
/// pre-`[status]` behavior — and a wrong-typed value is skipped with a warning,
/// the same fault isolation every other config field gets.
///
/// `Option<bool>` (not plain `bool`) is what makes the layered merge correct:
/// it distinguishes a layer that never mentions a key from one that explicitly
/// sets `false`, so a project file toggling one segment cannot silently reset
/// the others.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StatusConfig {
    /// `ctx` progress bar with the occupancy percentage. Off: the ctx segment
    /// keeps its absolute token counts but drops the bar.
    pub context_bar: Option<bool>,
    /// Per-turn cache-hit percentage segment.
    pub cache_hit: Option<bool>,
    /// Estimated cost segment (unpriced models never show it either way).
    pub cost: Option<bool>,
    /// Session cumulative token total segment.
    pub session_total: Option<bool>,
    /// Telemetry segment labels as glyphs (`↓ in`, `↑ out`, `↻ cache`,
    /// `Σ session`, the ctx bar unlabeled) — a space-saving compact readout.
    /// Off keeps the worded labels.
    pub icons: Option<bool>,
}

impl StatusConfig {
    /// Field-by-field extraction with the same fault isolation as the rest of
    /// the config layer: one bad entry never poisons the table.
    #[must_use]
    pub fn from_table(table: &toml::Table, source: &str) -> Self {
        let Some(status) = table.get("status").and_then(toml::Value::as_table) else {
            return Self::default();
        };
        for key in status.keys() {
            if !matches!(
                key.as_str(),
                "context_bar" | "cache_hit" | "cost" | "session_total" | "icons"
            ) {
                debug!(file = %source, field = %key, "unknown [status] field; ignored");
            }
        }
        Self {
            context_bar: bool_field(status, "context_bar", source),
            cache_hit: bool_field(status, "cache_hit", source),
            cost: bool_field(status, "cost", source),
            session_total: bool_field(status, "session_total", source),
            icons: bool_field(status, "icons", source),
        }
    }

    /// Later layers win per field; an absent key never flips a segment off.
    pub fn merge(&mut self, source: Self) {
        if source.context_bar.is_some() {
            self.context_bar = source.context_bar;
        }
        if source.cache_hit.is_some() {
            self.cache_hit = source.cache_hit;
        }
        if source.cost.is_some() {
            self.cost = source.cost;
        }
        if source.session_total.is_some() {
            self.session_total = source.session_total;
        }
        if source.icons.is_some() {
            self.icons = source.icons;
        }
    }

    /// An absent key means on — the historical, all-segments default.
    #[must_use]
    pub fn context_bar_on(&self) -> bool {
        self.context_bar.unwrap_or(true)
    }

    /// An absent key means on — the historical, all-segments default.
    #[must_use]
    pub fn cache_hit_on(&self) -> bool {
        self.cache_hit.unwrap_or(true)
    }

    /// An absent key means on — the historical, all-segments default.
    #[must_use]
    pub fn cost_on(&self) -> bool {
        self.cost.unwrap_or(true)
    }

    /// An absent key means on — the historical, all-segments default.
    #[must_use]
    pub fn session_total_on(&self) -> bool {
        self.session_total.unwrap_or(true)
    }

    /// Glyph labels are opt-in: an absent key keeps the worded labels (the
    /// historical readout).
    #[must_use]
    pub fn icons_on(&self) -> bool {
        self.icons.unwrap_or(false)
    }

    /// Whether any segment would render; false means the whole line is empty.
    #[must_use]
    pub fn any_on(&self) -> bool {
        self.context_bar_on() || self.cache_hit_on() || self.cost_on() || self.session_total_on()
    }
}

/// Per-turn summary switch (roadmap §26 P2.7): `off` records nothing, `brief`
/// emits a deterministic one-block digest, `detailed` additionally asks the
/// model to polish it (the model pass is a later phase; for now `detailed`
/// behaves as `brief` and says so). Distinct from `compact::SummaryMode`,
/// which picks the *compaction* summarizer (deterministic vs model) — that
/// one lives in the runtime crate and is not a user preference.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TurnSummaryMode {
    Off,
    #[default]
    Brief,
    Detailed,
}

impl TurnSummaryMode {
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "off" | "none" => Some(Self::Off),
            "brief" | "on" => Some(Self::Brief),
            "detailed" | "full" => Some(Self::Detailed),
            _ => None,
        }
    }

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Brief => "brief",
            Self::Detailed => "detailed",
        }
    }
}

/// `[summary]` table: one optional key. `Option` keeps "never mentioned"
/// distinct from an explicit `brief`, so a later layer can set the mode
/// without an absent sibling erasing it (same discipline as `[status]`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SummaryConfig {
    pub mode: Option<TurnSummaryMode>,
}

impl SummaryConfig {
    #[must_use]
    pub fn from_table(table: &toml::Table, source: &str) -> Self {
        let Some(summary) = table.get("summary").and_then(toml::Value::as_table) else {
            return Self::default();
        };
        for key in summary.keys() {
            if key != "mode" {
                debug!(file = %source, field = %key, "unknown [summary] field; ignored");
            }
        }
        let mode = string_field(summary, "mode", source).and_then(|text| {
            let parsed = TurnSummaryMode::parse(&text);
            if parsed.is_none() {
                warn!(file = %source, value = %text, "unknown summary mode; skipped");
            }
            parsed
        });
        Self { mode }
    }

    pub fn merge(&mut self, source: Self) {
        if source.mode.is_some() {
            self.mode = source.mode;
        }
    }

    /// Absent means `brief` — the designed default, so an untouched config
    /// starts recording digests without a migration.
    #[must_use]
    pub fn mode(&self) -> TurnSummaryMode {
        self.mode.unwrap_or_default()
    }
}

/// `[journal]` table (§41): the per-project engineering journal — daily
/// markdown files under `.heartflow/journal/` capturing turn digests,
/// budget stops and session events for the operator (git-able) and for later
/// recall. Every field optional with the same layer discipline as
/// `[summary]`; `enabled` defaults to **false** — the whole feature ships
/// inert, so a workspace opts in explicitly.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JournalConfig {
    /// Master switch. False (the default) means nothing is ever written and
    /// nothing is ever injected.
    pub enabled: Option<bool>,
    /// Journal directory, relative to the workspace. Default
    /// `.heartflow/journal`.
    pub dir: Option<String>,
    /// Per-day byte ceiling: the journal never grows past this in one UTC
    /// day; further entries that day are skipped (documented, not silent
    /// truncation mid-file).
    pub max_bytes_per_day: Option<u64>,
    /// Inject a short tail of today's entries into the turn context (§41:
    /// cross-session same-day continuity). Default false — the journal is
    /// for the operator and for recall tools, not for context stuffing.
    pub inject_today_head: Option<bool>,
}

impl JournalConfig {
    #[must_use]
    pub fn from_table(table: &toml::Table, source: &str) -> Self {
        let Some(journal) = table.get("journal").and_then(toml::Value::as_table) else {
            return Self::default();
        };
        for key in journal.keys() {
            if !matches!(
                key.as_str(),
                "enabled" | "dir" | "max_bytes_per_day" | "inject_today_head"
            ) {
                debug!(file = %source, field = %key, "unknown [journal] field; ignored");
            }
        }
        Self {
            enabled: bool_field(journal, "enabled", source),
            dir: string_field(journal, "dir", source),
            max_bytes_per_day: u64_field(journal, "max_bytes_per_day", source),
            inject_today_head: bool_field(journal, "inject_today_head", source),
        }
    }

    pub fn merge(&mut self, source: Self) {
        if source.enabled.is_some() {
            self.enabled = source.enabled;
        }
        if source.dir.is_some() {
            self.dir = source.dir;
        }
        if source.max_bytes_per_day.is_some() {
            self.max_bytes_per_day = source.max_bytes_per_day;
        }
        if source.inject_today_head.is_some() {
            self.inject_today_head = source.inject_today_head;
        }
    }

    /// Absent means off — the whole feature is opt-in.
    #[must_use]
    pub fn enabled(&self) -> bool {
        self.enabled.unwrap_or(false)
    }

    /// Absent means `.heartflow/journal`.
    #[must_use]
    pub fn dir(&self) -> &str {
        self.dir.as_deref().unwrap_or(".heartflow/journal")
    }

    /// Absent means 64 KiB per UTC day.
    #[must_use]
    pub fn max_bytes_per_day(&self) -> u64 {
        self.max_bytes_per_day.unwrap_or(65_536)
    }

    /// Absent means never injected.
    #[must_use]
    pub fn inject_today_head(&self) -> bool {
        self.inject_today_head.unwrap_or(false)
    }
}

/// `[workspace]` table (§42 P0): how far the prompt builder reaches when it
/// collects instructions and a git status snapshot. Both knobs exist because
/// launching `hf` inside a nested folder of a huge monorepo otherwise drags
/// the whole repo's AGENTS.md chain and dirty-file listing into context —
/// work the turn never asked about. Every field optional with the same layer
/// discipline as `[journal]`; absent means today's behaviour (`repo` /
/// `git_root`), so nothing changes until a workspace opts in.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkspaceConfig {
    /// Git status snapshot reach: `repo` (whole repository, the default) or
    /// `cwd_subtree` (only paths under the launch directory, via a `-- .`
    /// pathspec). Unknown values are skipped with a warning.
    pub git_status_scope: Option<String>,
    /// Instruction-file reach: `git_root` (ancestor chain up to the git root,
    /// the default) or `cwd` (only the launch directory). Unknown values are
    /// skipped with a warning.
    pub instruction_scope: Option<String>,
}

impl WorkspaceConfig {
    #[must_use]
    pub fn from_table(table: &toml::Table, source: &str) -> Self {
        let Some(workspace) = table.get("workspace").and_then(toml::Value::as_table) else {
            return Self::default();
        };
        for key in workspace.keys() {
            if !matches!(key.as_str(), "git_status_scope" | "instruction_scope") {
                debug!(file = %source, field = %key, "unknown [workspace] field; ignored");
            }
        }
        let scope = |key: &str, allowed: &[&str]| -> Option<String> {
            string_field(workspace, key, source).filter(|value| {
                let ok = allowed.contains(&value.as_str());
                if !ok {
                    warn!(file = %source, field = key, value = %value, "unknown scope value; skipped");
                }
                ok
            })
        };
        Self {
            git_status_scope: scope("git_status_scope", &["repo", "cwd_subtree"]),
            instruction_scope: scope("instruction_scope", &["git_root", "cwd"]),
        }
    }

    pub fn merge(&mut self, source: Self) {
        if source.git_status_scope.is_some() {
            self.git_status_scope = source.git_status_scope;
        }
        if source.instruction_scope.is_some() {
            self.instruction_scope = source.instruction_scope;
        }
    }

    /// Absent means `repo` — the whole-repository snapshot is today's
    /// behaviour and stays the default.
    #[must_use]
    pub fn git_status_scope(&self) -> &str {
        self.git_status_scope.as_deref().unwrap_or("repo")
    }

    /// Absent means `git_root` — the ancestor chain up to the git root is
    /// today's behaviour and stays the default.
    #[must_use]
    pub fn instruction_scope(&self) -> &str {
        self.instruction_scope.as_deref().unwrap_or("git_root")
    }
}

/// One `[[hooks]]` entry (§41 A-level #2): an external command run at a
/// lifecycle event, fed the event as JSON on stdin. Trust follows the
/// source (§44 P1: ironclaw's fixed-trust criterion) — anything in a config
/// file is operator-installed and gets the observe/deny sinks; there is no
/// way for a rule to claim a higher trust level.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HookRule {
    /// One of the lifecycle event names; unknown names skip the whole entry.
    pub event: Option<String>,
    /// The command line, run through the platform shell (the bash tool's
    /// `HEARTFLOW_SHELL` resolution). Empty skips the entry.
    pub command: Option<String>,
    /// Config key `match`: for tool events, only fire when the tool name
    /// equals this value. Ignored by other events.
    pub matcher: Option<String>,
    /// Per-rule wall-clock ceiling in milliseconds; the child is killed at
    /// the deadline and the miss degrades to a warning (fail-open).
    pub timeout_ms: Option<u64>,
}

/// `[hooks]` table (§41): the lifecycle hook face. An **array of tables** —
/// `[[hooks]]` per rule — so one file can install several. Empty (the
/// default) means no hooks are ever spawned and the whole face costs
/// nothing at runtime.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HooksConfig {
    pub rules: Vec<HookRule>,
}

/// The event names a rule may name. Nine — §41.3 said "eight" but listed
/// nine; the list wins. `permission_denied` and `compact` are declared for
/// forward compatibility: their burying points need runtime-side visibility
/// (policy/compaction happen inside the runtime loop) and are a later
/// small batch, so a rule naming them today simply never fires.
pub const HOOK_EVENTS: [&str; 9] = [
    "turn_start",
    "turn_end",
    "tool_pre",
    "tool_post",
    "permission_denied",
    "budget_stop",
    "compact",
    "session_start",
    "session_end",
];

impl HooksConfig {
    #[must_use]
    pub fn from_table(table: &toml::Table, source: &str) -> Self {
        let Some(entries) = table.get("hooks").and_then(toml::Value::as_array) else {
            return Self::default();
        };
        let mut rules = Vec::new();
        for entry in entries {
            let Some(hook) = entry.as_table() else {
                warn!(file = %source, "a [hooks] entry must be a table; skipped");
                continue;
            };
            for key in hook.keys() {
                if !matches!(key.as_str(), "event" | "command" | "match" | "timeout_ms") {
                    debug!(file = %source, field = %key, "unknown [[hooks]] field; ignored");
                }
            }
            let event = string_field(hook, "event", source).filter(|value| {
                let ok = HOOK_EVENTS.contains(&value.as_str());
                if !ok {
                    warn!(file = %source, value = %value, "unknown hook event; entry skipped");
                }
                ok
            });
            let command = string_field(hook, "command", source).filter(|value| {
                let ok = !value.trim().is_empty();
                if !ok {
                    warn!(file = %source, "a hook command is empty; entry skipped");
                }
                ok
            });
            let (Some(event), Some(command)) = (event, command) else {
                continue;
            };
            rules.push(HookRule {
                event: Some(event),
                command: Some(command),
                matcher: string_field(hook, "match", source),
                timeout_ms: u64_field(hook, "timeout_ms", source).filter(|value| *value > 0),
            });
        }
        Self { rules }
    }

    /// Layers concatenate: user and project hooks both install, project
    /// rules appended after user rules. Nothing deduplicates — two identical
    /// rules are two firings, and the operator wrote both.
    pub fn merge(&mut self, source: Self) {
        self.rules.extend(source.rules);
    }
}

/// `[memory.promotion]` table (§40 P2 back half): the memory promotion
/// pipeline — recurring signals from existing ledgers (turn summaries, the
/// read ledger, plan wrap-up pitfalls) become *proposals* surfaced at the
/// turn boundary; nothing is ever written to MEMORY.md by the pipeline
/// itself, every write goes through the existing approval paths (`/remember`
/// or the Prompt-gated `memory_append`). `enabled` defaults to **false** —
/// the whole feature ships inert, so an untouched config changes nothing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MemoryPromotionConfig {
    /// Master switch. False (the default) means no proposals are ever built
    /// and the plan wrap-up keeps its legacy silent pitfall write.
    pub enabled: Option<bool>,
    /// Repeat threshold shared by the summary and hot-file sources: a goal
    /// recurring in at least this many turns of the window, or a file re-read
    /// at least this many times, becomes a candidate. Zero is treated as
    /// unset (the same guard as `[turn] max_iterations`).
    pub min_repeats: Option<u32>,
    /// How many of the newest turn summaries the repeat scan looks at.
    pub window_turns: Option<u32>,
    /// Candidates surfaced per turn (§27 P3 cap discipline applies on top:
    /// the whole optional-reminder group stays capped at two).
    pub per_turn_proposals: Option<u32>,
    /// Proposal face: `notice` (default) tells the operator to keep the
    /// candidate with `/remember`; `agent` asks the model to persist it via
    /// the Prompt-gated `memory_append`. Neither writes by itself.
    pub mode: Option<String>,
}

impl MemoryPromotionConfig {
    #[must_use]
    pub fn from_table(table: &toml::Table, source: &str) -> Self {
        let Some(memory) = table.get("memory").and_then(toml::Value::as_table) else {
            return Self::default();
        };
        for key in memory.keys() {
            if key != "promotion" {
                debug!(file = %source, field = %key, "unknown [memory] field; ignored");
            }
        }
        let Some(promotion) = memory.get("promotion").and_then(toml::Value::as_table) else {
            return Self::default();
        };
        for key in promotion.keys() {
            if !matches!(
                key.as_str(),
                "enabled" | "min_repeats" | "window_turns" | "per_turn_proposals" | "mode"
            ) {
                debug!(file = %source, field = %key, "unknown [memory.promotion] field; ignored");
            }
        }
        let mode = string_field(promotion, "mode", source).filter(|value| {
            let ok = matches!(value.as_str(), "notice" | "agent");
            if !ok {
                warn!(file = %source, value = %value, "unknown promotion mode; skipped");
            }
            ok
        });
        Self {
            enabled: bool_field(promotion, "enabled", source),
            min_repeats: u32_field(promotion, "min_repeats", source).filter(|value| *value > 0),
            window_turns: u32_field(promotion, "window_turns", source).filter(|value| *value > 0),
            per_turn_proposals: u32_field(promotion, "per_turn_proposals", source)
                .filter(|value| *value > 0),
            mode,
        }
    }

    pub fn merge(&mut self, source: Self) {
        if source.enabled.is_some() {
            self.enabled = source.enabled;
        }
        if source.min_repeats.is_some() {
            self.min_repeats = source.min_repeats;
        }
        if source.window_turns.is_some() {
            self.window_turns = source.window_turns;
        }
        if source.per_turn_proposals.is_some() {
            self.per_turn_proposals = source.per_turn_proposals;
        }
        if source.mode.is_some() {
            self.mode = source.mode;
        }
    }

    /// Absent means off — the whole pipeline is opt-in.
    #[must_use]
    pub fn enabled(&self) -> bool {
        self.enabled.unwrap_or(false)
    }

    /// Absent means 3 repeats.
    #[must_use]
    pub fn min_repeats(&self) -> usize {
        self.min_repeats.map_or(3, |value| value as usize)
    }

    /// Absent means the last 20 turn summaries.
    #[must_use]
    pub fn window_turns(&self) -> usize {
        self.window_turns.map_or(20, |value| value as usize)
    }

    /// Absent means one candidate per turn.
    #[must_use]
    pub fn per_turn_proposals(&self) -> usize {
        self.per_turn_proposals.map_or(1, |value| value as usize)
    }

    /// Absent means `notice` — the operator stays the writer.
    #[must_use]
    pub fn mode(&self) -> &str {
        self.mode.as_deref().unwrap_or("notice")
    }
}

/// `[turn]` table: the per-turn step budget, i.e. how many model requests one
/// turn may spend before it soft-lands (KI-015). Same `Option` discipline as
/// the other tables, so a layer that does not mention it never erases a value
/// set by a lower one.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TurnConfig {
    pub max_iterations: Option<u32>,
}

impl TurnConfig {
    #[must_use]
    pub fn from_table(table: &toml::Table, source: &str) -> Self {
        let Some(turn) = table.get("turn").and_then(toml::Value::as_table) else {
            return Self::default();
        };
        for key in turn.keys() {
            if key != "max_iterations" {
                debug!(file = %source, field = %key, "unknown [turn] field; ignored");
            }
        }
        // Zero or negative would stop every turn before its first request.
        let max_iterations = u32_field(turn, "max_iterations", source).filter(|value| *value > 0);
        Self { max_iterations }
    }

    pub fn merge(&mut self, source: Self) {
        if source.max_iterations.is_some() {
            self.max_iterations = source.max_iterations;
        }
    }
}

/// Source-level `[provider]` settings, safe to export: secret values never
/// appear here, only the names of the environment variables holding them.
///
/// Every field is optional so older files load unchanged and unknown fields
/// are ignored; a broken field is skipped instead of failing the whole file.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ProviderSettings {
    pub name: Option<String>,
    pub protocol: Option<ProviderProtocol>,
    pub base_url: Option<String>,
    pub api_key_env: Option<String>,
    /// Inline plaintext key written directly in `config.toml`. Distinct from
    /// `api_key_env` (which only names an env var). Env wins when set, inline is
    /// the fallback; the value is never emitted by `to_toml_string` (export stays
    /// secret-free).
    pub api_key: Option<String>,
    pub auth_token_env: Option<String>,
    pub model: Option<String>,
    pub max_tokens: Option<u32>,
    pub reasoning_effort: Option<String>,
    /// Model context window in tokens for window-based compaction.
    pub context_window: Option<u32>,
    /// User-configured sampling knobs; the default value sets none of them.
    pub sampling: SamplingParams,
    pub version: Option<u32>,
    /// `[proxy]` table: transport proxy routing. Parsed by the `proxy` crate
    /// so the resolution rules stay in one place; absent means "no opinion",
    /// and the resolver falls through to env/registry.
    pub proxy: Option<ProxyConfig>,
    /// `[status]` table: per-turn status-line segment toggles. Absent keys
    /// mean on; see [`StatusConfig`].
    pub status: StatusConfig,
    /// `[summary]` table: per-turn summary switch. See [`SummaryConfig`].
    pub summary: SummaryConfig,
    /// `[turn]` table: per-turn step budget. See [`TurnConfig`].
    pub turn: TurnConfig,
    /// `[journal]` table: per-project engineering journal (§41). See
    /// [`JournalConfig`].
    pub journal: JournalConfig,
    /// `[workspace]` table: prompt reach scopes (§42 P0). See
    /// [`WorkspaceConfig`].
    pub workspace: WorkspaceConfig,
    /// `[memory.promotion]` table: the memory promotion pipeline (§40). See
    /// [`MemoryPromotionConfig`].
    pub memory: MemoryPromotionConfig,
    /// `[hooks]` table: lifecycle hooks (§41). See [`HooksConfig`].
    pub hooks: HooksConfig,
}

impl ProviderSettings {
    /// Field-by-field extraction: one bad entry never poisons the rest.
    #[must_use]
    pub fn from_table(table: &toml::Table, source: &str) -> Self {
        let version = u32_field(table, "version", source);
        if let Some(found) = version {
            if found > CONFIG_VERSION {
                warn!(
                    file = %source,
                    found,
                    supported = CONFIG_VERSION,
                    "config version is newer; parsing with current schema"
                );
            }
        }

        // An empty `[proxy]` table carries no opinion; fold it to `None` so the
        // merge layer treats it as absent rather than an explicit reset.
        let proxy = {
            let parsed = ProxyConfig::from_table(table, source);
            (!parsed.is_empty()).then_some(parsed)
        };

        // `[status]` lives beside `[provider]`, so it parses even when the
        // provider table is missing (same reason `proxy` does).
        let status = StatusConfig::from_table(table, source);
        let summary = SummaryConfig::from_table(table, source);
        let journal = JournalConfig::from_table(table, source);
        let turn = TurnConfig::from_table(table, source);
        let workspace = WorkspaceConfig::from_table(table, source);
        let memory = MemoryPromotionConfig::from_table(table, source);
        let hooks = HooksConfig::from_table(table, source);

        let Some(provider) = table.get("provider").and_then(toml::Value::as_table) else {
            return Self {
                version,
                proxy,
                status,
                summary,
                turn,
                journal,
                workspace,
                memory,
                hooks,
                ..Self::default()
            };
        };

        for key in provider.keys() {
            if !matches!(
                key.as_str(),
                "name"
                    | "protocol"
                    | "base_url"
                    | "api_key_env"
                    | "api_key"
                    | "auth_token_env"
                    | "model"
                    | "max_tokens"
                    | "reasoning_effort"
                    | "context_window"
                    | "temperature"
                    | "top_p"
                    | "top_k"
                    | "frequency_penalty"
                    | "presence_penalty"
                    | "seed"
            ) {
                debug!(file = %source, field = %key, "unknown config field; ignored");
            }
        }

        let protocol = string_field(provider, "protocol", source).and_then(|text| {
            let parsed = ProviderProtocol::parse(&text);
            if parsed.is_none() {
                warn!(file = %source, value = %text, "unknown provider protocol; skipped");
            }
            parsed
        });

        Self {
            name: string_field(provider, "name", source),
            protocol,
            base_url: string_field(provider, "base_url", source),
            api_key_env: string_field(provider, "api_key_env", source),
            api_key: string_field(provider, "api_key", source),
            auth_token_env: string_field(provider, "auth_token_env", source),
            model: string_field(provider, "model", source),
            max_tokens: u32_field(provider, "max_tokens", source),
            reasoning_effort: string_field(provider, "reasoning_effort", source),
            context_window: u32_field(provider, "context_window", source),
            sampling: SamplingParams {
                temperature: f32_field(provider, "temperature", source),
                top_p: f32_field(provider, "top_p", source),
                top_k: u32_field(provider, "top_k", source),
                frequency_penalty: f32_field(provider, "frequency_penalty", source),
                presence_penalty: f32_field(provider, "presence_penalty", source),
                seed: u64_field(provider, "seed", source),
                tool_choice: string_field(provider, "tool_choice", source),
                response_format: string_field(provider, "response_format", source),
            },
            version,
            proxy,
            status,
            summary,
            turn,
            journal,
            workspace,
            memory,
            hooks,
        }
    }

    /// Later layers win per field; `None` fields never erase earlier values.
    pub fn merge(&mut self, source: ProviderSettings) {
        if source.name.is_some() {
            self.name = source.name;
        }
        if source.protocol.is_some() {
            self.protocol = source.protocol;
        }
        if source.base_url.is_some() {
            self.base_url = source.base_url;
        }
        if source.api_key_env.is_some() {
            self.api_key_env = source.api_key_env;
        }
        if source.api_key.is_some() {
            self.api_key = source.api_key;
        }
        if source.auth_token_env.is_some() {
            self.auth_token_env = source.auth_token_env;
        }
        if source.model.is_some() {
            self.model = source.model;
        }
        if source.max_tokens.is_some() {
            self.max_tokens = source.max_tokens;
        }
        if source.reasoning_effort.is_some() {
            self.reasoning_effort = source.reasoning_effort;
        }
        if source.context_window.is_some() {
            self.context_window = source.context_window;
        }
        if source.sampling.temperature.is_some() {
            self.sampling.temperature = source.sampling.temperature;
        }
        if source.sampling.top_p.is_some() {
            self.sampling.top_p = source.sampling.top_p;
        }
        if source.sampling.top_k.is_some() {
            self.sampling.top_k = source.sampling.top_k;
        }
        if source.sampling.frequency_penalty.is_some() {
            self.sampling.frequency_penalty = source.sampling.frequency_penalty;
        }
        if source.sampling.presence_penalty.is_some() {
            self.sampling.presence_penalty = source.sampling.presence_penalty;
        }
        if source.sampling.seed.is_some() {
            self.sampling.seed = source.sampling.seed;
        }
        if source.version.is_some() {
            self.version = source.version;
        }
        if let Some(layer) = source.proxy {
            if let Some(existing) = self.proxy.as_mut() {
                existing.merge(layer);
            } else {
                self.proxy = Some(layer);
            }
        }
        self.status.merge(source.status);
        self.summary.merge(source.summary);
        self.turn.merge(source.turn);
        self.journal.merge(source.journal);
        self.workspace.merge(source.workspace);
        self.memory.merge(source.memory);
        self.hooks.merge(source.hooks);
    }

    /// Render as canonical config.toml text (version header plus `[provider]`).
    #[must_use]
    pub fn to_toml_string(&self) -> String {
        use std::fmt::Write as _;

        let mut out = format!("version = {}\n", self.version.unwrap_or(CONFIG_VERSION));
        out.push_str("\n[provider]\n");
        if let Some(protocol) = self.protocol {
            let _ = writeln!(out, "protocol = \"{}\"", protocol.as_str());
        }
        for (key, value) in [
            ("name", &self.name),
            ("base_url", &self.base_url),
            ("api_key_env", &self.api_key_env),
            ("auth_token_env", &self.auth_token_env),
            ("model", &self.model),
        ] {
            if let Some(text) = value {
                let _ = writeln!(out, "{key} = {}", quote_toml_string(text));
            }
        }
        if let Some(tokens) = self.max_tokens {
            let _ = writeln!(out, "max_tokens = {tokens}");
        }
        if let Some(window) = self.context_window {
            let _ = writeln!(out, "context_window = {window}");
        }
        if let Some(effort) = &self.reasoning_effort {
            let _ = writeln!(out, "reasoning_effort = {}", quote_toml_string(effort));
        }
        if let Some(temperature) = self.sampling.temperature {
            let _ = writeln!(out, "temperature = {temperature}");
        }
        if let Some(top_p) = self.sampling.top_p {
            let _ = writeln!(out, "top_p = {top_p}");
        }
        if let Some(top_k) = self.sampling.top_k {
            let _ = writeln!(out, "top_k = {top_k}");
        }
        if let Some(frequency_penalty) = self.sampling.frequency_penalty {
            let _ = writeln!(out, "frequency_penalty = {frequency_penalty}");
        }
        if let Some(presence_penalty) = self.sampling.presence_penalty {
            let _ = writeln!(out, "presence_penalty = {presence_penalty}");
        }
        if let Some(seed) = self.sampling.seed {
            let _ = writeln!(out, "seed = {seed}");
        }
        if let Some(proxy) = &self.proxy {
            out.push_str("\n[proxy]\n");
            if let Some(mode) = &proxy.mode {
                let _ = writeln!(out, "mode = {}", quote_toml_string(mode));
            }
            if let Some(address) = &proxy.address {
                let _ = writeln!(
                    out,
                    "address = {}",
                    quote_toml_string(&redact_proxy_address(address))
                );
            }
            if let Some(rules) = &proxy.rules {
                let _ = writeln!(out, "rules = [{}]", quote_toml_array(rules));
            }
            if let Some(no_proxy) = &proxy.no_proxy {
                let _ = writeln!(out, "no_proxy = [{}]", quote_toml_array(no_proxy));
            }
        }
        // Only explicitly-set keys are emitted, so the export is the inverse of
        // the loader: re-loading it reproduces this exact value.
        let status = &self.status;
        if status.context_bar.is_some()
            || status.cache_hit.is_some()
            || status.cost.is_some()
            || status.session_total.is_some()
        {
            out.push_str("\n[status]\n");
            if let Some(value) = status.context_bar {
                let _ = writeln!(out, "context_bar = {value}");
            }
            if let Some(value) = status.cache_hit {
                let _ = writeln!(out, "cache_hit = {value}");
            }
            if let Some(value) = status.cost {
                let _ = writeln!(out, "cost = {value}");
            }
            if let Some(value) = status.session_total {
                let _ = writeln!(out, "session_total = {value}");
            }
        }
        if let Some(mode) = self.summary.mode {
            out.push_str("\n[summary]\n");
            let _ = writeln!(out, "mode = {}", quote_toml_string(mode.as_str()));
        }
        if let Some(max_iterations) = self.turn.max_iterations {
            out.push_str("\n[turn]\n");
            let _ = writeln!(out, "max_iterations = {max_iterations}");
        }
        if self.journal.enabled.is_some() {
            out.push_str("\n[journal]\n");
            if let Some(enabled) = self.journal.enabled {
                let _ = writeln!(out, "enabled = {enabled}");
            }
            if let Some(dir) = &self.journal.dir {
                let _ = writeln!(out, "dir = {}", quote_toml_string(dir));
            }
            if let Some(max_bytes) = self.journal.max_bytes_per_day {
                let _ = writeln!(out, "max_bytes_per_day = {max_bytes}");
            }
            if let Some(inject) = self.journal.inject_today_head {
                let _ = writeln!(out, "inject_today_head = {inject}");
            }
        }
        if self.workspace.git_status_scope.is_some() || self.workspace.instruction_scope.is_some() {
            out.push_str(
                "
[workspace]
",
            );
            if let Some(scope) = &self.workspace.git_status_scope {
                let _ = writeln!(out, "git_status_scope = {}", quote_toml_string(scope));
            }
            if let Some(scope) = &self.workspace.instruction_scope {
                let _ = writeln!(out, "instruction_scope = {}", quote_toml_string(scope));
            }
        }
        let promotion = &self.memory;
        if promotion.enabled.is_some()
            || promotion.mode.is_some()
            || promotion.min_repeats.is_some()
            || promotion.window_turns.is_some()
            || promotion.per_turn_proposals.is_some()
        {
            out.push_str(
                "
[memory.promotion]
",
            );
            if let Some(enabled) = promotion.enabled {
                let _ = writeln!(out, "enabled = {enabled}");
            }
            if let Some(mode) = &promotion.mode {
                let _ = writeln!(out, "mode = {}", quote_toml_string(mode));
            }
            if let Some(value) = promotion.min_repeats {
                let _ = writeln!(out, "min_repeats = {value}");
            }
            if let Some(value) = promotion.window_turns {
                let _ = writeln!(out, "window_turns = {value}");
            }
            if let Some(value) = promotion.per_turn_proposals {
                let _ = writeln!(out, "per_turn_proposals = {value}");
            }
        }
        for rule in &self.hooks.rules {
            out.push_str("\n[[hooks]]\n");
            if let Some(event) = &rule.event {
                let _ = writeln!(out, "event = {}", quote_toml_string(event));
            }
            if let Some(command) = &rule.command {
                let _ = writeln!(out, "command = {}", quote_toml_string(command));
            }
            if let Some(matcher) = &rule.matcher {
                let _ = writeln!(out, "match = {}", quote_toml_string(matcher));
            }
            if let Some(timeout) = rule.timeout_ms {
                let _ = writeln!(out, "timeout_ms = {timeout}");
            }
        }
        out
    }
}

/// Proxy URLs can embed credentials (`http://user:pass@host:port`), so export
/// redacts the userinfo — the same discipline that keeps `api_key` out of the
/// rendered text. An address without a parseable scheme is redacted whole.
fn redact_proxy_address(address: &str) -> String {
    let Some((_, host)) = address.rsplit_once('@') else {
        return address.to_string();
    };
    match address.split_once("://") {
        Some((scheme, _)) => format!("{scheme}://***@{host}"),
        None => format!("***@{host}"),
    }
}

fn quote_toml_array(values: &[String]) -> String {
    values
        .iter()
        .map(|value| quote_toml_string(value))
        .collect::<Vec<_>>()
        .join(", ")
}

#[must_use]
pub fn quote_toml_string(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

pub fn string_field(table: &toml::Table, key: &str, source: &str) -> Option<String> {
    match table.get(key).map(toml::Value::as_str) {
        Some(Some(text)) => Some(text.to_string()),
        Some(None) => {
            warn!(file = %source, field = key, "config field type mismatch; skipped");
            None
        }
        None => None,
    }
}

fn u32_field(table: &toml::Table, key: &str, source: &str) -> Option<u32> {
    match table.get(key).map(toml::Value::as_integer) {
        Some(Some(value)) => u32::try_from(value).map_or_else(
            |_| {
                warn!(file = %source, field = key, value, "config field out of range; skipped");
                None
            },
            Some,
        ),
        Some(None) => {
            warn!(file = %source, field = key, "config field type mismatch; skipped");
            None
        }
        None => None,
    }
}

fn u64_field(table: &toml::Table, key: &str, source: &str) -> Option<u64> {
    match table.get(key).map(toml::Value::as_integer) {
        Some(Some(value)) => u64::try_from(value).map_or_else(
            |_| {
                warn!(file = %source, field = key, value, "config field out of range; skipped");
                None
            },
            Some,
        ),
        Some(None) => {
            warn!(file = %source, field = key, "config field type mismatch; skipped");
            None
        }
        None => None,
    }
}

fn bool_field(table: &toml::Table, key: &str, source: &str) -> Option<bool> {
    match table.get(key).map(toml::Value::as_bool) {
        Some(Some(value)) => Some(value),
        Some(None) => {
            warn!(file = %source, field = key, "config field type mismatch; skipped");
            None
        }
        None => None,
    }
}

/// Sampling floats accept a TOML float, an integer (`temperature = 1`, which
/// the export path can also re-emit), or a string (`"0.7"`). Non-finite values
/// are dropped so they can never poison the request JSON.
fn f32_field(table: &toml::Table, key: &str, source: &str) -> Option<f32> {
    let value = table.get(key)?;
    if let Some(number) = value.as_float() {
        return finite_f32(number as f32, key, source);
    }
    if let Some(number) = value.as_integer() {
        return finite_f32(number as f32, key, source);
    }
    if let Some(text) = value.as_str() {
        return text
            .trim()
            .parse::<f32>()
            .ok()
            .and_then(|number| finite_f32(number, key, source));
    }
    warn!(file = %source, field = key, "config field type mismatch; skipped");
    None
}

fn finite_f32(number: f32, key: &str, source: &str) -> Option<f32> {
    if number.is_finite() {
        Some(number)
    } else {
        warn!(file = %source, field = key, "config field must be finite; skipped");
        None
    }
}

/// Pre-env resolution result: either env mode or a profile awaiting its key.
#[derive(Debug, Clone, PartialEq)]
#[allow(clippy::large_enum_variant)]
pub enum ProviderSpec {
    Env {
        model: String,
    },
    Resolved {
        protocol: ProviderProtocol,
        base_url: String,
        api_key_env: String,
        api_key: Option<String>,
        auth_token_env: Option<String>,
        model: String,
        max_tokens: u32,
        reasoning_effort: Option<String>,
        context_window: Option<u32>,
        sampling: SamplingParams,
    },
}

/// Per-builtin base-url env override (`ZHIPU_BASE_URL`, `DEEPSEEK_BASE_URL`,
/// `ZAI_BASE_URL`, ...): lets a mirror or self-hosted endpoint be redirected
/// without editing config.toml. Gated to builtin names so a custom provider
/// never picks up a stray variable, and an empty value falls through to the
/// builtin default instead of shipping a blank base_url. Precedence: an
/// explicit config `base_url` wins, this layer wins over the builtin default.
/// Public so `/provider` can distinguish a legitimate env override from
/// project-layer residue when surfacing endpoint mismatches.
#[must_use]
pub fn env_base_url_override(name: Option<&str>) -> Option<String> {
    let name = name?;
    builtin_provider(name)?;
    let value = env::var(format!("{name}_BASE_URL")).ok()?;
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_string())
}

/// Normalize a user-supplied base_url into what the transport actually expects:
/// the API root, without the resource path. The OpenAI dialect appends
/// `/chat/completions` itself (openai.rs), so a pasted full endpoint like
/// `https://api.deepseek.com/chat/completions` would otherwise request the
/// doubled path and 404 with no visible cause (observed in the wild via
/// `DEEPSEEK_BASE_URL`). Stripping the suffix is safe: no real API root ends
/// with it. Trailing slashes are trimmed the same way the client does.
#[must_use]
pub fn normalize_base_url(url: String) -> String {
    let trimmed = url.trim_end_matches('/').to_string();
    match trimmed.strip_suffix("/chat/completions") {
        Some(root) => root.trim_end_matches('/').to_string(),
        None => trimmed,
    }
}

/// Pure precedence resolution: CLI flags beat the merged config files, which
/// beat built-in provider defaults. Env mode survives only when nothing
/// configures an explicit transport.
///
/// # Errors
/// Returns the diagnostic text when a named provider is neither builtin nor
/// backed by any `[provider]` transport field, or when a resolved transport
/// would lack `base_url`, a credential source (`api_key_env` or inline
/// `api_key`), or a model; each message names the config key (or `--model`)
/// that would fix it.
pub fn resolve_spec(
    provider_flag: Option<&str>,
    model_flag: Option<&str>,
    settings: &ProviderSettings,
) -> Result<ProviderSpec, String> {
    let name = provider_flag.or(settings.name.as_deref());
    let builtin = name.and_then(builtin_provider);

    if let Some(name) = name {
        if builtin.is_none()
            && settings.base_url.is_none()
            && settings.api_key_env.is_none()
            && settings.api_key.is_none()
        {
            return Err(format!(
                "unknown provider: {name} (available: {}, or set [provider] base_url in config.toml)",
                builtin_provider_names().join(", ")
            ));
        }
    }

    if name.is_none()
        && settings.base_url.is_none()
        && settings.api_key_env.is_none()
        && settings.api_key.is_none()
    {
        let model = model_flag
            .map(str::to_string)
            .or(settings.model.clone())
            .unwrap_or_else(|| DEFAULT_MODEL.to_string());
        return Ok(ProviderSpec::Env { model });
    }

    // Config layers beat built-in defaults per field so a proxy base_url or a
    // renamed key env can override a builtin provider without losing the rest.
    // A builtin-name `{NAME}_BASE_URL` env var sits between them — above the
    // compiled-in default but below an explicit config `base_url` — mirroring
    // the documented precedence chain (config > env > builtin) and keeping a
    // stale ambient var from silently hijacking an explicitly configured
    // endpoint.
    let base_url = settings
        .base_url
        .clone()
        .or_else(|| env_base_url_override(name))
        .or_else(|| builtin.map(|provider| provider.base_url.to_string()))
        .map(normalize_base_url)
        .ok_or("provider base_url missing: set [provider] base_url in config.toml")?;
    let inline_key = settings
        .api_key
        .clone()
        .filter(|key| !key.trim().is_empty());
    let api_key_env = settings
        .api_key_env
        .clone()
        .or_else(|| builtin.map(|provider| provider.api_key_env.to_string()))
        // An inline key alone can reach a custom endpoint, so fall back to an
        // empty env-var name (materialize then uses the inline value).
        .or_else(|| inline_key.as_ref().map(|_| String::new()))
        .ok_or("provider api_key_env missing: set [provider] api_key_env or [provider] api_key in config.toml")?;
    let model = model_flag
        .map(str::to_string)
        .or_else(|| {
            // A persisted model belongs to the provider it was switched on: a
            // cross-provider switch without an explicit model must fall back
            // to the new provider's default instead of carrying the old model
            // id to the new endpoint (observed: deepseek-flash resolved
            // against bigmodel.cn → 404 model-not-found). At startup there is
            // no incoming name flag and the name/model pair was persisted
            // together, so the carried model stands; a same-provider re-switch
            // keeps it too.
            let carried = settings.model.clone()?;
            let same_provider = match name {
                Some(incoming) => settings.name.as_deref().is_none_or(|old| old == incoming),
                None => true,
            };
            same_provider.then_some(carried)
        })
        .or_else(|| builtin.and_then(|provider| provider.model.map(str::to_string)))
        .ok_or("model required: pass --model or set [provider] model in config.toml")?;
    // Custom providers default to the Anthropic dialect so legacy config
    // files keep their original meaning; builtins carry their own protocol.
    let protocol = builtin.map_or_else(
        || settings.protocol.unwrap_or(ProviderProtocol::Anthropic),
        |provider| provider.protocol,
    );

    Ok(ProviderSpec::Resolved {
        protocol,
        base_url,
        api_key_env,
        api_key: inline_key,
        auth_token_env: settings.auth_token_env.clone(),
        model,
        max_tokens: settings.max_tokens.unwrap_or(DEFAULT_MAX_TOKENS),
        reasoning_effort: settings.reasoning_effort.clone(),
        context_window: settings.context_window,
        sampling: settings.sampling.clone(),
    })
}

/// The output ceiling requests carry under this merged configuration (§24 P2
/// usage display): `[provider] max_tokens`, else [`DEFAULT_MAX_TOKENS`].
/// `None` in env mode and for an unresolvable transport, where no honest
/// number exists. Provider/model flags are not an input on purpose: they never
/// select `max_tokens`, so a flags-less resolve returns the same ceiling the
/// live transport sends.
#[must_use]
pub fn configured_output_ceiling(settings: &ProviderSettings) -> Option<u32> {
    match resolve_spec(None, None, settings) {
        Ok(ProviderSpec::Resolved { max_tokens, .. }) => Some(max_tokens),
        Ok(ProviderSpec::Env { .. }) | Err(_) => None,
    }
}

/// Source the credential (env var named by `api_key_env` wins over the inline
/// config key) and turn a resolved spec into an active selection.
///
/// # Errors
/// Fails for a `Resolved` spec whose credential ends up empty: the env var
/// named by `api_key_env` is unset (or empty) and no inline `[provider]
/// api_key` is configured. The message distinguishes a missing env name from
/// an unset env var. `Env` specs never fail.
pub fn materialize(spec: ProviderSpec) -> Result<ProviderSelection, String> {
    // Credential-sourcing policy (guardrail): a key may originate from exactly
    // two places and nowhere else -- (1) the environment variable *named* by
    // `api_key_env` (the name, never the value, is what config files store and
    // export), or (2) an inline `[provider] api_key` in a local config file.
    // hf never scans keychains, browser stores, other tools' dotfiles, or shell
    // history, and `to_toml_string` emits neither source's value. Env wins when
    // it holds a non-empty value; the inline key is only the on-disk fallback.
    match spec {
        ProviderSpec::Env { model } => Ok(ProviderSelection::Env { model }),
        ProviderSpec::Resolved {
            protocol,
            base_url,
            api_key_env,
            api_key,
            auth_token_env,
            model,
            max_tokens,
            reasoning_effort,
            context_window,
            sampling,
        } => {
            // Industry-standard split: `api_key_env` (indirect, secret stays out
            // of the file) takes precedence over inline `[provider] api_key`,
            // which is only the on-disk fallback. A blank env value counts as
            // unset: `DEEPSEEK_API_KEY=` with no value must fall through to the
            // inline key rather than ship whitespace as the credential — the
            // same blank-is-unset rule `env_base_url_override` applies.
            let from_env = env::var(&api_key_env).unwrap_or_default();
            let from_env = from_env.trim().to_string();
            let env_supplied = !from_env.is_empty();
            let api_key = if env_supplied {
                from_env
            } else {
                api_key.unwrap_or_default()
            };
            if api_key.is_empty() {
                let env_state = if env::var(&api_key_env).is_ok() {
                    " is set but blank"
                } else {
                    " is not set"
                };
                return Err(if api_key_env.is_empty() {
                    "api key missing: set [provider] api_key in config.toml or export an api-key env var"
                        .to_string()
                } else {
                    format!(
                        "environment variable {api_key_env}{env_state} and no [provider] api_key is configured"
                    )
                });
            }
            let auth_token = auth_token_env
                .and_then(|name| env::var(name).ok())
                .filter(|token| !token.is_empty());
            let credential_source = if env_supplied {
                CredentialSource::Env {
                    var: api_key_env.clone(),
                }
            } else {
                CredentialSource::Inline
            };
            Ok(ProviderSelection::Profile(ProviderProfile {
                protocol,
                base_url,
                api_key,
                auth_token,
                model,
                max_tokens,
                reasoning_effort,
                context_window,
                sampling,
                credential_source,
            }))
        }
    }
}

/// Load one config file with full fault isolation: missing files yield an
/// empty layer; unreadable or unparseable files are skipped with a warning.
fn read_provider_file(path: &Path) -> ProviderSettings {
    let empty = ProviderSettings::default();
    let contents = match fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return empty,
        Err(error) => {
            warn!(file = %path.display(), error = %error, "config file unreadable; skipped");
            return empty;
        }
    };
    // `.json` configs are parsed as JSON then transcoded into the same table
    // shape; everything else is TOML. Both feed `from_table` identically, and a
    // bad file of either format is skipped with a warning rather than aborting.
    let is_json = path
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("json"));
    let parsed: Result<toml::Table, String> = if is_json {
        serde_json::from_str::<toml::Table>(&contents).map_err(|error| error.to_string())
    } else {
        toml::from_str::<toml::Table>(&contents).map_err(|error| error.to_string())
    };
    match parsed {
        Ok(table) => ProviderSettings::from_table(&table, &path.display().to_string()),
        Err(error) => {
            warn!(file = %path.display(), error = %error, "config file unparseable; skipped");
            empty
        }
    }
}

/// Process-wide explicit config file (`-c/--config`), set once at startup. When
/// present it merges as the highest-precedence file layer, above the project and
/// user `config.toml`. A `OnceLock` keeps the many `resolve_selection` call sites
/// signature-free; CLI `--provider`/`--model` still override it downstream.
static CONFIG_OVERRIDE: OnceLock<Option<PathBuf>> = OnceLock::new();

/// Record the explicit `-c/--config` path (absolute) for this process. First
/// writer wins; later calls are ignored (the CLI sets it once before dispatch).
pub fn set_config_override(path: Option<PathBuf>) {
    let _ = CONFIG_OVERRIDE.set(path);
}

/// The explicit override path, if one was set.
fn config_override() -> Option<&'static PathBuf> {
    CONFIG_OVERRIDE.get()?.as_ref()
}

/// Layered config paths in merge order: user, project, then the explicit
/// `-c/--config` override (last wins). Split from [`config_file_paths`] so tests
/// drive the override directly without touching the process-global `OnceLock`.
fn config_layers(cwd: &Path, home: &Path, extra: Option<&Path>) -> Vec<PathBuf> {
    let mut paths = vec![
        home.join(".heartflow").join("config.toml"),
        cwd.join(".heartflow").join("config.toml"),
    ];
    if let Some(path) = extra {
        paths.push(path.to_path_buf());
    }
    paths
}

/// Layered config file paths in merge order: user then project (project wins),
/// then the explicit `-c/--config` override when set (it wins over both).
#[must_use]
pub fn config_file_paths(cwd: &Path, home: &Path) -> Vec<PathBuf> {
    config_layers(cwd, home, config_override().map(PathBuf::as_path))
}

/// Merge user `~/.heartflow/config.toml` then project `.heartflow/config.toml`
/// (project wins per field).
#[must_use]
pub fn load_merged_settings(cwd: &Path, home: &Path) -> ProviderSettings {
    let mut settings = ProviderSettings::default();
    for path in config_file_paths(cwd, home) {
        settings.merge(read_provider_file(&path));
    }
    settings
}

#[cfg(test)]
mod tests {
    use super::{
        configured_output_ceiling, materialize, resolve_spec, CredentialSource, ProviderProfile,
        ProviderProtocol, ProviderSelection, ProviderSettings, ProviderSpec, CONFIG_VERSION,
        DEFAULT_MAX_TOKENS, DEFAULT_MODEL,
    };
    use api::SamplingParams;
    use std::fs;
    use std::path::{Path, PathBuf};

    fn settings(text: &str) -> ProviderSettings {
        let table: toml::Table = toml::from_str(text).expect("toml should parse");
        ProviderSettings::from_table(&table, "test.toml")
    }

    #[test]
    fn defaults_to_env_mode_with_default_model() {
        let spec = resolve_spec(None, None, &ProviderSettings::default()).expect("resolve");
        assert_eq!(
            spec,
            ProviderSpec::Env {
                model: DEFAULT_MODEL.to_string()
            }
        );
    }

    /// §24 P2: the ceiling helper reads the merged `[provider]` table (default
    /// applied when the key is absent) and stays `None` in env mode, where no
    /// configured ceiling exists.
    #[test]
    fn configured_ceiling_reads_the_provider_table_or_defaults() {
        assert_eq!(
            configured_output_ceiling(&ProviderSettings::default()),
            None,
            "env mode has no ceiling"
        );
        assert_eq!(
            configured_output_ceiling(&settings(
                "[provider]\nname = \"deepseek\"\napi_key_env = \"DEEPSEEK_API_KEY\"\n"
            )),
            Some(DEFAULT_MAX_TOKENS)
        );
        assert_eq!(
            configured_output_ceiling(&settings(
                "[provider]\nname = \"deepseek\"\napi_key_env = \"DEEPSEEK_API_KEY\"\nmax_tokens = 8192\n"
            )),
            Some(8192)
        );
    }

    #[test]
    fn env_mode_accepts_model_override() {
        let spec = resolve_spec(None, Some("m2"), &ProviderSettings::default()).expect("resolve");
        assert_eq!(
            spec,
            ProviderSpec::Env {
                model: "m2".to_string()
            }
        );
    }

    #[test]
    fn cross_provider_switch_does_not_carry_the_old_model() {
        // The persisted model belongs to the provider it was switched on: a
        // `/provider NAME` without a model must resolve NAME's default, not
        // ship the old model id to the new endpoint (observed 404). A
        // same-provider re-switch keeps the persisted model.
        let persisted = settings("[provider]\nname = \"zhipu\"\nmodel = \"glm-4.7\"\n");
        let spec = resolve_spec(Some("deepseek"), None, &persisted).expect("resolve");
        match spec {
            ProviderSpec::Resolved { model, .. } => {
                assert_eq!(
                    model, "deepseek-flash",
                    "cross-provider switch must adopt the new default"
                );
            }
            other => panic!("expected resolved profile, got {other:?}"),
        }
        let spec = resolve_spec(Some("zhipu"), None, &persisted).expect("resolve");
        match spec {
            ProviderSpec::Resolved { model, .. } => {
                assert_eq!(model, "glm-4.7", "same-provider re-switch keeps the model");
            }
            other => panic!("expected resolved profile, got {other:?}"),
        }
    }

    #[test]
    fn deepseek_builtin_sets_native_endpoint_and_model() {
        // Ambient-var aware (see env_var_wins_over_inline_key): a sandbox
        // carrying DEEPSEEK_BASE_URL proves the env layer outranking the
        // builtin default; otherwise the compiled-in endpoint stands. The
        // expected value goes through the same normalization as resolution:
        // a pasted full endpoint reduces to the API root either way.
        let expected_base_url = super::normalize_base_url(
            std::env::var("DEEPSEEK_BASE_URL")
                .ok()
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| "https://api.deepseek.com/v1".to_string()),
        );
        let spec =
            resolve_spec(Some("deepseek"), None, &ProviderSettings::default()).expect("resolve");
        match spec {
            ProviderSpec::Resolved {
                protocol,
                base_url,
                api_key_env,
                model,
                max_tokens,
                ..
            } => {
                assert_eq!(protocol, ProviderProtocol::OpenAi);
                assert_eq!(base_url, expected_base_url);
                assert_eq!(api_key_env, "DEEPSEEK_API_KEY");
                // 2026-11 refresh: the official current id is deepseek-flash
                // (V4.1-Flash); deepseek-v4-flash is retired-but-served.
                assert_eq!(model, "deepseek-flash");
                assert_eq!(max_tokens, DEFAULT_MAX_TOKENS);
            }
            other @ ProviderSpec::Env { .. } => panic!("expected resolved profile, got {other:?}"),
        }
    }

    #[test]
    fn zai_builtin_resolves_international_endpoint() {
        let spec = resolve_spec(Some("zai"), None, &ProviderSettings::default()).expect("resolve");
        match spec {
            ProviderSpec::Resolved {
                protocol,
                base_url,
                api_key_env,
                model,
                ..
            } => {
                assert_eq!(protocol, ProviderProtocol::OpenAi);
                assert_eq!(base_url, "https://api.z.ai/api/paas/v4");
                assert_eq!(api_key_env, "ZAI_API_KEY");
                assert_eq!(model, "glm-5.3");
            }
            other @ ProviderSpec::Env { .. } => panic!("expected resolved profile, got {other:?}"),
        }
    }

    #[test]
    fn env_base_url_override_sits_between_config_and_builtin() {
        // Ambient-var pattern (see env_var_wins_over_inline_key): prove the
        // `{NAME}_BASE_URL` layer only when the sandbox carries one, rather
        // than mutating process env (unsafe in edition 2024, racy).
        let Ok(override_url) = std::env::var("ZHIPU_BASE_URL") else {
            return;
        };
        let override_url = override_url.trim();
        if override_url.is_empty() {
            return;
        }
        // Without a config base_url the env layer outranks the builtin default.
        let spec =
            resolve_spec(Some("zhipu"), None, &ProviderSettings::default()).expect("resolve");
        match &spec {
            ProviderSpec::Resolved { base_url, .. } => assert_eq!(base_url, override_url),
            other @ ProviderSpec::Env { .. } => panic!("unexpected {other:?}"),
        }
        // An explicit config base_url outranks the env layer in turn.
        let spec = resolve_spec(
            Some("zhipu"),
            None,
            &settings("[provider]\nbase_url = \"https://config.local/v1\"\n"),
        )
        .expect("resolve");
        match spec {
            ProviderSpec::Resolved { base_url, .. } => {
                assert_eq!(base_url, "https://config.local/v1")
            }
            other @ ProviderSpec::Env { .. } => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn env_base_url_override_ignores_custom_providers() {
        // The override is builtin-gated: a custom provider named "proxy" must
        // not inherit a stray PROXY_BASE_URL, and an explicit config base_url
        // stands even if an ambient variable exists.
        let spec = resolve_spec(
            Some("custom"),
            Some("m"),
            &settings("[provider]\nbase_url = \"http://localhost:8000\"\napi_key = \"sk-abc\"\n"),
        )
        .expect("resolve");
        match spec {
            ProviderSpec::Resolved { base_url, .. } => {
                assert_eq!(base_url, "http://localhost:8000");
            }
            other @ ProviderSpec::Env { .. } => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn config_layers_override_builtin_base_url_and_key_env() {
        // A pasted full endpoint (the observed `DEEPSEEK_BASE_URL` mistake) is
        // normalized down to the API root at resolution, on every layer.
        assert_eq!(
            super::normalize_base_url("https://api.deepseek.com/chat/completions".to_string()),
            "https://api.deepseek.com"
        );
        assert_eq!(
            super::normalize_base_url("https://api.deepseek.com/v1/".to_string()),
            "https://api.deepseek.com/v1"
        );
        assert_eq!(
            super::normalize_base_url("https://api.deepseek.com".to_string()),
            "https://api.deepseek.com"
        );
        let spec = resolve_spec(
            Some("deepseek"),
            None,
            &settings(concat!(
                "[provider]\n",
                "base_url = \"https://proxy.local/v1/chat/completions\"\n",
                "api_key_env = \"PROXY_KEY\"\n"
            )),
        )
        .expect("proxy override should resolve");
        match spec {
            ProviderSpec::Resolved {
                base_url,
                api_key_env,
                ..
            } => {
                assert_eq!(base_url, "https://proxy.local/v1");
                assert_eq!(api_key_env, "PROXY_KEY");
            }
            other @ ProviderSpec::Env { .. } => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn protocol_field_overrides_custom_provider_dialect() {
        let parsed = settings(concat!(
            "[provider]\n",
            "name = \"deepseek\"\n",
            "protocol = \"anthropic\"\n",
            "base_url = \"https://api.deepseek.com/anthropic\"\n",
            "api_key_env = \"DEEPSEEK_API_KEY\"\n",
            "model = \"deepseek-v4-flash\"\n"
        ));
        assert_eq!(parsed.protocol, Some(ProviderProtocol::Anthropic));

        let broken = settings("[provider]\nprotocol = \"grpc\"\n");
        assert_eq!(broken.protocol, None);
    }

    #[test]
    fn context_window_round_trips_through_parse_and_export() {
        let parsed = settings("[provider]\ncontext_window = 65536\n");
        assert_eq!(parsed.context_window, Some(65536));
        let exported = parsed.to_toml_string();
        assert!(
            exported.contains("context_window = 65536"),
            "export must carry context_window: {exported}"
        );
        // Merge keeps an existing window unless a later layer sets one.
        let mut merged = parsed.clone();
        merged.merge(settings("[provider]\nmodel = \"m\"\n"));
        assert_eq!(merged.context_window, Some(65536));
        merged.merge(settings("[provider]\ncontext_window = 131072\n"));
        assert_eq!(merged.context_window, Some(131_072));
    }

    #[test]
    fn sampling_keys_parse_merge_export_and_reach_the_profile() {
        // Float, quoted string, integer, and seed all land in the settings.
        let parsed = settings(concat!(
            "[provider]\n",
            "temperature = 0.7\n",
            "top_p = \"0.9\"\n",
            "top_k = 40\n",
            "seed = 42\n"
        ));
        assert_eq!(parsed.sampling.temperature, Some(0.7));
        assert_eq!(parsed.sampling.top_p, Some(0.9));
        assert_eq!(parsed.sampling.top_k, Some(40));
        assert_eq!(parsed.sampling.seed, Some(42));
        assert_eq!(parsed.sampling.frequency_penalty, None);
        assert_eq!(parsed.sampling.presence_penalty, None);
        // A broken value degrades to None without poisoning the rest.
        assert_eq!(
            settings("[provider]\ntemperature = \"oops\"\n")
                .sampling
                .temperature,
            None
        );

        // Later layers override per field; unset fields never erase earlier ones.
        let mut merged = parsed;
        merged.merge(settings("[provider]\ntemperature = 0.2\n"));
        assert_eq!(merged.sampling.temperature, Some(0.2));
        assert_eq!(merged.sampling.seed, Some(42));

        // Export carries only the set fields so the round-trip is lossless.
        let exported = merged.to_toml_string();
        assert!(exported.contains("temperature = 0.2"), "export: {exported}");
        assert!(exported.contains("seed = 42"), "export: {exported}");
        assert!(
            !exported.contains("frequency_penalty"),
            "unset sampling must not be exported: {exported}"
        );

        // The resolved spec and the materialized profile carry sampling through.
        let spec = resolve_spec(
            Some("custom"),
            Some("m"),
            &settings(concat!(
                "[provider]\n",
                "base_url = \"http://localhost:8000\"\n",
                "api_key = \"sk-abc\"\n",
                "temperature = 0.7\n",
                "seed = 42\n"
            )),
        )
        .expect("custom provider should resolve");
        match spec {
            ProviderSpec::Resolved { sampling, .. } => {
                assert_eq!(sampling.temperature, Some(0.7));
                assert_eq!(sampling.seed, Some(42));
            }
            other @ ProviderSpec::Env { .. } => panic!("unexpected {other:?}"),
        }
        let materialized = materialize(ProviderSpec::Resolved {
            protocol: ProviderProtocol::OpenAi,
            base_url: "https://example.invalid".to_string(),
            api_key_env: "HEARTFLOW_TEST_UNSET_SAMPLING".to_string(),
            api_key: Some("sk-fallback".to_string()),
            auth_token_env: None,
            model: "m".to_string(),
            max_tokens: DEFAULT_MAX_TOKENS,
            reasoning_effort: None,
            context_window: None,
            sampling: SamplingParams {
                temperature: Some(0.7),
                seed: Some(42),
                ..SamplingParams::default()
            },
        })
        .expect("inline fallback should materialize");
        match materialized {
            ProviderSelection::Profile(profile) => {
                assert_eq!(profile.sampling.temperature, Some(0.7));
                assert_eq!(profile.sampling.seed, Some(42));
            }
            other @ ProviderSelection::Env { .. } => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn proxy_table_parses_and_exports_with_redaction() {
        let parsed = settings(concat!(
            "[proxy]\n",
            "mode = \"auto\"\n",
            "address = \"http://user:pass@127.0.0.1:7890\"\n",
            "rules = [\"DOMAIN-SUFFIX,google.com,PROXY\", \"MATCH,DIRECT\"]\n",
            "no_proxy = [\"localhost\", \"10.0.0.0/8\"]\n"
        ));
        let proxy = parsed.proxy.as_ref().expect("proxy should parse");
        assert_eq!(proxy.mode.as_deref(), Some("auto"));
        assert_eq!(
            proxy.address.as_deref(),
            Some("http://user:pass@127.0.0.1:7890")
        );
        assert_eq!(proxy.rules.as_ref().map(Vec::len), Some(2));
        assert_eq!(proxy.no_proxy.as_ref().map(Vec::len), Some(2));

        let exported = parsed.to_toml_string();
        assert!(
            exported.contains("address = \"http://***@127.0.0.1:7890\""),
            "export must redact credentials: {exported}"
        );
        assert!(
            !exported.contains("user:pass"),
            "export must never leak credentials: {exported}"
        );
        assert!(
            exported.contains("rules = ["),
            "export must carry rules: {exported}"
        );
    }

    #[test]
    fn empty_proxy_table_is_absent_not_an_override() {
        assert_eq!(settings("[proxy]\n").proxy, None);
        assert_eq!(
            settings("[proxy]\nmode = \"direct\"\n")
                .proxy
                .as_ref()
                .map(|p| p.mode.clone()),
            Some(Some("direct".to_string()))
        );
    }

    #[test]
    fn proxy_merges_field_by_field() {
        let mut merged = settings(concat!(
            "[proxy]\n",
            "address = \"http://127.0.0.1:7890\"\n",
            "rules = [\"DOMAIN-SUFFIX,google.com,PROXY\"]\n"
        ));
        // A later layer that only names the mode keeps the earlier address/rules.
        merged.merge(settings("[proxy]\nmode = \"auto\"\n"));
        let proxy = merged.proxy.as_ref().expect("proxy should survive");
        assert_eq!(proxy.mode.as_deref(), Some("auto"));
        assert_eq!(proxy.address.as_deref(), Some("http://127.0.0.1:7890"));
        assert_eq!(proxy.rules.as_ref().map(Vec::len), Some(1));
        // And a later address still wins.
        merged.merge(settings("[proxy]\naddress = \"socks5://127.0.0.1:1080\"\n"));
        assert_eq!(
            merged.proxy.as_ref().and_then(|p| p.address.clone()),
            Some("socks5://127.0.0.1:1080".to_string())
        );
    }

    #[test]
    fn project_file_overrides_user_file_and_flags_win_over_both() {
        let mut merged = settings(
            "[provider]\nname = \"deepseek\"\nmodel = \"deepseek-v4-pro\"\nmax_tokens = 16384\n",
        );
        merged.merge(settings("[provider]\nmodel = \"deepseek-v4-flash\"\n"));
        let spec = resolve_spec(None, Some("deepseek-v4-pro"), &merged).expect("resolve");
        match spec {
            ProviderSpec::Resolved {
                model, max_tokens, ..
            } => {
                assert_eq!(model, "deepseek-v4-pro");
                assert_eq!(max_tokens, 16384);
            }
            other @ ProviderSpec::Env { .. } => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn custom_provider_without_builtin_requires_full_config() {
        let error = resolve_spec(Some("mimo"), None, &ProviderSettings::default())
            .expect_err("unknown provider should error");
        assert!(error.contains("unknown provider"));

        let spec = resolve_spec(
            Some("mimo"),
            None,
            &settings(concat!(
                "[provider]\n",
                "base_url = \"http://localhost:8000\"\n",
                "api_key_env = \"MIMO_KEY\"\n",
                "model = \"mimo-v2.5-pro\"\n"
            )),
        )
        .expect("full config should resolve");
        match spec {
            ProviderSpec::Resolved { base_url, .. } => {
                assert_eq!(base_url, "http://localhost:8000");
            }
            other @ ProviderSpec::Env { .. } => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn anthropic_builtin_requires_explicit_model() {
        let error = resolve_spec(Some("anthropic"), None, &ProviderSettings::default())
            .expect_err("anthropic needs a model");
        assert!(error.contains("model required"));
    }

    #[test]
    fn materialize_reports_missing_key_env() {
        let spec = ProviderSpec::Resolved {
            protocol: ProviderProtocol::Anthropic,
            base_url: "https://example.invalid".to_string(),
            api_key_env: "HEARTFLOW_TEST_UNSET_KEY".to_string(),
            api_key: None,
            auth_token_env: None,
            model: "m".to_string(),
            max_tokens: DEFAULT_MAX_TOKENS,
            reasoning_effort: None,
            context_window: None,
            sampling: SamplingParams::default(),
        };
        let error = materialize(spec).expect_err("missing key should error");
        assert!(error.contains("HEARTFLOW_TEST_UNSET_KEY"));
    }

    #[test]
    fn inline_api_key_is_parsed_but_not_exported() {
        let parsed = settings("[provider]\napi_key = \"sk-inline-secret\"\n");
        assert_eq!(parsed.api_key.as_deref(), Some("sk-inline-secret"));
        let exported = parsed.to_toml_string();
        assert!(
            !exported.contains("sk-inline-secret"),
            "export must redact inline keys"
        );
        assert!(
            !exported.contains("api_key ="),
            "export must omit the inline key field"
        );
    }

    #[test]
    fn inline_key_falls_back_when_env_unset() {
        let spec = ProviderSpec::Resolved {
            protocol: ProviderProtocol::OpenAi,
            base_url: "https://example.invalid".to_string(),
            api_key_env: "HEARTFLOW_TEST_UNSET_INLINE".to_string(),
            api_key: Some("sk-fallback".to_string()),
            auth_token_env: None,
            model: "m".to_string(),
            max_tokens: DEFAULT_MAX_TOKENS,
            reasoning_effort: None,
            context_window: None,
            sampling: SamplingParams::default(),
        };
        match materialize(spec).expect("inline fallback should materialize") {
            ProviderSelection::Profile(profile) => {
                assert_eq!(profile.api_key, "sk-fallback");
                // §12 P-A: the env var named by api_key_env was unset, so the
                // inline config key is the recorded source.
                assert_eq!(
                    profile.credential_source,
                    CredentialSource::Inline,
                    "source follows the value that actually won"
                );
                assert_eq!(
                    profile.credential_source.describe(),
                    "inline [provider] api_key"
                );
            }
            other @ ProviderSelection::Env { .. } => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn custom_endpoint_reachable_with_only_inline_key() {
        let resolved = resolve_spec(
            Some("custom"),
            Some("m"),
            &settings("[provider]\nbase_url = \"http://localhost:8000\"\napi_key = \"sk-abc\"\n"),
        )
        .expect("inline-only custom should resolve");
        match materialize(resolved).expect("materialize inline-only custom") {
            ProviderSelection::Profile(profile) => {
                assert_eq!(profile.api_key, "sk-abc");
                // An inline-only custom endpoint resolves to an empty env
                // name; the source must still read Inline, not leak the
                // empty-name placeholder into an Env variant.
                assert_eq!(profile.credential_source, CredentialSource::Inline);
            }
            other @ ProviderSelection::Env { .. } => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn env_var_wins_over_inline_key() {
        // Prove precedence against an always-set ambient var rather than
        // mutating process env (which is unsafe in edition 2024 and racy).
        let ambient = "PATH";
        let Ok(value) = std::env::var(ambient) else {
            return; // no ambient env to prove precedence in this sandbox
        };
        if value.is_empty() {
            return;
        }
        let spec = ProviderSpec::Resolved {
            protocol: ProviderProtocol::OpenAi,
            base_url: "https://example.invalid".to_string(),
            api_key_env: ambient.to_string(),
            api_key: Some("sk-should-lose".to_string()),
            auth_token_env: None,
            model: "m".to_string(),
            max_tokens: DEFAULT_MAX_TOKENS,
            reasoning_effort: None,
            context_window: None,
            sampling: SamplingParams::default(),
        };
        match materialize(spec).expect("env key should win") {
            ProviderSelection::Profile(profile) => {
                assert_ne!(profile.api_key, "sk-should-lose");
                assert_eq!(profile.api_key, value);
                // §12 P-A: the winning env var is the recorded source.
                assert_eq!(
                    profile.credential_source,
                    CredentialSource::Env {
                        var: ambient.to_string()
                    }
                );
                assert_eq!(
                    profile.credential_source.describe(),
                    format!("env var {ambient}")
                );
            }
            other @ ProviderSelection::Env { .. } => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn blank_inline_key_is_never_treated_as_a_credential() {
        // A whitespace-only inline key must not masquerade as a source: it is
        // filtered out, leaving no env name and no value, so resolution fails
        // rather than silently shipping an empty credential to the provider.
        let error = resolve_spec(
            Some("custom"),
            Some("m"),
            &settings("[provider]\nbase_url = \"http://localhost:8000\"\napi_key = \"   \"\n"),
        )
        .expect_err("blank inline key is not a usable credential source");
        assert!(
            error.contains("api_key_env missing"),
            "expected the missing-key guard to fire: {error}"
        );
    }

    #[test]
    fn selection_reports_and_updates_model() {
        let mut selection = ProviderSelection::Env {
            model: "a".to_string(),
        };
        assert_eq!(selection.model(), "a");
        selection.set_model("b");
        assert_eq!(selection.model(), "b");

        let mut selection = ProviderSelection::Profile(ProviderProfile {
            protocol: ProviderProtocol::OpenAi,
            base_url: "https://x".to_string(),
            api_key: "k".to_string(),
            auth_token: None,
            model: "old".to_string(),
            max_tokens: 4096,
            reasoning_effort: None,
            context_window: None,
            sampling: SamplingParams::default(),
            credential_source: CredentialSource::Inline,
        });
        selection.set_model("new");
        assert_eq!(selection.model(), "new");
    }

    #[test]
    fn broken_fields_are_skipped_while_valid_fields_survive() {
        let parsed = settings(concat!(
            "[provider]\n",
            "name = \"deepseek\"\n",
            "base_url = 42\n",
            "max_tokens = \"oops\"\n",
            "model = \"deepseek-v4-flash\"\n"
        ));
        assert_eq!(parsed.name.as_deref(), Some("deepseek"));
        assert_eq!(parsed.model.as_deref(), Some("deepseek-v4-flash"));
        assert_eq!(parsed.base_url, None);
        assert_eq!(parsed.max_tokens, None);
    }

    #[test]
    fn many_simultaneously_broken_fields_still_isolate() {
        // Corrupt every field type at once except name/model: each bad field
        // independently degrades to None while the good subset survives, so one
        // poisoned line never takes down the whole provider block.
        let parsed = settings(concat!(
            "[provider]\n",
            "name = \"deepseek\"\n",
            "protocol = \"grpc\"\n",
            "base_url = 42\n",
            "api_key = true\n",
            "model = \"deepseek-v4-flash\"\n",
            "max_tokens = \"oops\"\n",
            "reasoning_effort = 7\n",
            "context_window = -5\n",
        ));
        assert_eq!(parsed.name.as_deref(), Some("deepseek"));
        assert_eq!(parsed.model.as_deref(), Some("deepseek-v4-flash"));
        assert_eq!(parsed.protocol, None);
        assert_eq!(parsed.base_url, None);
        assert_eq!(parsed.api_key, None);
        assert_eq!(parsed.max_tokens, None);
        assert_eq!(parsed.reasoning_effort, None);
        assert_eq!(parsed.context_window, None);
    }

    #[test]
    fn unparseable_file_yields_empty_layer() {
        // A wholly corrupt file must not panic or half-parse: the fault-isolated
        // reader returns an empty layer so the rest of the config chain survives.
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("after epoch")
            .as_nanos();
        let path = std::env::temp_dir().join(format!("hf-config-shock-{nanos}.toml"));
        std::fs::write(&path, "this is = = not valid toml [[[").expect("write garbage");
        assert_eq!(
            super::read_provider_file(&path),
            ProviderSettings::default()
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn export_after_shock_only_carries_valid_fields() {
        let parsed = settings(concat!(
            "[provider]\n",
            "model = \"m\"\n",
            "context_window = 65536\n",
            "max_tokens = \"broken\"\n",
        ));
        let exported = parsed.to_toml_string();
        assert!(exported.contains("model = \"m\""));
        assert!(exported.contains("context_window = 65536"));
        assert!(
            !exported.contains("max_tokens"),
            "broken field must not be exported: {exported}"
        );
    }

    #[test]
    fn unknown_fields_and_future_versions_are_ignored() {
        let parsed = settings(concat!(
            "version = 99\n",
            "[provider]\n",
            "name = \"deepseek\"\n",
            "future_field = \"anything\"\n"
        ));
        assert_eq!(parsed.name.as_deref(), Some("deepseek"));
        assert_eq!(parsed.version, Some(99));
    }

    #[test]
    fn out_of_range_integer_is_skipped() {
        let parsed = settings("[provider]\nmax_tokens = 99999999999\n");
        assert_eq!(parsed.max_tokens, None);
    }

    #[test]
    fn toml_roundtrip_preserves_fields() {
        let original = ProviderSettings {
            name: Some("deepseek".to_string()),
            protocol: Some(ProviderProtocol::OpenAi),
            base_url: Some("https://api.deepseek.com/v1".to_string()),
            api_key_env: Some("DEEPSEEK_API_KEY".to_string()),
            api_key: None,
            auth_token_env: None,
            model: Some("deepseek-v4-pro".to_string()),
            max_tokens: Some(16384),
            reasoning_effort: Some("high".to_string()),
            context_window: Some(65536),
            sampling: SamplingParams {
                temperature: Some(0.7),
                seed: Some(42),
                ..SamplingParams::default()
            },
            version: Some(CONFIG_VERSION),
            proxy: None,
            status: super::StatusConfig {
                cache_hit: Some(false),
                ..super::StatusConfig::default()
            },
            summary: super::SummaryConfig {
                mode: Some(super::TurnSummaryMode::Detailed),
            },
            journal: super::JournalConfig {
                dir: None,
                max_bytes_per_day: None,
                enabled: Some(true),
                inject_today_head: Some(false),
            },
            turn: super::TurnConfig {
                max_iterations: Some(96),
            },
            workspace: super::WorkspaceConfig {
                git_status_scope: Some("cwd_subtree".to_string()),
                instruction_scope: Some("cwd".to_string()),
            },
            memory: super::MemoryPromotionConfig {
                enabled: Some(true),
                mode: Some("agent".to_string()),
                min_repeats: Some(4),
                window_turns: Some(12),
                per_turn_proposals: Some(2),
            },
            hooks: super::HooksConfig {
                rules: vec![super::HookRule {
                    event: Some("tool_pre".to_string()),
                    command: Some("python audit.py".to_string()),
                    matcher: Some("bash".to_string()),
                    timeout_ms: Some(2000),
                }],
            },
        };
        let parsed = settings(&original.to_toml_string());
        assert_eq!(parsed, original);
    }

    #[test]
    fn workspace_scopes_parse_merge_and_reject_unknown_values() {
        let parsed = settings(
            "[workspace]
git_status_scope = \"cwd_subtree\"
instruction_scope = \"cwd\"
",
        );
        assert_eq!(parsed.workspace.git_status_scope(), "cwd_subtree");
        assert_eq!(parsed.workspace.instruction_scope(), "cwd");
        let exported = parsed.to_toml_string();
        assert!(
            exported.contains(
                "[workspace]
git_status_scope = \"cwd_subtree\""
            ),
            "export must carry the git scope: {exported}"
        );
        assert!(
            exported.contains("instruction_scope = \"cwd\""),
            "export must carry the instruction scope: {exported}"
        );

        // A later layer wins; an absent layer keeps the explicit value.
        let mut merged = settings(
            "[workspace]
instruction_scope = \"cwd\"
",
        );
        merged.merge(settings(
            "[workspace]
instruction_scope = \"git_root\"
",
        ));
        assert_eq!(merged.workspace.instruction_scope(), "git_root");
        merged.merge(settings(
            "[summary]
mode = \"off\"
",
        ));
        assert_eq!(merged.workspace.instruction_scope(), "git_root");

        // Absent table and unknown values land on today's behaviour defaults.
        assert_eq!(settings("").workspace.git_status_scope(), "repo");
        assert_eq!(settings("").workspace.instruction_scope(), "git_root");
        assert_eq!(
            settings(
                "[workspace]
git_status_scope = \"bogus\"
instruction_scope = \"repo\"
"
            )
            .workspace
            .git_status_scope(),
            "repo",
            "unknown git scope must be skipped"
        );
        assert_eq!(
            settings(
                "[workspace]
git_status_scope = \"bogus\"
instruction_scope = \"repo\"
"
            )
            .workspace
            .instruction_scope(),
            "git_root",
            "unknown instruction scope must be skipped"
        );
    }

    #[test]
    fn turn_max_iterations_parses_merges_and_rejects_zero() {
        let parsed = settings("[turn]\nmax_iterations = 128\n");
        assert_eq!(parsed.turn.max_iterations, Some(128));
        let exported = parsed.to_toml_string();
        assert!(
            exported.contains("[turn]\nmax_iterations = 128"),
            "export must carry the step budget: {exported}"
        );
        // A later layer wins, and a layer that omits the table keeps it.
        let mut merged = settings("[turn]\nmax_iterations = 64\n");
        merged.merge(settings("[turn]\nmax_iterations = 128\n"));
        assert_eq!(merged.turn.max_iterations, Some(128));
        merged.merge(settings("[summary]\nmode = \"off\"\n"));
        assert_eq!(merged.turn.max_iterations, Some(128));
        // Zero, negative and junk are skipped rather than stopping every turn.
        for bad in [
            "[turn]\nmax_iterations = 0\n",
            "[turn]\nmax_iterations = -4\n",
            "[turn]\nmax_iterations = \"many\"\n",
        ] {
            assert_eq!(settings(bad).turn.max_iterations, None, "{bad}");
        }
    }

    #[test]
    fn hooks_rules_parse_concatenate_and_export_round_trip() {
        let parsed = settings(
            "[[hooks]]\nevent = \"tool_pre\"\ncommand = \"python audit.py\"\nmatch = \"bash\"\ntimeout_ms = 2000\n\n[[hooks]]\nevent = \"session_end\"\ncommand = \"pwsh -File notify.ps1\"\n",
        );
        assert_eq!(parsed.hooks.rules.len(), 2);
        assert_eq!(parsed.hooks.rules[0].event.as_deref(), Some("tool_pre"));
        assert_eq!(parsed.hooks.rules[0].matcher.as_deref(), Some("bash"));
        assert_eq!(parsed.hooks.rules[0].timeout_ms, Some(2000));
        assert_eq!(parsed.hooks.rules[1].event.as_deref(), Some("session_end"));
        assert!(parsed.hooks.rules[1].matcher.is_none());
        let exported = parsed.to_toml_string();
        assert!(exported.contains("[[hooks]]"), "{exported}");
        assert!(exported.contains("event = \"tool_pre\""), "{exported}");
        assert!(exported.contains("match = \"bash\""), "{exported}");
        let reparsed = settings(&exported);
        assert_eq!(reparsed.hooks, parsed.hooks, "export reloads identically");

        // Layers concatenate — both layers' rules install, project appended
        // after user.
        let mut merged = settings("[[hooks]]\nevent = \"turn_start\"\ncommand = \"one\"\n");
        merged.merge(settings(
            "[[hooks]]\nevent = \"turn_end\"\ncommand = \"two\"\n",
        ));
        assert_eq!(merged.hooks.rules.len(), 2);
        assert_eq!(merged.hooks.rules[0].command.as_deref(), Some("one"));
        assert_eq!(merged.hooks.rules[1].command.as_deref(), Some("two"));

        // Defaults: no table means no rules — the face ships inert.
        assert!(settings("").hooks.rules.is_empty());
        // Bad entries are skipped whole: unknown event, empty command,
        // non-table entry, unknown fields ignored without killing the rest.
        let bad = settings(
            "[[hooks]]\nevent = \"martian\"\ncommand = \"x\"\n\n[[hooks]]\nevent = \"tool_post\"\ncommand = \"\"\n\n[[hooks]]\nevent = \"tool_pre\"\ncommand = \"kept\"\n",
        );
        assert_eq!(bad.hooks.rules.len(), 1, "{bad:?}");
        assert_eq!(bad.hooks.rules[0].command.as_deref(), Some("kept"));
        // Zero timeout counts as unset, the same discipline as the numbers.
        let zero = settings("[[hooks]]\nevent = \"tool_pre\"\ncommand = \"x\"\ntimeout_ms = 0\n");
        assert_eq!(zero.hooks.rules[0].timeout_ms, None);
    }

    #[test]
    fn memory_promotion_parses_merges_exports_and_defaults_to_off() {
        let parsed = settings(
            "[memory.promotion]\nenabled = true\nmode = \"agent\"\nmin_repeats = 4\nwindow_turns = 10\nper_turn_proposals = 2\n",
        );
        assert!(parsed.memory.enabled());
        assert_eq!(parsed.memory.mode(), "agent");
        assert_eq!(parsed.memory.min_repeats(), 4);
        assert_eq!(parsed.memory.window_turns(), 10);
        assert_eq!(parsed.memory.per_turn_proposals(), 2);
        let exported = parsed.to_toml_string();
        assert!(
            exported.contains("[memory.promotion]"),
            "export must carry the table: {exported}"
        );
        assert!(exported.contains("mode = \"agent\""), "{exported}");
        assert!(exported.contains("min_repeats = 4"), "{exported}");

        // A later layer wins field-wise; an absent layer keeps every value.
        let mut merged = settings("[memory.promotion]\nenabled = true\nmode = \"notice\"\n");
        merged.merge(settings("[memory.promotion]\nmode = \"agent\"\n"));
        assert!(merged.memory.enabled(), "absent field never erases");
        assert_eq!(merged.memory.mode(), "agent");
        merged.merge(settings("[summary]\nmode = \"off\"\n"));
        assert_eq!(merged.memory.mode(), "agent");

        // Defaults: the whole feature ships inert.
        let bare = settings("");
        assert!(!bare.memory.enabled());
        assert_eq!(bare.memory.min_repeats(), 3);
        assert_eq!(bare.memory.window_turns(), 20);
        assert_eq!(bare.memory.per_turn_proposals(), 1);
        assert_eq!(bare.memory.mode(), "notice");
        // Bad values are skipped, not fatal; zero counts as unset.
        let bad =
            settings("[memory.promotion]\nmode = \"bogus\"\nmin_repeats = 0\nwindow_turns = -1\n");
        assert_eq!(bad.memory.mode(), "notice");
        assert_eq!(bad.memory.min_repeats(), 3);
        assert_eq!(bad.memory.window_turns(), 20);
    }

    #[test]
    fn summary_mode_parses_and_defaults_to_brief() {
        let parsed = settings("[summary]\nmode = \"off\"\n");
        assert_eq!(parsed.summary.mode(), super::TurnSummaryMode::Off);
        let parsed = settings("[summary]\nmode = \"detailed\"\n");
        assert_eq!(parsed.summary.mode(), super::TurnSummaryMode::Detailed);
        // Absent table and unknown values both land on the brief default.
        assert_eq!(settings("").summary.mode(), super::TurnSummaryMode::Brief);
        assert_eq!(
            settings("[summary]\nmode = \"bogus\"\n").summary.mode(),
            super::TurnSummaryMode::Brief
        );
    }

    #[test]
    fn summary_mode_layer_merge_keeps_explicit_value() {
        let mut base = settings("[summary]\nmode = \"off\"\n");
        base.merge(settings("")); // an absent layer must not reset the mode
        assert_eq!(base.summary.mode(), super::TurnSummaryMode::Off);
        base.merge(settings("[summary]\nmode = \"brief\"\n"));
        assert_eq!(base.summary.mode(), super::TurnSummaryMode::Brief);
    }

    #[test]
    fn toml_quotes_special_characters() {
        let original = ProviderSettings {
            base_url: Some("http://x/\"a\"\\b".to_string()),
            ..ProviderSettings::default()
        };
        let parsed = settings(&original.to_toml_string());
        assert_eq!(parsed.base_url, original.base_url);
    }

    #[test]
    fn unparseable_file_degrades_to_empty_layer() {
        let path = temp_path("broken");
        fs::write(&path, "[provider\nname =").expect("write broken toml");
        let parsed = super::read_provider_file(&path);
        assert_eq!(parsed, ProviderSettings::default());
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn missing_file_degrades_to_empty_layer() {
        let parsed = super::read_provider_file(&temp_path("absent"));
        assert_eq!(parsed, ProviderSettings::default());
    }

    #[test]
    fn config_file_paths_are_user_then_project() {
        let paths = super::config_file_paths(Path::new("/proj"), Path::new("/home"));
        assert_eq!(paths.len(), 2);
        assert_eq!(paths[0], PathBuf::from("/home/.heartflow/config.toml"));
        assert_eq!(paths[1], PathBuf::from("/proj/.heartflow/config.toml"));
    }

    #[test]
    fn config_layers_append_override_last() {
        // `-c/--config` merges as the highest file layer: user, project, override.
        // Driven directly so the test never writes the process-global `OnceLock`.
        let paths = super::config_layers(
            Path::new("/proj"),
            Path::new("/home"),
            Some(Path::new("/explicit/cfg.toml")),
        );
        assert_eq!(paths.len(), 3);
        assert_eq!(paths[0], PathBuf::from("/home/.heartflow/config.toml"));
        assert_eq!(paths[1], PathBuf::from("/proj/.heartflow/config.toml"));
        assert_eq!(paths[2], PathBuf::from("/explicit/cfg.toml"));
    }

    #[test]
    fn json_config_file_parses_into_settings() {
        // A `.json` override is transcoded into the same table shape as TOML.
        let path = temp_path("json-config").with_extension("json");
        fs::write(
            &path,
            r#"{"provider": {"name": "deepseek", "model": "deepseek-v4-pro", "max_tokens": 8192}}"#,
        )
        .expect("write json");
        let parsed = super::read_provider_file(&path);
        assert_eq!(parsed.name.as_deref(), Some("deepseek"));
        assert_eq!(parsed.model.as_deref(), Some("deepseek-v4-pro"));
        assert_eq!(parsed.max_tokens, Some(8192));
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn broken_json_config_degrades_to_empty_layer() {
        let path = temp_path("json-broken").with_extension("json");
        fs::write(&path, "{\"provider\": ").expect("write broken json");
        let parsed = super::read_provider_file(&path);
        assert_eq!(parsed, ProviderSettings::default());
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn status_table_parses_and_defaults_to_all_on() {
        // A file with no [status] at all keeps every segment on.
        assert_eq!(settings("").status, super::StatusConfig::default());
        assert!(settings("").status.any_on());
        // One explicit toggle flips only that segment.
        let parsed = settings("[status]\ncache_hit = false\ncost = false\n");
        assert!(parsed.status.context_bar_on());
        assert!(!parsed.status.cache_hit_on());
        assert!(!parsed.status.cost_on());
        assert!(parsed.status.session_total_on());
    }

    #[test]
    fn status_bad_values_are_skipped_not_poisonous() {
        // Wrong-typed values warn and fall back to the default (on); the good
        // sibling in the same table still applies.
        let parsed = settings("[status]\ncost = \"yes\"\nsession_total = 3\ncontext_bar = false\n");
        assert!(parsed.status.cost_on(), "string cost falls back to on");
        assert!(
            parsed.status.session_total_on(),
            "int session_total falls back to on"
        );
        assert!(!parsed.status.context_bar_on(), "the good sibling applies");
    }

    #[test]
    fn status_layers_merge_per_field() {
        let mut merged = settings("[status]\ncache_hit = false\n");
        merged.merge(settings("[status]\ncost = false\ncontext_bar = false\n"));
        // Project-set keys win; user-only keys survive.
        assert!(!merged.status.context_bar_on());
        assert!(!merged.status.cache_hit_on(), "user layer's off survives");
        assert!(!merged.status.cost_on());
        assert!(merged.status.session_total_on(), "untouched key stays on");
    }

    fn temp_path(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "heartflow-cfg-test-{}-{label}.toml",
            std::process::id()
        ))
    }
}
