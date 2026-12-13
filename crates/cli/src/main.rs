mod acp;
mod autopilot;
mod config;
mod core;
mod dock;
mod doctor;
mod editor;
mod hooks;
mod interact;
mod journal;
mod keymap;
mod markdown;
mod mascot;
mod permissions;
mod plan;
mod promotion;
mod render;
mod session_tools;
mod settings;
mod shell;
mod slash;
mod spec;
mod storage;
mod theme;
mod tool_exec;
mod tui;
mod turn;
mod viewport_term;

// mimalloc serves the hot allocation streams (serde_json parsing on every
// SSE chunk, per-tool-call JSON round trips) measurably faster than the
// system allocator on Windows, with no code change beyond this line.
#[global_allocator]
static GLOBAL_ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

use std::collections::{BTreeMap, VecDeque};
use std::env;
use std::fs;
use std::io::{self, IsTerminal, Read};
use std::path::{Path, PathBuf};
use std::process;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use api::{AnthropicClient, OpenAiClient};
use clap::Parser;
use crossterm::style::Stylize;
use inquire::Confirm;
use runtime::{
    execute_bash, is_dangerous_command, load_system_prompt, load_system_prompt_with_manifest,
    truncate_chars, workspace_context_brief, AgentEvent, BashCommandInput, CompactionConfig,
    ContentBlock, ConversationRuntime, InstructionProjection, InstructionScope, MessageRole,
    Session, TokenUsage, ToolSpec, WorkspaceContextBrief, WorkspaceScopeParams,
};
use store::{role_str, SearchHit, SearchMethod, Store};
use tokio_util::sync::CancellationToken;

use config::{load_merged_mcp, load_provider_selection, ConfigWatcher};
use core::{guide_context, guide_draft, HeartModel};
use provider::{
    builtin_base_url, load_catalog, load_merged_settings, persist_discovered, persist_model,
    persist_selection, AnthropicStreamClient, CassetteClient, CassetteMode, CatalogModel,
    ModelSource, ProviderCatalog, ProviderProtocol, ProviderSelection, ProviderSettings,
    TransportClient, CONFIG_VERSION,
};
use render::TerminalRenderer;
// Persistence subsystem (Phase 1 thinning): re-exported crate-wide so existing
// call sites (`home_dir`, `SessionShared`, `save_session_async`, ...) and
// `crate::`/`super::` paths in sibling modules and tests keep resolving. The
// wildcard is deliberate: some items are used only by the test build, so an
// explicit list would trip `unused_imports` in the non-test compilation.
#[allow(clippy::wildcard_imports)]
pub(crate) use storage::*;
// CLI argument surface (Phase 1 thinning): `run` parses `Cli` and dispatches on
// `Action`/`ConfigAction`; the clap subcommand types stay private to `shell`.
pub(crate) use shell::{Action, Cli, ConfigAction, ConfigSurface};
// Interactive terminal primitives (cli-thinning): the blocking REPL's
// permission prompter and `ask_user` question flow, re-exported crate-wide so
// `main.rs` call sites and `super::` test paths keep resolving.
#[allow(clippy::wildcard_imports)]
pub(crate) use interact::*;
// Tool routing + MCP connection glue (cli-thinning): `NativeToolExecutor`,
// `AgentToolExecutor`, `McpToolset` and the connect helpers, re-exported so the
// `AgentRuntime` alias, `build_runtime*` and `super::` test paths keep
// resolving.
#[allow(clippy::wildcard_imports)]
pub(crate) use tool_exec::*;
// Permission policy resolution (cli-thinning): the mode -> policy mapping, the
// prompt gates and the hard-gate `BlockPrompter`, re-exported so `main.rs`
// dispatch sites and `super::` test paths keep resolving.
#[allow(clippy::wildcard_imports)]
pub(crate) use permissions::*;
// Plan mode + Hermes task loop (cli-thinning): the plan-document helpers, the
// fresh-context task orchestrator and the reflection tail, re-exported so the
// `/plan` dispatch sites and `super::` test paths keep resolving.
#[allow(clippy::wildcard_imports)]
pub(crate) use plan::*;
// Spec mode confirmation flow (cli-thinning): the spec-path reservation, the
// research-first brief and the three-way confirmation overlay, re-exported so
// the `/spec` dispatch sites resolve.
#[allow(clippy::wildcard_imports)]
pub(crate) use spec::*;
// Loop-mode auto-continue driver (cli-thinning): the mission-driven autopilot
// that keeps running turns until the mission completes or blocks.
#[allow(clippy::wildcard_imports)]
pub(crate) use autopilot::*;
// Interactive turn rendering + driving (cli-thinning): `TurnRenderer`,
// `TurnOutcome` and `run_turn_interactive`, re-exported so the REPL, `plan.rs`,
// `doctor` and `super::` test paths keep resolving.
#[allow(clippy::wildcard_imports)]
pub(crate) use turn::*;
// `hf doctor` diagnostics (cli-thinning): the health checks, FAQ and `--ai`
// repair turn, re-exported so the `run` dispatch site and `super::` test paths
// keep resolving.
#[allow(clippy::wildcard_imports)]
pub(crate) use doctor::*;
// Slash-command dispatch (cli-thinning): the `/` command table and its handler
// families, re-exported so the REPL loop's call sites
// (`dispatch_slash_command`/`LoopControl`/`handle_bang_command`) and the
// `super::` test paths keep resolving unchanged.
#[allow(clippy::wildcard_imports)]
pub(crate) use slash::*;

/// Fallback date only when the system clock reads before the Unix epoch; the
/// live value comes from `current_date()` so the prompt never hardcodes a date.
const DEFAULT_DATE: &str = "2026-03-31";

/// Today's date as `YYYY-MM-DD` derived from the system clock (UTC). UTC is
/// deliberate: the CLI ships no timezone database, and a UTC date is honest and
/// identical across machines. Falls back to `DEFAULT_DATE` only for a pre-epoch
/// clock, which never happens on real systems.
pub(crate) fn current_date() -> String {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(elapsed) => format_iso_date(i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)),
        Err(_) => DEFAULT_DATE.to_string(),
    }
}

/// Render Unix seconds as a UTC `YYYY-MM-DD` calendar date.
fn format_iso_date(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}")
}

/// Days-since-epoch to proleptic-Gregorian `(year, month, day)` via Howard
/// Hinnant's `civil_from_days` (400-year eras), so no calendar crate is needed.
/// Integer-only and correct across the epoch boundary.
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let day_of_era = z - era * 146_097; // [0, 146096]
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365; // [0, 399]
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100); // [0, 365]
    let shifted_month = (5 * day_of_year + 2) / 153; // [0, 11] (Mar = 0)
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1; // [1, 31]
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    }; // [1, 12]
    let year = if month <= 2 { year + 1 } else { year };
    (year, month, day)
}

/// Cap on chained automatic restarts, guarding against a crash-restart loop.
const MAX_RESTART_DEPTH: usize = 5;

/// Tool results longer than this are folded in the terminal; the full text is
/// kept in the session state for `/expand`. Chosen to fit a typical screen.
pub(crate) const FOLD_TOOL_OUTPUT_LINES: usize = 40;

// The transport is wrapped in a cassette so a live session can be recorded and
// replayed offline (`HEARTFLOW_CASSETTE`). Unset, the wrapper is an exact
// passthrough: no relay task, no buffering, no behavioural delta.
pub(crate) type AgentRuntime =
    ConversationRuntime<CassetteClient<TransportClient>, AgentToolExecutor>;

fn main() {
    init_logging();
    let runtime_result = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build();
    let runtime = match runtime_result {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("failed to start async runtime: {error}");
            process::exit(1);
        }
    };
    // `run` reports whether `/restart` was confirmed in the REPL: re-exec a
    // fresh process (picking up a replaced binary and a full config/MCP reload)
    // and exit with its status.
    match runtime.block_on(run()) {
        Ok(true) => perform_restart(),
        Ok(false) => {}
        Err(error) => {
            eprintln!("{error}");
            process::exit(1);
        }
    }
}

/// Compute the next chained-restart depth from the inherited env marker.
/// Returns `None` when the loop guard is exhausted or the value is not numeric.
fn next_restart_depth(current: Option<&str>) -> Option<usize> {
    let depth = match current {
        Some(raw) => raw.trim().parse::<usize>().ok()?,
        None => 0,
    };
    if depth >= MAX_RESTART_DEPTH {
        return None;
    }
    Some(depth + 1)
}

/// Re-exec the current executable with the original arguments, carrying a depth
/// marker so a crash-restart loop is capped. Exits the process either way.
fn perform_restart() -> ! {
    let depth_guard = next_restart_depth(env::var("HEARTFLOW_RESTART_DEPTH").ok().as_deref());
    let Some(depth) = depth_guard else {
        eprintln!(
            "restart aborted: reached the {MAX_RESTART_DEPTH}-restart limit; relaunch manually"
        );
        process::exit(1);
    };
    let exe = match env::current_exe() {
        Ok(exe) => exe,
        Err(error) => {
            eprintln!("restart failed: cannot locate current executable: {error}");
            process::exit(1);
        }
    };
    let args: Vec<String> = env::args().skip(1).collect();
    match process::Command::new(&exe)
        .args(&args)
        .env("HEARTFLOW_RESTART_DEPTH", depth.to_string())
        .spawn()
    {
        Ok(mut child) => match child.wait() {
            Ok(status) => process::exit(status.code().unwrap_or(0)),
            Err(error) => {
                eprintln!("restart failed waiting for child: {error}");
                process::exit(1);
            }
        },
        Err(error) => {
            eprintln!("restart failed to launch {}: {error}", exe.display());
            process::exit(1);
        }
    }
}

/// Logs go to stderr and stay silent unless `HEARTFLOW_LOG` opts in. When a
/// turn dock is live, log lines route through the dock instead — raw stderr
/// would paint at the cursor and write straight through the pinned dock
/// rows (observed: a `repair_tool_pairing` WARN landed mid-transcript).
/// The dock sink is line-buffered, so the fmt layer's field-by-field writes
/// still assemble into whole lines above the dock.
fn init_logging() {
    use tracing_subscriber::EnvFilter;
    let filter = env::var("HEARTFLOW_LOG").unwrap_or_else(|_| "warn".to_string());
    let filter = EnvFilter::try_new(filter).unwrap_or_else(|_| EnvFilter::new("warn"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .with_writer(crate::dock::LogWriter)
        .compact()
        .try_init();
}

async fn run() -> Result<bool, Box<dyn std::error::Error>> {
    let cli = Cli::parse();
    // An explicit `-c/--config` file is the highest file layer; record it before
    // any provider resolution so every `resolve_selection` call sees it. Relative
    // paths anchor to the current directory for stable reads and display.
    provider::set_config_override(cli.config.clone().map(|path| {
        if path.is_absolute() {
            path
        } else {
            env::current_dir().map_or_else(|_| path.clone(), |cwd| cwd.join(&path))
        }
    }));
    // Resolve the transport proxy once, before any client is built: config
    // `[proxy]` > `HEARTFLOW_PROXY*` > `HTTPS_PROXY`/`ALL_PROXY`/`HTTP_PROXY` >
    // Windows system proxy > direct, with a one-shot liveness probe so a dead
    // proxy degrades to direct instead of burning a connect timeout per
    // request. Every transport reads the process-global resolution.
    let home = home_dir();
    let cwd = env::current_dir().unwrap_or_default();
    proxy::init_global(
        provider::config::load_merged_settings(&cwd, &home)
            .proxy
            .as_ref(),
    );
    // Phase 0 compaction observation: durable counters next to the sessions
    // directory so `hf doctor` (a separate process) can report what the
    // conversation processes recorded. Without this the events stay visible
    // through tracing only.
    runtime::set_compact_stats_path(sessions_dir().join("compaction-stats.json"));
    // §6 checkpoints: a private shadow git repo per project under the config
    // root; write-class tools snapshot into it before mutating anything, and
    // `/restore` brings tracked files back. Tests and library consumers keep
    // checkpointing off by default.
    runtime::set_checkpoint_root(Some(home.join(".heartflow").join("checkpoints")));
    // One conversation's mutable state (persistence, mirror, folded-output
    // stash); instance-scoped so a future parallel section owns its own.
    let state = new_session_state();
    let mut restart = false;
    match cli.into_action()? {
        Action::PrintSystemPrompt { cwd, date, explain } => print_system_prompt(cwd, date, explain),
        Action::PrintCapabilities => println!("{}", runtime::render_capabilities()),
        Action::ResumeSession {
            session_path,
            command,
            provider,
            model,
        } => {
            // Bare `-r`/`--resume` restores the most recent session; `list_sessions`
            // is mtime-descending, so its head is the last one touched.
            if let Some(session_path) = session_path.or_else(|| list_sessions().into_iter().next())
            {
                if let Some(command) = command {
                    // One-shot slash command run against the saved session, then exit.
                    resume_session(&state, &session_path, &command);
                    return Ok(false);
                }
                // No --run: reopen the interactive REPL with the conversation restored.
                let mut session = load_saved_session(&session_path)
                    .map_err(|error| format!("failed to restore session: {error}"))?;
                // §26 P1: a session recorded elsewhere is flagged and the
                // operator picks the project, so the old transcript never
                // silently mixes with another project's context.
                reconcile_resume_cwd(&mut session, true);
                // §26 P2: a restored snapshot's summaries are injected once
                // into the next turn context ("already done, do not redo").
                // Set the pending flag at the resume entry point only — an
                // `/effort` rebuild reuses the state and must not re-inject.
                if session
                    .turn_summaries
                    .as_ref()
                    .is_some_and(|s| !s.is_empty())
                {
                    lock_state(&state).turn_summaries_inject_pending = true;
                }
                // Continue this transcript in place: adopt its id so later
                // turns overwrite the same file and update the same row.
                adopt_session_path(&state, &session_path);
                let selection = resolve_selection(provider.as_deref(), model.as_deref())?;
                println!(
                    "Restored session from {} ({} messages).",
                    session_path.display(),
                    session.messages.len()
                );
                restart = run_repl(&state, selection, session).await?;
            } else {
                if command.is_some() {
                    return Err("no saved session to run --run against".to_string().into());
                }
                eprintln!("no saved session to resume; starting a fresh REPL");
                let selection = resolve_selection(provider.as_deref(), model.as_deref())?;
                restart = run_repl(&state, selection, Session::new()).await?;
            }
        }
        Action::Prompt {
            instruction,
            provider,
            model,
            quiet,
            json,
            jsonl,
        } => {
            let prompt = compose_prompt(&instruction, read_piped_stdin().as_deref());
            if prompt.trim().is_empty() {
                return Err("no prompt: pass text as an argument or pipe it via stdin".into());
            }
            let selection = resolve_selection(provider.as_deref(), model.as_deref())?;
            if jsonl {
                // §20 P2: the streaming JSONL output mode. Stdout is pure
                // JSONL, so nothing else may print on this path.
                return acp::run_prompt_jsonl(&state, selection, &prompt).await;
            }
            let mut runtime = build_runtime(
                &state,
                Session::new(),
                selection,
                false,
                &default_permission_mode(false),
            )?;
            if quiet || json {
                let (text, usage) = run_turn_capture(&state, &mut runtime, &prompt, true).await?;
                let saved = save_session_async(&state, runtime.session()).await.ok();
                if json {
                    println!("{}", turn_json(&text, usage.as_ref(), saved.as_deref()));
                } else {
                    println!("{text}");
                }
            } else {
                run_turn_interactive(&state, &mut runtime, &prompt, None, turn::DockEnv::none())
                    .await?;
            }
        }
        Action::Acp => return acp::run_acp().await,
        Action::Search { query, limit, json } => run_search(&query, limit, json)?,
        Action::Repl { provider, model } => {
            let selection = match resolve_selection(provider.as_deref(), model.as_deref()) {
                Ok(selection) => selection,
                Err(error) => {
                    eprintln!("cannot start the REPL: {error}");
                    eprintln!("hint: run `hf doctor` to diagnose provider/key resolution; the API-key env var must be set in THIS terminal session (restart the shell after setting it).");
                    process::exit(1);
                }
            };
            restart = run_repl(&state, selection, Session::new()).await?;
        }
        Action::Config { action } => match action {
            ConfigAction::Export { surface, output } => export_config(surface, output)?,
            ConfigAction::Import { path } => import_config(&path)?,
        },
        Action::Doctor { fix, ai } => {
            let problems = run_doctor(fix)?;
            if ai {
                doctor_ai_repair(&state, &problems).await?;
            }
        }
        Action::Init { force } => {
            let cwd = env::current_dir().map_err(|error| error.to_string())?;
            println!("{}", write_agents_skeleton(&cwd, force)?);
        }
        Action::Models {
            provider,
            model,
            balance,
        } => run_models(provider, model, balance).await?,
    }
    Ok(restart)
}

pub(crate) fn resolve_selection(
    provider: Option<&str>,
    model: Option<&str>,
) -> Result<ProviderSelection, String> {
    let cwd = env::current_dir().map_err(|error| error.to_string())?;
    let mut selection = load_provider_selection(&cwd, &home_dir(), provider, model)?;
    apply_catalog_output_ceiling(&mut selection);
    // Name anchor: the CLI flag, else the persisted `[provider] name`.
    let name = provider
        .map(str::to_string)
        .or_else(|| provider::load_merged_settings(&cwd, &home_dir()).name);
    warn_endpoint_residue(&selection, name.as_deref());
    Ok(selection)
}

/// §24 P3: a per-model `max_output_tokens` in the catalog wins over the
/// config-layer `[provider] max_tokens` — the catalog entry describes the
/// model, config describes the account default. Best-effort: a missing
/// catalog entry or host mismatch leaves the selection untouched, and env
/// selections have no profile to narrow.
fn apply_catalog_output_ceiling(selection: &mut ProviderSelection) {
    let catalog = load_catalog(&home_dir());
    apply_catalog_output_ceiling_from(selection, &catalog);
}

/// Testable core: the catalog is an argument, not a load.
fn apply_catalog_output_ceiling_from(selection: &mut ProviderSelection, catalog: &ProviderCatalog) {
    let ProviderSelection::Profile(profile) = selection else {
        return;
    };
    let Some(provider) = catalog.provider_by_host(&profile.base_url) else {
        return;
    };
    let Some(model) = provider
        .models
        .iter()
        .find(|model| model.id == profile.model)
    else {
        return;
    };
    if let Some(ceiling) = model.max_output_tokens {
        profile.max_tokens = ceiling;
    }
}

/// Surface endpoint residue whenever a selection resolves (startup, `/provider`,
/// `/bootstrap`, doctor): if the resolved base_url is neither the named
/// provider's builtin nor a legitimate `{NAME}_BASE_URL` override, something —
/// usually a stale project/user-layer config.toml from a previous provider —
/// is pinning the endpoint. Say so now instead of letting the turn 401 against
/// the wrong host with no hint. Custom providers (no builtin default) are
/// exempt: their base_url is the point.
pub(crate) fn warn_endpoint_residue(selection: &ProviderSelection, name: Option<&str>) {
    let (Some(name), Some(resolved)) = (name, selection.base_url()) else {
        return;
    };
    let Some(builtin) = provider::builtin_base_url(name) else {
        return;
    };
    let overridden =
        provider::env_base_url_override(Some(name)).is_some_and(|value| value == resolved);
    if !overridden && resolved != builtin {
        // stderr, not stdout: `hf prompt --json`/`--jsonl` are structured
        // output surfaces (§20), and a note here would corrupt their stream.
        eprintln!(
            "note: base_url is {resolved} — not the builtin for {name}; a project-layer config.toml or env override is still pinning the endpoint"
        );
    }
}

/// Export one merged config surface (no CLI flags, no secret values). `config`
/// is the provider + MCP connection file; `theme`/`keymap`/`settings` are the
/// shell's look/feel/behavior files. Each emits its fully-resolved effective
/// values, so the result is a ready-to-edit template rather than a partial file.
fn export_config(
    surface: ConfigSurface,
    output: Option<PathBuf>,
) -> Result<(), Box<dyn std::error::Error>> {
    let cwd = env::current_dir()?;
    let home = home_dir();
    let text = match surface {
        ConfigSurface::Config => {
            let mut provider = load_merged_settings(&cwd, &home);
            provider.version = Some(CONFIG_VERSION);
            let mut text = provider.to_toml_string();
            text.push_str(&load_merged_mcp(&cwd, &home).to_toml_string());
            text
        }
        ConfigSurface::Theme => theme::Theme::load(&cwd, &home).to_toml_string(),
        ConfigSurface::Keymap => keymap::Keymap::load(&cwd, &home).to_toml_string(),
        ConfigSurface::Settings => settings::Settings::load(&cwd, &home).to_toml_string(),
        // Export emits the full merged catalog (seed + your additions) as a
        // ready-to-edit `provider.toml` template, matching the other surfaces'
        // "fully-resolved effective values" contract.
        ConfigSurface::Provider => load_catalog(&home).to_toml_string(),
    };
    match output {
        Some(path) => {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(&path, text)?;
            println!("config exported -> {}", path.display());
        }
        None => print!("{text}"),
    }
    Ok(())
}

/// Import a config file into the user layer with fault-tolerant normalization.
fn import_config(path: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let contents = fs::read_to_string(path)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    let table: toml::Table = toml::from_str(&contents)
        .map_err(|error| format!("{} is not valid TOML: {error}", path.display()))?;
    let mut settings = ProviderSettings::from_table(&table, &path.display().to_string());
    settings.version = Some(CONFIG_VERSION);
    let mcp_settings = crate::config::McpSettings::from_table(&table, &path.display().to_string());

    let target = home_dir().join(".heartflow").join("config.toml");
    let parent = target
        .parent()
        .ok_or_else(|| format!("config path {} has no parent directory", target.display()))?;
    fs::create_dir_all(parent)?;
    backup_existing(&target)?;
    let mut text = settings.to_toml_string();
    text.push_str(&mcp_settings.to_toml_string());
    fs::write(&target, text)?;
    println!("config imported -> {}", target.display());
    Ok(())
}

pub(crate) fn backup_existing(target: &Path) -> std::io::Result<()> {
    if !target.exists() {
        return Ok(());
    }
    let Some(name) = target.file_name() else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("config path {} has no file name", target.display()),
        ));
    };
    let backup = target.with_file_name(format!("{}.bak", name.to_string_lossy()));
    fs::rename(target, &backup)?;
    println!("previous config backed up -> {}", backup.display());
    Ok(())
}

/// Human-readable platform name and version for the system-prompt environment
/// section, via `os_info`, so the model sees e.g. "Windows 11" / "macOS 14.5"
/// instead of the bare `env::consts::OS` paired with a literal "unknown".
fn os_platform() -> (String, String) {
    let info = os_info::get();
    let version = info.version().to_string();
    let version = if version.trim().is_empty() {
        String::from("unknown")
    } else {
        version
    };
    (info.os_type().to_string(), version)
}

fn print_system_prompt(cwd: PathBuf, date: String, explain: bool) {
    let (os_name, os_version) = os_platform();
    let workspace = resolve_workspace_scope(&cwd);
    if explain {
        match load_system_prompt_with_manifest(
            cwd,
            home_dir(),
            date,
            os_name,
            os_version,
            workspace,
        ) {
            Ok((sections, manifest)) => {
                println!("id | layer | trust | bytes | hash");
                for section in &manifest.sections {
                    println!(
                        "{} | {} | {} | {} | {:08x}",
                        section.id, section.layer, section.trust, section.bytes, section.hash
                    );
                }
                println!(
                    "total_bytes: {} / duplicate_bytes: {} / duplicate_pairs: {}",
                    manifest.total_bytes,
                    manifest.duplicate_bytes,
                    manifest
                        .duplicate_pairs
                        .iter()
                        .map(|(earlier, later)| format!("{earlier}={later}"))
                        .collect::<Vec<_>>()
                        .join(", ")
                );
                println!("{}", sections.join("\n\n"));
            }
            Err(error) => {
                eprintln!("failed to build system prompt: {error}");
                process::exit(1);
            }
        }
        return;
    }
    match load_system_prompt(cwd, home_dir(), date, os_name, os_version, workspace) {
        Ok(sections) => println!("{}", sections.join("\n\n")),
        Err(error) => {
            eprintln!("failed to build system prompt: {error}");
            process::exit(1);
        }
    }
}

/// Detect common toolchains from marker files so the scaffold can pre-fill the
/// build/test commands instead of leaving them all blank.
fn detect_toolchains(cwd: &Path) -> Vec<String> {
    let mut lines = Vec::new();
    if cwd.join("Cargo.toml").exists() {
        lines.push(
            "- Rust (cargo): `cargo build`, `cargo test`, `cargo clippy --all-targets`".to_string(),
        );
    }
    if cwd.join("package.json").exists() {
        lines.push("- Node.js (npm): `npm install`, `npm test`, `npm run build`".to_string());
    }
    if cwd.join("pyproject.toml").exists() || cwd.join("requirements.txt").exists() {
        lines.push("- Python: `pip install -e .`, `pytest`".to_string());
    }
    if cwd.join("go.mod").exists() {
        lines.push("- Go: `go build ./...`, `go test ./...`".to_string());
    }
    lines
}

/// Write a starting `AGENTS.md` into `cwd`. Never clobbers an existing file
/// unless `force` is set; heartflow loads `AGENTS.md` (and legacy `CLAUDE.md`)
/// as repo instructions, so this scaffolds the neutral standard name.
fn write_agents_skeleton(cwd: &Path, force: bool) -> Result<String, String> {
    let path = cwd.join("AGENTS.md");
    if path.exists() && !force {
        return Ok(format!(
            "AGENTS.md already exists at {} (pass --force to overwrite)",
            path.display()
        ));
    }
    let name = cwd.file_name().map_or_else(
        || "this repository".to_string(),
        |s| s.to_string_lossy().into_owned(),
    );
    let mut toolchains = detect_toolchains(cwd);
    if toolchains.is_empty() {
        toolchains.push("- TODO: list the build, test, and run commands".to_string());
    }
    let content = format!(
        "# AGENTS.md\n\
         \n\
         Guidance for AI agents working in `{name}`.\n\
         \n\
         ## Project overview\n\
         \n\
         TODO: one paragraph on what this project does and its key technologies.\n\
         \n\
         ## Commands\n\
         \n\
         Detected toolchains (verify and prune):\n\
         \n\
         {cmds}\n\
         \n\
         ## Architecture\n\
         \n\
         TODO: describe the module layout and the boundaries that must not be crossed.\n\
         \n\
         ## Conventions\n\
         \n\
         TODO: coding style, error handling, and the quality gates to run before committing.\n",
        cmds = toolchains.join("\n"),
    );
    fs::write(&path, content).map_err(|error| format!("{}: {error}", path.display()))?;
    Ok(format!("wrote AGENTS.md -> {}", path.display()))
}

/// Credential + endpoint probe shared by `/bootstrap` and `hf models`: list
/// the models an endpoint advertises. Returns the list plus whether the
/// provider is the DeepSeek-shaped surface that also exposes `/user/balance`.
async fn probe_models(
    profile: &provider::ProviderProfile,
) -> Result<(Vec<api::ModelInfo>, bool), api::ApiError> {
    match profile.protocol {
        // OpenAI-compatible chat and Responses share the same base_url and
        // credential, so `/models` proves both.
        ProviderProtocol::OpenAi | ProviderProtocol::OpenAiResponses => {
            let client =
                OpenAiClient::new(profile.api_key.clone()).with_base_url(profile.base_url.clone());
            client.list_models().await.map(|models| (models, true))
        }
        // Anthropic exposes the same discovery surface with its own auth
        // headers; a provider without the endpoint fails the probe, which is
        // the honest outcome (unverified credentials do not switch).
        ProviderProtocol::Anthropic => {
            let client = AnthropicClient::new(profile.api_key.clone())
                .with_auth_token(profile.auth_token.clone())
                .with_base_url(profile.base_url.clone());
            client.list_models().await.map(|models| (models, false))
        }
    }
}

/// Provider self-bootstrap (`hf models`): list advertised models, report the
/// current model's context window when the server discloses it, and (for
/// `DeepSeek`) fetch the account balance. Read-only; requires an explicit
/// provider so the transport is known.
async fn run_models(
    provider: Option<String>,
    model: Option<String>,
    balance: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let selection = resolve_selection(provider.as_deref(), model.as_deref())?;
    let ProviderSelection::Profile(profile) = &selection else {
        return Err("model self-discovery needs an explicit provider (e.g. `hf --provider deepseek models`); env-driven Anthropic exposes no model endpoint".into());
    };
    let client = OpenAiClient::new(profile.api_key.clone()).with_base_url(profile.base_url.clone());

    println!(
        "provider: {} (base {})",
        profile.protocol.as_str(),
        profile.base_url
    );
    println!("current model: {}", profile.model);

    let mut supports_balance = false;
    match probe_models(profile).await {
        Ok((models, flag)) => {
            supports_balance = flag;
            println!("\nmodels ({}):", models.len());
            for info in &models {
                let context = info.context_length.map_or_else(
                    || "context: n/a".to_string(),
                    |tokens| format!("context: {tokens}"),
                );
                let owner = info.owned_by.as_deref().unwrap_or("-");
                println!("  {:<28} {owner:<12} {context}", info.id);
            }
            match models
                .iter()
                .find(|info| info.id == profile.model)
                .and_then(|info| info.context_length)
            {
                Some(tokens) => println!(
                    "\n{} context window: {tokens} tokens (server-reported)",
                    profile.model
                ),
                None => println!(
                    "\n{} context window: not reported by this endpoint; set HEARTFLOW_AUTO_COMPACT_TOKENS to the model's context window to enable summarize-then-compact once a session crosses half of it",
                    profile.model
                ),
            }
            // Cache the discovery into the catalog's persisted layer so `/model`
            // and completion can offer these ids next session, filed under the
            // provider that owns this base_url.
            let discovered: Vec<(String, Option<u64>)> = models
                .iter()
                .map(|info| (info.id.clone(), info.context_length.map(u64::from)))
                .collect();
            if let Err(error) = persist_discovered(
                &home_dir(),
                &profile.base_url,
                profile.protocol,
                &discovered,
            ) {
                println!("\n(could not cache discovered models: {error})");
            }
        }
        Err(error) => println!("\nmodel list unavailable: {error}"),
    }

    if supports_balance && profile.base_url.contains("deepseek") {
        if !balance {
            // Balance queries hit a quota-consuming endpoint, so they are opt-in.
            println!("\nbalance: skipped (re-run with `--balance` to query; this uses API quota)");
            return Ok(());
        }
        match client.get_balance().await {
            Ok(balance) if !balance.is_available => {
                println!("\nbalance: unavailable for this account");
            }
            Ok(balance) => {
                println!("\nbalance:");
                for entry in &balance.balance_infos {
                    println!(
                        "  {}: total {} (granted {}, topped-up {})",
                        entry.currency,
                        entry.total_balance,
                        entry.granted_balance,
                        entry.topped_up_balance
                    );
                }
            }
            Err(error) => println!("\nbalance unavailable: {error}"),
        }
    }
    Ok(())
}

/// The resume-cwd decision (§26 P1), separated from its I/O so both arms are
/// testable: `original` continues the session in the directory it was saved
/// from (the process moves there before any runtime is built, so the prompt,
/// the rules, and the tools all see the session's own project); `current`
/// keeps the process where it is and the next save re-stamps the snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ResumeCwdChoice {
    Original,
    Current,
}

/// Decide how to reconcile a resumed session's recorded directory with the
/// process's current one. `None` when they match (or the snapshot predates
/// the metadata and records nothing). Interactive runs ask and default to the
/// original project on a bare Enter; one-shot runs (`--run`) cannot ask and
/// get a loud warning on stderr instead of a silent mix.
pub(crate) fn resume_cwd_decision(
    saved: &Path,
    current: &Path,
    interactive: bool,
    answer: Option<&str>,
) -> Option<ResumeCwdChoice> {
    if same_directory(saved, current) {
        return None;
    }
    if !interactive {
        eprintln!(
            "warning: session was saved in {} but hf is running in {}; \
             continuing against the current directory",
            saved.display(),
            current.display()
        );
        return Some(ResumeCwdChoice::Current);
    }
    match answer.map(str::trim).filter(|answer| !answer.is_empty()) {
        Some(answer) if matches!(answer.to_ascii_lowercase().as_str(), "c" | "current") => {
            Some(ResumeCwdChoice::Current)
        }
        // Bare Enter, `o`, or anything unrecognized stays in the session's
        // own project: the conservative default, since the transcript was
        // written against its context.
        _ => Some(ResumeCwdChoice::Original),
    }
}

/// Apply the resume-cwd decision to a freshly loaded session: print the
/// banner, ask when interactive, and move the process when the original
/// project wins. Refreshes the session's recorded directory when the current
/// project wins so the next save stamps the truth.
pub(crate) fn reconcile_resume_cwd(session: &mut Session, interactive: bool) {
    let Some(saved) = session.cwd.clone() else {
        return;
    };
    let Ok(current) = env::current_dir() else {
        return;
    };
    let answer = interactive.then(|| {
        println!(
            "Session was saved in {}; the current directory is {}.",
            saved.display(),
            current.display()
        );
        println!("Continue in the original project [O], or the current directory [c]?");
        let mut line = String::new();
        // Prompt input before the REPL editor owns the terminal: a plain
        // blocking read is the simplest honest way to ask one question.
        match io::stdin().read_line(&mut line) {
            Ok(_) => Some(line),
            Err(_) => None,
        }
    });
    match resume_cwd_decision(&saved, &current, interactive, answer.flatten().as_deref()) {
        None => {}
        Some(ResumeCwdChoice::Original) => {
            // Move the process before the runtime builds its prompt: the
            // session then continues against its own project's rules, git
            // state, and tools. A failed chdir keeps the current directory
            // and says so rather than pretending.
            if let Err(error) = env::set_current_dir(&saved) {
                eprintln!(
                    "warning: could not return to {}: {error}; staying in {}",
                    saved.display(),
                    current.display()
                );
            } else {
                println!("Continuing in the original project.");
            }
        }
        Some(ResumeCwdChoice::Current) => {
            session.cwd = Some(current);
            println!("Continuing in the current directory.");
        }
    }
}

/// Equality for resume purposes: canonical comparison when both paths can be
/// resolved, lexical otherwise. A failed canonicalization never makes two
/// spellings of the same directory look different.
fn same_directory(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

fn resume_session(state: &SessionShared, session_path: &Path, command: &str) {
    let mut session = match load_saved_session(session_path) {
        Ok(session) => session,
        Err(error) => {
            eprintln!("failed to restore session: {error}");
            process::exit(1);
        }
    };
    // §26 P1: one-shot runs cannot ask; a loud warning is the honest
    // alternative to silently mixing the transcript with another project's
    // context (the snapshot keeps its recorded directory either way).
    reconcile_resume_cwd(&mut session, false);
    // Continue this transcript in place: the archive written below must land
    // under the same conversation id the snapshot uses.
    adopt_session_path(state, session_path);
    if !command.starts_with('/') {
        eprintln!("unsupported resumed command: {command}");
        process::exit(2);
    }
    let Some(result) = commands::handle_slash_command(
        command,
        &session,
        CompactionConfig {
            max_estimated_tokens: 0,
            ..CompactionConfig::default()
        },
    ) else {
        let hint = match editor::suggest_command(command) {
            Some(good) => format!(" (did you mean {good}?)"),
            None => String::new(),
        };
        eprintln!("unknown slash command: {command}{hint}");
        process::exit(2);
    };
    // Archive the compaction's dropped region before the snapshot overwrite.
    archive_audits(state, result.audit);
    if let Err(error) = result.session.save_to_path(session_path) {
        eprintln!("failed to persist resumed session: {error}");
        process::exit(1);
    }
    // The segment was folded into the snapshot above; reset its header so the
    // next load does not reject a stale base.
    let segment = session_path.with_extension("jsonl");
    if segment.exists() {
        if let Err(error) = runtime::reset_segment(&segment, result.session.messages.len()) {
            eprintln!("warning: could not reset the session segment: {error}");
        }
    }
    println!("{}", result.message);
}

pub(crate) fn stdin_is_terminal() -> bool {
    io::stdin().is_terminal()
}

/// REPL planning/spec session state (D1, ai-rust-hygiene): the four flags
/// travel together through `run_repl` → `dispatch_slash_command` → every
/// plan/spec handler and are always mutated at mode transitions as a unit.
/// Bundling them replaces four separate `&mut` params per signature and
/// retired nine `too_many_arguments` allows.
#[derive(Default)]
pub(crate) struct ReplPlanState {
    /// `/plan` mode active: research/design turns run under `BlockPrompter`.
    planning: bool,
    /// Path of the markdown contract reserved for the planning session.
    plan_path: Option<PathBuf>,
    /// `/spec` mode active: turns run under `SpecPrompter`.
    speccing: bool,
    /// Path of the markdown contract reserved for the spec session.
    spec_path: Option<PathBuf>,
}

impl ReplPlanState {
    /// Leave every contract mode (used by commands that rebuild the runtime).
    fn clear(&mut self) {
        self.planning = false;
        self.plan_path = None;
        self.speccing = false;
        self.spec_path = None;
    }

    /// Which mode policy should be re-applied after a runtime rebuild.
    fn active_policy(&self) -> Option<&'static str> {
        if self.planning {
            Some("plan")
        } else if self.speccing {
            Some("spec")
        } else {
            None
        }
    }
}

/// Assemble the job registry from the env knobs (§1 pi-jobs), shared by the
/// REPL loop and the TUI's schedule drain (KI-005) so both surfaces enforce
/// the same slot, backlog and wall-clock discipline. Returns the registry and
/// the count of stale records repaired at startup.
pub(crate) fn job_registry_from_env() -> (runtime::JobRegistry, usize) {
    let slots = env::var("HEARTFLOW_JOB_SLOTS")
        .ok()
        .and_then(|raw| raw.trim().parse::<usize>().ok())
        .filter(|n| *n > 0)
        .unwrap_or(runtime::DEFAULT_JOB_SLOTS);
    let job_max_pending = env::var("HEARTFLOW_JOB_MAX_PENDING")
        .ok()
        .and_then(|raw| raw.trim().parse::<usize>().ok())
        .filter(|n| *n > 0)
        .unwrap_or(runtime::DEFAULT_MAX_PENDING);
    // Wall-clock cap on a running worker: a hung job must reach a terminal
    // state, not hold a slot forever. `0` disables; the default (30 min)
    // matches the research-batch launch-time cap discipline.
    let job_wall_timeout = env::var("HEARTFLOW_JOB_TIMEOUT_SECS")
        .ok()
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .map_or(Some(runtime::DEFAULT_JOB_WALL_TIMEOUT), |secs| {
            if secs == 0 {
                None
            } else {
                Some(std::time::Duration::from_secs(secs))
            }
        });
    runtime::set_jobs_root(Some(sessions_dir().join("jobs")));
    let stale_repaired = runtime::reconcile_stale_records();
    (
        runtime::JobRegistry::with_wall_timeout(slots, job_max_pending, job_wall_timeout),
        stale_repaired,
    )
}

async fn run_repl(
    state: &SessionShared,
    selection: ProviderSelection,
    session: Session,
) -> Result<bool, Box<dyn std::error::Error>> {
    // Phase 2 dual-backend gate: `HEARTFLOW_TUI=1` opts into the full-screen
    // ratatui carrier layer; unset keeps the default blocking-line REPL, which
    // stays the proven fallback while the carrier shell is built out. The TUI
    // owns its own runtime and drives turns on an actor task, so the gate
    // consumes `session`/`selection` and returns early (no restart). The move
    // is flow-sensitive: the diverging branch leaves the fall-through path
    // below still owning them.
    if env::var("HEARTFLOW_TUI").is_ok_and(|v| v == "1") {
        let tui_mode = default_permission_mode(true);
        // Connect every MCP server once and share the toolset across sections:
        // N sections then cost one set of server processes, not N. `McpClient`
        // serializes requests per connection, so the shared handle is correct
        // even once sections run turns concurrently.
        let cwd = env::current_dir()?;
        let mcp = Arc::new(connect_mcp_servers(&cwd, &home_dir()));
        let runtime = build_runtime_with_mcp(
            state,
            session,
            selection.clone(),
            true,
            &tui_mode,
            mcp.clone(),
        )?;
        // Header context for the shell: every section shares this selection, so
        // model/cwd/context-window are captured once here, before `selection`
        // moves into the section factory below. The cwd is home-shortened so the
        // header stays compact on deep trees.
        let home = home_dir();
        let cwd_display = match cwd.strip_prefix(&home) {
            Ok(rest) if rest.as_os_str().is_empty() => String::from("~"),
            Ok(rest) => format!("~/{}", rest.display()),
            Err(_) => cwd.display().to_string(),
        };
        let chrome = tui::Chrome {
            model: selection.model().to_string(),
            cwd: cwd_display,
            context_window: resolve_context_window(&selection),
            output_ceiling: selection.max_tokens(),
        };
        // Factory for each additional section: a fresh state handle (its own
        // session id + redaction cache) plus a runtime over a new empty session
        // sharing the one MCP toolset, so sections never share conversation
        // data or a save path. It owns the cloned selection/mode/mcp, so it
        // borrows nothing from this scope.
        let mode = tui_mode;
        // The section factory consumes the selection; the schedule drain needs
        // its own clone (worker jobs resolve the same provider).
        let drain_selection = selection.clone();
        let make_section =
            move || -> Result<(SessionShared, AgentRuntime), Box<dyn std::error::Error>> {
                let section_state = new_session_state();
                let section_runtime = build_runtime_with_mcp(
                    &section_state,
                    Session::new(),
                    selection.clone(),
                    true,
                    &mode,
                    mcp.clone(),
                )?;
                Ok((section_state, section_runtime))
            };
        // KI-005: the TUI session drains due schedules on a periodic tick,
        // same store on disk as the REPL (`/schedule add` anywhere fires
        // here). Workers run read-only, exactly like the REPL's timer path.
        runtime::set_schedules_root(Some(sessions_dir().join("schedules")));
        let schedules = runtime::ScheduleStore::load(&sessions_dir().join("schedules"));
        if schedules.corrupted_on_load() {
            eprintln!("heartflow: schedules.json unreadable; starting from an empty store");
        }
        let (jobs, stale_repaired) = job_registry_from_env();
        if stale_repaired > 0 {
            eprintln!("heartflow: jobs: {stale_repaired} stale record(s) marked stopped");
        }
        let schedule_drain = Some(tui::ScheduleDrain {
            schedules,
            // Cloned before the move: the spawn closure and the drain's own
            // poll/reconcile share the same Arc'd registry inner.
            jobs: jobs.clone(),
            links: std::collections::HashMap::new(),
            // Worker jobs are read-only scouts against the first section's
            // state handle (REPL parity); the registry clone shares the same
            // Arc'd inner, so spawn and poll/reconcile see one ledger.
            spawn_job: Box::new({
                let state = state.clone();
                let selection = drain_selection;
                let runtime_handle = tokio::runtime::Handle::current();
                move |name: &str, prompt: &str| {
                    let runner = WorkerRunner {
                        state: state.clone(),
                        selection: selection.clone(),
                        runtime_handle: runtime_handle.clone(),
                        write: false,
                    };
                    jobs.spawn(name, prompt, Box::new(runner))
                }
            }),
            tick: tui::SCHEDULE_TICK,
        });
        tui::run_shell(state, runtime, make_section, chrome, schedule_drain).await?;
        return Ok(false);
    }
    let mut selection = selection;
    let mut mode = default_permission_mode(true);
    let cwd = env::current_dir()?;
    let mut watcher = ConfigWatcher::new(&cwd, &home_dir());
    // The provider/model catalog backs `/model` display + completion. Loaded
    // once at startup and hot-reloaded on a `provider.toml` edit below.
    let mut catalog = load_catalog(&home_dir());
    set_display_price(state, active_model_price(&selection, &catalog));
    let mut runtime = build_runtime(state, session, selection.clone(), true, &mode)?;
    let mut prompter = CliPermissionPrompter::new();
    // Planning and spec writing run on the *same* runtime (policy swapped in
    // place) so the todo ledger and conversation survive the plan -> execute
    // handoff; `plan_path`/`spec_path` are the exact documents the CLI
    // reserved for the current contract session.
    let mut plan = ReplPlanState::default();
    let history_path = home_dir().join(".heartflow").join("history.txt");
    let mut editor = editor::ReplEditor::new(&history_path);
    editor.set_reduced_motion(settings::Settings::load(&cwd, &home_dir()).reduced_motion);
    // Single live-turn state (queue/guide core). Under the blocking line
    // editor the model is running only inside a turn, so the queue stays
    // empty until P4-c wires keyboard polling; the injection point below is
    // already the final one.
    // Queue durability (§4 停机安全): the pending queue is the user's typed
    // work — restore it from disk before anything can queue new entries.
    // Corruption degrades to an empty queue (honest note), never a refusal
    // to start.
    let (restored_queue, queue_load) = core::FollowUpQueue::load(sessions_dir().join("queue.json"));
    match queue_load {
        core::QueueLoad::Restored { pending, .. } => {
            println!("queue: restored {pending} pending message(s) from the previous session");
        }
        core::QueueLoad::Corrupt => {
            println!("queue: queue.json unreadable; starting from an empty queue");
        }
        core::QueueLoad::Fresh => {}
    }
    let mut model = HeartModel::with_queue(restored_queue);
    lock_state(state).mode = mode.clone();
    // §1 subagent jobs: the supervisor (this REPL session) owns a registry of
    // context-isolated worker jobs. Slots/pending caps come from env with the
    // roadmap defaults; job records persist under sessions/jobs and any
    // record still marked queued/running from a dead process is reconciled
    // to Stopped on startup (a dead process is not live work).
    let (jobs, stale_repaired) = job_registry_from_env();
    let runtime_handle = tokio::runtime::Handle::current();
    if stale_repaired > 0 {
        println!("jobs: {stale_repaired} stale record(s) from a previous process marked stopped");
    }
    // Mission ledger + schedule store (roadmap §1 P-A / scheduled-runs): load
    // from disk first — "恢复优先于新动作" (a compressed/restarted session's
    // first duty is to its durable state, not to new work).
    runtime::set_missions_root(Some(sessions_dir().join("missions")));
    let missions_root = sessions_dir().join("missions");
    let missions = runtime::MissionLedger::load(&missions_root);
    let corrupted_missions = missions.corrupted_on_load();
    if !corrupted_missions.is_empty() {
        println!(
            "missions: {} state file(s) unreadable and skipped: {}",
            corrupted_missions.len(),
            corrupted_missions
                .iter()
                .map(|id| format!("m{id}"))
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    runtime::set_schedules_root(Some(sessions_dir().join("schedules")));
    let schedules_root = sessions_dir().join("schedules");
    let schedules = runtime::ScheduleStore::load(&schedules_root);
    if schedules.corrupted_on_load() {
        println!("schedules: schedules.json unreadable; starting from an empty store");
    }
    // job id → (schedule id, started ms, quiet): closed when the job turns
    // terminal at the loop top, so schedule history reflects reality.
    let mut schedule_links: std::collections::HashMap<u64, (u64, u64, bool)> =
        std::collections::HashMap::new();
    // `/restart` confirmation unwinds the loop and reports upward so `main`
    // re-execs a fresh process; a plain quit leaves this false.
    let mut restart = false;
    mascot::draw_banner(&theme::Theme::current(), &mut io::stdout())?;
    print_repl_preamble();
    // §42 observability: which constraint files this session injected, with
    // source paths (G3 — small verbatim injections were invisible before).
    print_workspace_brief(lock_state(state).workspace_brief.as_ref(), &home_dir());
    // §41: the day file opens with the session's start line — model,
    // transport and workspace, so the day reads as a session timeline. The
    // hook bus fires at the same burying point: one burial, two consumers.
    {
        let cwd = std::env::current_dir().unwrap_or_default();
        let settings = crate::journal::settings_for(&cwd);
        crate::journal::append_event(
            &settings,
            &format!(
                "session started — {} · {}",
                selection.model(),
                cwd.display()
            ),
        );
        crate::hooks::HookBus::for_cwd(&cwd).session_started(selection.model(), &cwd);
    }
    // §35 P0: slash commands captured by the turn dock run between turns, one
    // per loop iteration, in the order they were typed; the loop drains the
    // backlog past the editor read until it is empty.
    let mut held_backlog: VecDeque<String> = VecDeque::new();

    loop {
        let mut captured: Vec<String> = Vec::new();
        // Supervisor wake discipline (pi reason 三分法): worker Progress
        // messages never wake a turn (they live in /jobs log); a Result or a
        // NeedDecision lands in the queue as the next supervisor turn.
        for message in jobs.poll() {
            match message.kind {
                runtime::MessageKind::Result | runtime::MessageKind::NeedDecision => {
                    // A quiet schedule's *success* must not wake the
                    // supervisor (pi scheduled-runs `quiet`); failures and
                    // decision needs always do.
                    if message.kind == runtime::MessageKind::Result
                        && schedule_links
                            .get(&message.job_id)
                            .is_some_and(|(_, _, quiet)| *quiet)
                    {
                        println!(
                            "job #{} finished quietly (scheduled run); /jobs log {} to read it",
                            message.job_id, message.job_id
                        );
                        continue;
                    }
                    let text = format!(
                        "[subagent job #{} {}]\n{}",
                        message.job_id,
                        if message.kind == runtime::MessageKind::Result {
                            "result"
                        } else {
                            "needs decision"
                        },
                        message.text
                    );
                    match model.queue_mut().send(&text, core::QueueSource::Subagent) {
                        Some(id) => println!("job #{} finished; queued as queue entry #{id}", message.job_id),
                        None => println!(
                            "job #{} finished but the queue is full; /jobs log {} to read the result",
                            message.job_id, message.job_id
                        ),
                    }
                }
                runtime::MessageKind::Progress => {}
            }
        }
        // Schedule bookkeeping: close history for terminal schedule-launched
        // jobs, then hand out anything due (external-launcher form, no daemon).
        reconcile_schedule_links(&schedules, &jobs, &mut schedule_links);
        let mut spawn_schedule_job = |name: &str, prompt: &str| {
            let runner = WorkerRunner {
                state: state.clone(),
                selection: selection.clone(),
                runtime_handle: runtime_handle.clone(),
                write: false,
            };
            jobs.spawn(name, prompt, Box::new(runner))
        };
        for notice in drain_due_schedules(
            &schedules,
            &mut schedule_links,
            &mut spawn_schedule_job,
            runtime::DueReason::Timer,
        ) {
            println!("{notice}");
        }
        deliver_queued_injection(
            state,
            &mut runtime,
            &mut model,
            &plan,
            &mut prompter,
            &mut editor,
            &mode,
        )
        .await;
        // Ctrl+D / EOF is a documented quit path (see the banner): save the
        // session and print the resume command just like `/exit`, so the
        // conversation is never silently dropped on the EOF path.
        let ctx = build_completion_context(
            &selection,
            &catalog,
            &mode,
            lock_state(state)
                .web_access
                .load(std::sync::atomic::Ordering::Relaxed),
        );
        // A3 REPL idle drain (roadmap §15; REPL parity with the TUI's KI-005
        // tick arm): the mascot idle tick inside the editor now reaches the
        // schedule/job bookkeeping, so due automation fires while the user is
        // still composing. REPL-loop-top parity in one closure: job messages
        // first (quiet discipline intact), then link reconcile, then the due
        // handout. The closure must not print — the inline viewport is live —
        // so notices collect in `idle_notices` and surface right after the
        // read returns (turn boundary), before anything else touches stdout.
        let mut idle_notices: Vec<String> = Vec::new();
        let line = if let Some(line) = held_backlog.pop_front() {
            Some(line)
        } else {
            {
                let mut idle = || {
                    for message in jobs.poll() {
                        match message.kind {
                            runtime::MessageKind::Result | runtime::MessageKind::NeedDecision => {
                                if message.kind == runtime::MessageKind::Result
                                    && schedule_links
                                        .get(&message.job_id)
                                        .is_some_and(|(_, _, quiet)| *quiet)
                                {
                                    idle_notices.push(format!(
                                    "job #{} finished quietly (scheduled run); /jobs log {} to read it",
                                    message.job_id, message.job_id
                                ));
                                    continue;
                                }
                                let text = format!(
                                    "[subagent job #{} {}]\n{}",
                                    message.job_id,
                                    if message.kind == runtime::MessageKind::Result {
                                        "result"
                                    } else {
                                        "needs decision"
                                    },
                                    message.text
                                );
                                match model.queue_mut().send(&text, core::QueueSource::Subagent) {
                                Some(id) => idle_notices.push(format!(
                                    "job #{} finished; queued as queue entry #{id}",
                                    message.job_id
                                )),
                                None => idle_notices.push(format!(
                                    "job #{} finished but the queue is full; /jobs log {} to read the result",
                                    message.job_id, message.job_id
                                )),
                            }
                            }
                            runtime::MessageKind::Progress => {}
                        }
                    }
                    reconcile_schedule_links(&schedules, &jobs, &mut schedule_links);
                    let mut spawn_idle_job = |name: &str, prompt: &str| {
                        let runner = WorkerRunner {
                            state: state.clone(),
                            selection: selection.clone(),
                            runtime_handle: runtime_handle.clone(),
                            write: false,
                        };
                        jobs.spawn(name, prompt, Box::new(runner))
                    };
                    idle_notices.extend(drain_due_schedules(
                        &schedules,
                        &mut schedule_links,
                        &mut spawn_idle_job,
                        runtime::DueReason::Timer,
                    ));
                };
                editor.read_line(&ctx, &mut idle)?
            }
        };
        for notice in idle_notices {
            println!("{notice}");
        }
        let Some(line) = line else {
            exit_with_resume_hint(state, &runtime).await;
            break;
        };
        // Config edited on disk since the last turn: reload each changed surface
        // through its own path. Provider config re-resolves and rebuilds the
        // runtime (keeping the conversation and current mode); a theme edit just
        // swaps the global palette, which the next turn's renderer picks up.
        // keymap/settings drive the TUI only, so the blocking REPL ignores them.
        let changed = watcher.changed();
        if changed.config {
            reload_config(state, &cwd, &mut selection, &mut runtime, &mode);
            // S4 (roadmap §16 R3): a config edit must not silently kick the
            // session out of plan/spec mode — the flags used to be cleared
            // here, so an agent editing config.toml mid-task dropped the
            // plan contract on the floor. The runtime rebuild resets the
            // permission policy to the mode default, so re-apply the
            // in-place swap the active mode was using (same mechanism
            // `/plan` and `/spec` use on entry).
            if let Some(policy) = plan.active_policy() {
                set_runtime_mode_policy(&mut runtime, policy);
            }
        }
        if changed.theme {
            theme::Theme::reload(&cwd, &home_dir());
        }
        if changed.provider {
            catalog = load_catalog(&home_dir());
        }
        let trimmed = line.trim();
        let control = if trimmed.starts_with('/') {
            let control = dispatch_slash_command(
                state,
                trimmed,
                &mut runtime,
                &mut selection,
                &mut mode,
                &mut plan,
                &mut model,
                &mut prompter,
                &cwd,
                &catalog,
                &mut editor,
                &jobs,
                &missions,
                &schedules,
                &mut schedule_links,
                &runtime_handle,
            )
            .await?;
            // Command-finish boundary for slash commands: the turn path emits
            // its own D in `run_turn_interactive`.
            editor::osc133("D;0");
            control
        } else if trimmed.starts_with('!') {
            handle_bang_command(state, &mode, trimmed).await;
            editor::osc133("D;0");
            LoopControl::Continue
        } else {
            // Running turns cannot be submitted through the blocking line
            // editor yet (P4-c); keep the queue routing explicit so the
            // ratatui event loop only has to flip `begin_turn`.
            if model.is_running() {
                if !model.enqueue(trimmed) {
                    println!("follow-up queue is full; /queue to inspect");
                }
            } else {
                let outcome = if plan.planning {
                    run_turn_interactive(
                        state,
                        &mut runtime,
                        trimmed,
                        Some(&mut BlockPrompter),
                        turn::DockEnv {
                            model: Some(&mut model),
                            jobs: Some(&jobs),
                            captured: Some(&mut captured),
                        },
                    )
                    .await?
                } else if plan.speccing {
                    run_turn_interactive(
                        state,
                        &mut runtime,
                        trimmed,
                        Some(&mut SpecPrompter),
                        turn::DockEnv {
                            model: Some(&mut model),
                            jobs: Some(&jobs),
                            captured: Some(&mut captured),
                        },
                    )
                    .await?
                } else {
                    run_turn_interactive(
                        state,
                        &mut runtime,
                        trimmed,
                        Some(&mut prompter),
                        turn::DockEnv {
                            model: Some(&mut model),
                            jobs: Some(&jobs),
                            captured: Some(&mut captured),
                        },
                    )
                    .await?
                };
                editor.note_turn(outcome.ok);
                // Command-finish boundary, submission-grained: one B per
                // submitted line (editor.rs) pairs with exactly one D here,
                // no matter how many turns/requests that line produced.
                editor::osc133(if outcome.ok { "D;0" } else { "D;1" });
                // Slash commands the dock captured mid-turn run before
                // anything else, including the autopilot's next turn: they
                // are re-fed through this same dispatch path, one per
                // iteration.
                held_backlog.extend(captured.drain(..));
                if held_backlog.is_empty() {
                    // Loop mode: after a kickoff turn, drive the single active
                    // mission to a terminal state autonomously (criteria
                    // unsatisfied -> next turn; blocked 3-consecutive -> stop).
                    // Held-back commands drain first: they run before the
                    // autopilot's next turn.
                    maybe_autopilot(state, &mut runtime, &mut prompter, &mode).await?;
                }
            }
            maybe_auto_compact(state, &mut runtime);
            LoopControl::Continue
        };
        match control {
            LoopControl::Continue => {}
            LoopControl::Exit => break,
            LoopControl::Restart => {
                restart = true;
                break;
            }
        }
    }
    // Shutdown honesty (§4 停机安全): every job still queued/running gets an
    // explicit shutdown verdict with a partial-output note right now, instead
    // of waiting for next-start reconciliation. Covers all three exits
    // (EOF / /exit / /restart); the queue itself needs no flush here — every
    // mutation already persisted synchronously.
    let finalized = jobs.finalize_on_shutdown(if restart {
        "session restarted while the job was running - output is partial"
    } else {
        "session exited while the job was running - output is partial"
    });
    if finalized > 0 {
        println!(
            "{finalized} job(s) still running at exit; marked stopped with a partial-output note"
        );
    }
    // Queue durability honesty: synchronous writes should never fail on a
    // healthy filesystem; a nonzero count means crash-protection was
    // degraded during the session and the user deserves to know now.
    let queue_write_failures = model.queue().persistence_failures();
    if queue_write_failures > 0 {
        println!(
            "warn queue: {queue_write_failures} queue persistence write(s) failed this session - a crash in that window could have lost queued messages"
        );
    }
    Ok(restart)
}

/// Banner lines printed once before the loop starts.
fn print_repl_preamble() {
    println!("heartflow interactive mode");
    println!(
        "Input: Enter sends, Alt/Shift+Enter newline, Up/Down history, Tab completes / commands."
    );
    println!("Quit with /exit or Ctrl+D. Ctrl+C interrupts a running turn; on an idle line it just clears it.");
}

/// Startup line (§42 observability): show the injected constraint set with
/// source paths right after the preamble, before the first turn. Plain
/// `println!` is safe here — the turn dock does not exist yet (same as the
/// preamble itself). `None` degrades to an honest unavailable note.
fn print_workspace_brief(brief: Option<&WorkspaceContextBrief>, home: &Path) {
    let Some(brief) = brief else {
        println!("context injected: (unavailable)");
        return;
    };
    println!("{}", workspace_brief_summary(brief));
    for line in workspace_brief_details(brief, home) {
        println!("  {line}");
    }
}

/// §42 observability: one-line summary of the injected constraint set. The
/// `instruction=cwd` tag appears only when non-default (dock status-line
/// convention: deviations are shown, defaults stay silent).
pub(crate) fn workspace_brief_summary(brief: &WorkspaceContextBrief) -> String {
    let memory = match (brief.memory_user, brief.memory_project) {
        (true, true) => "memory user+project",
        (true, false) => "memory user",
        (false, true) => "memory project",
        (false, false) => "memory none",
    };
    let git = match (brief.git_snapshot, brief.git_status_subtree) {
        (true, true) => "git cwd-subtree",
        (true, false) => "git repo",
        (false, _) => "git none",
    };
    let mut line = format!(
        "context injected: agents {} · rules {} · skills {} · {memory} · {git}",
        brief.instruction_files.len(),
        brief.rules.len(),
        brief.skill_count
    );
    if brief.instruction_cwd {
        line.push_str(" · instruction=cwd");
    }
    line
}

/// Indented detail lines under the summary: every injected instruction file
/// with its source path and real projection, then the rule file paths (G3 —
/// ≤8KB verbatim injections previously had no visible source path).
pub(crate) fn workspace_brief_details(brief: &WorkspaceContextBrief, home: &Path) -> Vec<String> {
    let mut lines = Vec::new();
    for file in &brief.instruction_files {
        let display = file
            .path
            .strip_prefix(&brief.cwd)
            .unwrap_or(file.path.as_path())
            .display()
            .to_string();
        let projection = match file.projection {
            InstructionProjection::Inline => "inline".to_string(),
            InstructionProjection::Index { sections } => format!("index ({sections} sections)"),
        };
        lines.push(format!(
            "{} — {}, {projection}",
            display,
            human_bytes(file.bytes)
        ));
    }
    if !brief.rules.is_empty() {
        let rendered = brief
            .rules
            .iter()
            .map(|path| abbreviate_home(path, home))
            .collect::<Vec<_>>()
            .join(", ");
        lines.push(format!("rules: {rendered}"));
    }
    lines
}

fn human_bytes(bytes: usize) -> String {
    const KIB: f64 = 1024.0;
    if bytes < 1024 {
        format!("{bytes}B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1}K", bytes as f64 / KIB)
    } else {
        format!("{:.1}M", bytes as f64 / (KIB * KIB))
    }
}

fn abbreviate_home(path: &Path, home: &Path) -> String {
    path.strip_prefix(home)
        .map(|rest| format!("~{}{}", std::path::MAIN_SEPARATOR, rest.display()))
        .unwrap_or_else(|_| path.display().to_string())
}

/// Turn boundary: a finished turn's queued follow-ups are merged into one
/// injection message here (locked semantics: never interrupt, always deliver
/// after the turn). A refused/failed injection is re-queued by the caller, so
/// nothing is lost.
async fn deliver_queued_injection(
    state: &SessionShared,
    runtime: &mut AgentRuntime,
    model: &mut HeartModel,
    plan: &ReplPlanState,
    prompter: &mut CliPermissionPrompter,
    editor: &mut editor::ReplEditor,
    mode: &str,
) {
    // Merged mode (opt-in, D2.2): the legacy whole-queue injection. Kept
    // because combining N related follow-ups into one turn saves context.
    if model.queue().is_merged() {
        let Some(injection) = model.queue_mut().drain_injection() else {
            return;
        };
        model.begin_turn();
        let delivery = if plan.planning {
            run_turn_interactive(
                state,
                runtime,
                &injection,
                Some(&mut BlockPrompter),
                turn::DockEnv::none(),
            )
            .await
        } else if plan.speccing {
            run_turn_interactive(
                state,
                runtime,
                &injection,
                Some(&mut SpecPrompter),
                turn::DockEnv::none(),
            )
            .await
        } else {
            run_turn_interactive(
                state,
                runtime,
                &injection,
                Some(prompter),
                turn::DockEnv::none(),
            )
            .await
        };
        model.end_turn();
        match delivery {
            Ok(outcome) => {
                maybe_auto_compact(state, runtime);
                editor.note_turn(outcome.ok);
                // A loop-mode session auto-continues from ANY delivered turn,
                // not just direct input (semantic completeness, B项).
                if plan.active_policy().is_none() {
                    let _ = maybe_autopilot(state, runtime, prompter, mode).await;
                }
            }
            Err(error) => {
                println!("queued delivery failed: {error}");
                editor.note_turn(false);
                let _ = model.enqueue(&injection);
            }
        }
        return;
    }
    // Per-item delivery (default, pi steering model): one entry becomes one
    // turn; a failed turn re-queues *that entry* at the head instead of the
    // old whole-queue blob, and every id ends in a terminal ledger state.
    let Some(entry) = model.queue_mut().take_next() else {
        return;
    };
    model.begin_turn();
    let delivery = if plan.planning {
        run_turn_interactive(
            state,
            runtime,
            &entry.text,
            Some(&mut BlockPrompter),
            turn::DockEnv::none(),
        )
        .await
    } else if plan.speccing {
        run_turn_interactive(
            state,
            runtime,
            &entry.text,
            Some(&mut SpecPrompter),
            turn::DockEnv::none(),
        )
        .await
    } else {
        run_turn_interactive(
            state,
            runtime,
            &entry.text,
            Some(prompter),
            turn::DockEnv::none(),
        )
        .await
    };
    model.end_turn();
    match delivery {
        Ok(outcome) => {
            maybe_auto_compact(state, runtime);
            editor.note_turn(outcome.ok);
            let terminal_state = if outcome.ok {
                core::QueueEntryState::Delivered
            } else {
                core::QueueEntryState::Failed
            };
            model.queue_mut().finish_entry(entry, terminal_state);
            // A loop-mode session auto-continues from ANY delivered turn,
            // not just direct input (semantic completeness, B项).
            if plan.active_policy().is_none() {
                let _ = maybe_autopilot(state, runtime, prompter, mode).await;
            }
        }
        Err(error) => {
            println!("queued delivery failed for #{}: {error}", entry.id);
            editor.note_turn(false);
            model.queue_mut().requeue_front(entry);
        }
    }
}

/// Worker job executor: builds a *fresh, context-isolated* runtime per job
/// (own `Session`, own client) and runs one prompt through it on a blocking
/// thread via the shared multi-thread tokio runtime.
///
/// Permission posture: workers default to `read-only` (scout/research role —
/// they cannot touch files while the operator works); `--write` opts into
/// `workspace-write`. `full` is never granted to a background worker: an
/// unattended agent with unrestricted writes is a hazard, not a feature.
pub(crate) struct WorkerRunner {
    pub(crate) state: SessionShared,
    pub(crate) selection: ProviderSelection,
    pub(crate) runtime_handle: tokio::runtime::Handle,
    pub(crate) write: bool,
}

impl runtime::JobRunner for WorkerRunner {
    fn run(
        &mut self,
        prompt: &str,
        _stop: &runtime::StopFlag,
        emit: &mut dyn FnMut(runtime::MessageKind, &str),
    ) -> Result<String, String> {
        let state = self.state.clone();
        let selection = self.selection.clone();
        let write = self.write;
        let handle = self.runtime_handle.clone();
        handle.block_on(async move {
            emit(runtime::MessageKind::Progress, "worker session starting");
            let mode = if write {
                "workspace-write"
            } else {
                "read-only"
            };
            let mut worker = build_runtime(&state, Session::new(), selection, false, mode)
                .map_err(|error| format!("worker runtime build failed: {error}"))?;
            let (text, _usage) = run_turn_capture(&state, &mut worker, prompt, false)
                .await
                .map_err(|error| error.to_string())?;
            Ok(text)
        })
    }
}

/// Hand due schedules to the job system (the external-launcher form): each
/// due schedule becomes a worker job, exactly like `/jobs spawn`. Scheduled
/// work never runs with write access — a prompt that needs writes should be
/// started deliberately, not by a timer.
///
/// The spawner is injected (`name`, `prompt` → job id) so the REPL and the
/// TUI (KI-005 tick arm) share one drain while each owns its runner context;
/// tests inject a stub and never build a real API client. Returns the human
/// notices — the caller decides where they surface (REPL: stdout; TUI:
/// section transcript).
pub(crate) fn drain_due_schedules(
    schedules: &runtime::ScheduleStore,
    links: &mut std::collections::HashMap<u64, (u64, u64, bool)>,
    spawn: &mut dyn FnMut(&str, &str) -> Result<u64, runtime::SpawnError>,
    reason: runtime::DueReason,
) -> Vec<String> {
    let now = runtime::epoch_ms();
    let due = schedules.run_due(now, reason);
    let mut notices = Vec::new();
    for schedule in due {
        match spawn(&schedule.name, &schedule.prompt) {
            Ok(job_id) => {
                schedules.record_launched(schedule.id, now, reason);
                links.insert(job_id, (schedule.id, now, schedule.quiet));
                notices.push(format!(
                    "schedule `{}` (#{}{}) fired as job #{job_id}",
                    schedule.name,
                    schedule.id,
                    if schedule.quiet { ", quiet" } else { "" }
                ));
            }
            Err(runtime::SpawnError::Saturated) => {
                schedules.record_spawn_refused(schedule.id, "job backlog full");
                notices.push(format!(
                    "schedule `{}` due but the job backlog is full; it retries after its period",
                    schedule.name
                ));
            }
        }
    }
    notices
}

/// Close schedule history for schedule-launched jobs that reached a terminal
/// state — "结果文件落盘 ≠ 退出证明" applies here too: the ledger records
/// the job's actual terminal status, not the runner's optimism.
pub(crate) fn reconcile_schedule_links(
    schedules: &runtime::ScheduleStore,
    jobs: &runtime::JobRegistry,
    links: &mut std::collections::HashMap<u64, (u64, u64, bool)>,
) {
    if links.is_empty() {
        return;
    }
    let records = jobs.list();
    let now = runtime::epoch_ms();
    links.retain(|job_id, (schedule_id, started_ms, _quiet)| {
        match records.iter().find(|record| record.id == *job_id) {
            Some(record) if record.status.is_terminal() => {
                let outcome = match record.status {
                    runtime::JobStatus::Complete => runtime::RunOutcome::Complete,
                    runtime::JobStatus::Failed => runtime::RunOutcome::Failed {
                        error: String::from("worker errored - see /jobs log"),
                    },
                    _ => runtime::RunOutcome::Failed {
                        error: String::from("job stopped (user stop or wall-clock timeout)"),
                    },
                };
                schedules.record_finished(*schedule_id, *started_ms, outcome, now);
                false
            }
            _ => true,
        }
    });
}

/// Save the live session on the way out and print the exact command to resume
/// this section later, so `/exit` leaves a clear path back to the conversation.
async fn exit_with_resume_hint(state: &SessionShared, runtime: &AgentRuntime) {
    match save_session_async(state, runtime.session()).await {
        Ok(path) => {
            println!("session saved -> {}", path.display());
            println!("to resume this section: hf --resume=\"{}\"", path.display());
            // §41: the day file closes with the session's exit line; the
            // hook bus fires at the same burying point.
            let cwd = std::env::current_dir().unwrap_or_default();
            let settings = crate::journal::settings_for(&cwd);
            crate::journal::append_event(&settings, "session exited (saved)");
            crate::hooks::HookBus::for_cwd(&cwd).session_ended(true, &cwd);
        }
        Err(error) => {
            println!("failed to save session: {error}");
            let cwd = std::env::current_dir().unwrap_or_default();
            let settings = crate::journal::settings_for(&cwd);
            crate::journal::append_event(&settings, "session exited (save failed)");
            crate::hooks::HookBus::for_cwd(&cwd).session_ended(false, &cwd);
        }
    }
}

/// Cap on session ordinals offered to `/open ` completion: enough to be useful
/// without scanning an unbounded list into the dropdown every turn.
const SESSION_COMPLETION_MAX: usize = 20;

/// Build this turn's completion universe for the editor: the active provider's
/// catalog models (label = id, detail = context window + provenance), the
/// permission modes, recent session ordinals for `/open`, and the live
/// model/mode so the dropdown can tag the current value. Kept out of `run_repl`
/// so that function stays within its length budget, and rebuilt each turn so a
/// hot-reloaded catalog or a just-saved session shows up at once.
fn build_completion_context(
    selection: &ProviderSelection,
    catalog: &ProviderCatalog,
    mode: &str,
    web: u8,
) -> editor::CompletionContext {
    let models = match selection {
        ProviderSelection::Profile(profile) => catalog
            .provider_by_host(&profile.base_url)
            .map(|entry| {
                entry
                    .models
                    .iter()
                    .map(|model| editor::CompletionItem::new(model.id.clone(), model_detail(model)))
                    .collect()
            })
            .unwrap_or_default(),
        // The legacy env-Anthropic path has no catalog entry to draw from.
        ProviderSelection::Env { .. } => Vec::new(),
    };
    let modes = KNOWN_PERMISSION_MODES
        .iter()
        .map(|mode| editor::CompletionItem::new(*mode, ""))
        .collect();
    let sessions = list_sessions()
        .iter()
        .take(SESSION_COMPLETION_MAX)
        .enumerate()
        .map(|(index, path)| {
            let detail = path
                .file_stem()
                .map_or_else(String::new, |stem| stem.to_string_lossy().into_owned());
            editor::CompletionItem::new((index + 1).to_string(), detail)
        })
        .collect();
    let effort = match selection {
        ProviderSelection::Profile(profile) => profile.reasoning_effort.clone(),
        ProviderSelection::Env { .. } => None,
    };
    // `/provider` pools: switchable names (builtins + any config.toml
    // transport) and, per name, that provider's catalog models keyed through
    // its resolved base_url. Mirrors `resolve_spec` precedence — config
    // base_url overrides a builtin endpoint of the same shape.
    let settings = load_merged_settings(&cwd_dir(), &home_dir());
    let mut providers: Vec<(String, String)> = provider::builtin_provider_names()
        .iter()
        .map(|name| ((*name).to_string(), "builtin".to_string()))
        .collect();
    if settings.base_url.is_some() || settings.api_key_env.is_some() || settings.api_key.is_some() {
        let custom = settings
            .name
            .clone()
            .unwrap_or_else(|| "custom".to_string());
        if !providers.iter().any(|(name, _)| *name == custom) {
            providers.push((custom, "config.toml".to_string()));
        }
    }
    let provider_models = providers
        .iter()
        .map(|(name, _)| {
            let models = builtin_base_url(name)
                .map(str::to_string)
                .or_else(|| settings.base_url.clone())
                .and_then(|base_url| catalog.provider_by_host(&base_url))
                .map(|entry| {
                    entry
                        .models
                        .iter()
                        .map(|model| {
                            editor::CompletionItem::new(model.id.clone(), model_detail(model))
                        })
                        .collect()
                })
                .unwrap_or_default();
            (name.clone(), models)
        })
        .collect();
    let current_provider = match selection {
        ProviderSelection::Env { .. } => Some("anthropic".to_string()),
        ProviderSelection::Profile(profile) => Some(
            catalog
                .provider_key_by_host(&profile.base_url)
                .unwrap_or_else(|| "custom".to_string()),
        ),
    };
    // C-1 status line: model · mode · web · effort. Segments the session has
    // no opinion on (no effort configured) drop out rather than show `none`.
    let web_label = crate::tool_exec::WebAccess::from_u8(web)
        .label()
        .to_string();
    let mut segments = vec![
        selection.model().to_string(),
        mode.to_string(),
        format!("web:{web_label}"),
    ];
    if let Some(effort) = effort {
        segments.push(format!("effort:{effort}"));
    }
    editor::CompletionContext {
        models,
        modes,
        sessions,
        providers: providers
            .into_iter()
            .map(|(name, detail)| editor::CompletionItem::new(name, detail))
            .collect(),
        provider_models,
        current_model: Some(selection.model().to_string()),
        current_mode: Some(mode.to_string()),
        current_provider,
        status_line: Some(segments.join(" · ")),
    }
}

/// The muted detail column for a catalog model: a humanized context window plus
/// its provenance, e.g. `1M ctx · seed`, or just `discovered` when unknown.
fn model_detail(model: &CatalogModel) -> String {
    match model.context_window {
        Some(tokens) => format!(
            "{} ctx · {}",
            humanize_tokens(tokens),
            model.source.as_str()
        ),
        None => model.source.as_str().to_string(),
    }
}

/// Render a token count compactly: exact millions as `NM`, thousands as `NK`,
/// otherwise the raw number. Only for the completion detail column.
pub(crate) fn humanize_tokens(tokens: u64) -> String {
    const M: u64 = 1_000_000;
    const K: u64 = 1_000;
    if tokens >= M && tokens.is_multiple_of(M) {
        format!("{}M", tokens / M)
    } else if tokens >= K {
        format!("{}K", tokens / K)
    } else {
        tokens.to_string()
    }
}

/// USD-per-Mtok (in, out, optional cache-read, optional cache-write) for the
/// active model, looked up in the catalog by host match for profile
/// selections. Both base prices must be set for a cost segment to display
/// (half a price would imply the other side is free); the cache sides stay
/// optional and fall back to the input price in the estimate. The
/// env-Anthropic path has no catalog key, so it never shows cost.
pub(crate) fn active_model_price(
    selection: &ProviderSelection,
    catalog: &ProviderCatalog,
) -> Option<(f64, f64, Option<f64>, Option<f64>)> {
    let provider = match selection {
        ProviderSelection::Profile(profile) => catalog.provider_by_host(&profile.base_url)?,
        ProviderSelection::Env { .. } => return None,
    };
    let model = provider
        .models
        .iter()
        .find(|model| model.id == selection.model())?;
    Some((
        model.price_in?,
        model.price_out?,
        model.price_cache_read,
        model.price_cache_write,
    ))
}

/// Permission modes exposed to `/mode`, ordered from most to least restrictive.
const KNOWN_PERMISSION_MODES: &[&str] = &[
    "read-only",
    "workspace-write",
    "full",
    "plan",
    "spec",
    "loop",
];

/// Re-read config from disk and rebuild the runtime in place, preserving the
/// live conversation and permission mode. Used for between-turn hot reload.
fn reload_config(
    state: &SessionShared,
    cwd: &Path,
    selection: &mut ProviderSelection,
    runtime: &mut AgentRuntime,
    mode: &str,
) {
    match load_provider_selection(cwd, &home_dir(), None, None) {
        Ok(next) => match build_runtime(state, runtime.session().clone(), next.clone(), true, mode)
        {
            Ok(rebuilt) => {
                *runtime = rebuilt;
                *selection = next;
                // Hand-edited configs can pin a stale endpoint (see
                // `warn_endpoint_residue`); hot-reload must surface it too.
                warn_endpoint_residue(
                    selection,
                    provider::load_merged_settings(cwd, &home_dir())
                        .name
                        .as_deref(),
                );
                // The usage line's price mirror follows the swap: a config-edited
                // model change must not keep showing the old cost segment.
                set_display_price(
                    state,
                    active_model_price(selection, &load_catalog(&home_dir())),
                );
                // The proxy resolution is process-global; re-init it so an
                // edited `[proxy]` table takes effect without a restart.
                proxy::init_global(load_merged_settings(cwd, &home_dir()).proxy.as_ref());
                println!("config reloaded (model={})", selection.model());
            }
            Err(error) => println!("config changed but reload failed: {error}"),
        },
        Err(error) => println!("config changed but is not usable: {error}"),
    }
}

/// Context window (tokens) from `HEARTFLOW_AUTO_COMPACT_TOKENS`, interpreted as
/// the model's window. Returns `None` when unset, unparsable or zero, so a
/// `config.toml` `[provider] context_window` can supply the value instead.
fn env_context_window() -> Option<usize> {
    env::var("HEARTFLOW_AUTO_COMPACT_TOKENS")
        .ok()
        .and_then(|raw| raw.trim().parse::<usize>().ok())
        .filter(|n| *n > 0)
}

/// Resolve the compaction window by precedence: the env var beats the resolved
/// provider profile's `context_window`; 0 disables window-based compaction.
fn resolve_context_window(selection: &ProviderSelection) -> usize {
    let from_profile = || match selection {
        ProviderSelection::Env { .. } => None,
        ProviderSelection::Profile(profile) => profile
            .context_window
            .map(|n| usize::try_from(n).unwrap_or(usize::MAX)),
    };
    env_context_window().or_else(from_profile).unwrap_or(0)
}

/// Per-turn step budget (KI-015) from `HEARTFLOW_MAX_ITERATIONS`: an
/// operator's override for one session. Unset, unparsable or zero means "not
/// speaking", so `[turn] max_iterations` in config.toml supplies the value.
fn env_max_iterations() -> Option<usize> {
    env::var("HEARTFLOW_MAX_ITERATIONS")
        .ok()
        .and_then(|raw| raw.trim().parse::<usize>().ok())
        .filter(|n| *n > 0)
}

/// Resolve the per-turn step budget: the env var beats `[turn] max_iterations`,
/// with the same precedence as `HEARTFLOW_AUTO_COMPACT_TOKENS` and for the
/// same reason (a per-session operator override). `None` leaves the runtime's
/// own default in place.
fn resolve_max_iterations(settings: &ProviderSettings) -> Option<usize> {
    env_max_iterations().or_else(|| {
        settings
            .turn
            .max_iterations
            .map(|n| usize::try_from(n).unwrap_or(usize::MAX))
    })
}

/// Prompt reach scopes (§42 P0): map the `[workspace]` table's string values
/// onto the runtime enums. Absent or default values keep today's behaviour
/// (whole-repo git snapshot, ancestor instruction chain) — the feature ships
/// inert until a workspace opts in.
fn workspace_scope_params(settings: &ProviderSettings) -> WorkspaceScopeParams {
    let instruction = match settings.workspace.instruction_scope() {
        "cwd" => InstructionScope::Cwd,
        _ => InstructionScope::GitRoot,
    };
    WorkspaceScopeParams {
        instruction,
        git_status_subtree: settings.workspace.git_status_scope() == "cwd_subtree",
    }
}

/// Read the merged `[workspace]` table (user + project layers) for `cwd`.
fn resolve_workspace_scope(cwd: &Path) -> WorkspaceScopeParams {
    workspace_scope_params(&load_merged_settings(cwd, &home_dir()))
}

/// Provider-keyed compaction tuning: how many recent messages stay verbatim
/// and how deep the verbatim tool-result replay tail reaches. Anthropic keeps
/// a longer verbatim prefix because its prompt cache is billed on an exact
/// message prefix — collapsing fewer recent turns maximises cache hits — while
/// the stateless OpenAI/DeepSeek dialects keep a shorter window at no cache cost
/// (mirrors the per-provider compaction handlers in mature agent runtimes).
#[must_use]
fn compaction_profile(protocol: Option<ProviderProtocol>) -> (usize, usize) {
    match protocol {
        Some(ProviderProtocol::Anthropic) => (8, 16),
        Some(ProviderProtocol::OpenAi | ProviderProtocol::OpenAiResponses) | None => (6, 12),
    }
}

/// Soft-trigger policy override (D4.1): `ds4` selects the late ds4-style gate
/// (85% of window or <= min(8192, window/4) free), anything else keeps the
/// shipped half-window gate. Window regime only.
fn env_soft_trigger() -> Option<runtime::SoftTrigger> {
    match env::var("HEARTFLOW_COMPACT_TRIGGER")
        .ok()?
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "ds4" => Some(runtime::SoftTrigger::Ds4),
        "half-window" => Some(runtime::SoftTrigger::HalfWindow),
        _ => None,
    }
}

/// Token ceiling for the preserved tail (D4.3). Unset or 0 keeps the current
/// count-only cut.
fn env_tail_budget() -> Option<usize> {
    env::var("HEARTFLOW_COMPACT_TAIL_BUDGET")
        .ok()
        .and_then(|raw| raw.trim().parse::<usize>().ok())
}

/// R4 (roadmap §16): default preserved-tail token budget in window mode.
/// `min(32k, window/8)` — big enough to shield the last few turns from a
/// giant tool dump, small enough that the preserved region can never crowd
/// out the summary itself (maki's ≤50%-of-window self-destruction guard).
const TAIL_BUDGET_DEFAULT: usize = 32_000;

/// Effective preserved-tail budget. R4 default flip: when a context window is
/// configured, the tail budget is on by default (was opt-in via env only);
/// an explicit env value always wins — including `0` to force the old
/// count-only cut.
#[must_use]
fn effective_tail_budget(window: usize, env: Option<usize>) -> usize {
    match env {
        Some(value) => value,
        None if window > 0 => TAIL_BUDGET_DEFAULT.min(window / 8),
        None => 0,
    }
}

/// Hard trigger (D4.2): `1`/`true`/`on` arms the context-overflow recovery —
/// a provider rejection for exceeding the window compacts once and retries
/// the request exactly once. Anything else keeps the shipped behavior.
fn env_hard_trigger() -> Option<bool> {
    match env::var("HEARTFLOW_COMPACT_HARD_TRIGGER")
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "1" | "true" | "on" => Some(true),
        "0" | "false" | "off" => Some(false),
        _ => None,
    }
}

/// Effective hard-trigger state. R4 default flip: armed by default once a
/// window is configured (the overflow-compact-retry path is the difference
/// between a recoverable spike and a dead turn); env can force either side.
#[must_use]
fn effective_hard_trigger(window: usize, env: Option<bool>) -> bool {
    env.unwrap_or(window > 0)
}

/// Continuation-summary source (D4.5): `model` asks the provider to summarize
/// the dropped region before compaction (degrading to the deterministic
/// summary if that side call fails); anything else keeps the deterministic
/// truncation summary.
fn env_summary_mode() -> runtime::SummaryMode {
    match env::var("HEARTFLOW_COMPACT_SUMMARY")
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "model" | "llm" => runtime::SummaryMode::Model,
        _ => runtime::SummaryMode::Deterministic,
    }
}

/// The shared compaction policy for one provider: `preserve_recent_messages`
/// recent turns are kept verbatim, and the trigger is half of
/// `context_window_tokens` (a zero window falls back to the absolute
/// threshold). The window comes from the resolved profile (env override wins);
/// the preserve/replay counts come from the provider's compaction profile.
/// R4 (roadmap §16): in window mode the tail token ceiling and the hard
/// overflow trigger are armed by default; env overrides both (see
/// `effective_tail_budget` / `effective_hard_trigger`).
fn compaction_config(selection: &ProviderSelection) -> CompactionConfig {
    let context_window = resolve_context_window(selection);
    let protocol = match selection {
        ProviderSelection::Env { .. } => None,
        ProviderSelection::Profile(profile) => Some(profile.protocol),
    };
    let (preserve_recent_messages, default_replay_tail) = compaction_profile(protocol);
    let replay_verbatim_tail = env::var("HEARTFLOW_REPLAY_VERBATIM_TAIL")
        .ok()
        .and_then(|raw| raw.trim().parse::<usize>().ok())
        // 0 would stub even the tool result the model just produced; treat it as
        // unset and keep the provider default.
        .filter(|n| *n > 0)
        .unwrap_or(default_replay_tail);
    CompactionConfig {
        preserve_recent_messages,
        context_window_tokens: context_window,
        replay_verbatim_tail,
        soft_trigger: env_soft_trigger().unwrap_or(runtime::SoftTrigger::HalfWindow),
        // R4 defaults: window mode arms the tail budget and the hard trigger
        // (env overrides still win; see `effective_tail_budget` /
        // `effective_hard_trigger`).
        tail_budget_tokens: effective_tail_budget(context_window, env_tail_budget()),
        hard_trigger: effective_hard_trigger(context_window, env_hard_trigger()),
        summary_mode: env_summary_mode(),
        ..CompactionConfig::default()
    }
}

/// After-turn safety net for the in-turn window pre-compaction wired in
/// `build_runtime`. A turn's final streamed message can push the session past
/// half the window after the last in-loop check, so re-evaluate once the turn
/// ends. Reuses the runtime's own policy so the window and preserve count stay
/// identical to the in-turn check.
fn maybe_auto_compact(state: &SessionShared, runtime: &mut AgentRuntime) {
    let config = runtime.compaction();
    if config.context_window_tokens == 0 {
        return;
    }
    if runtime.should_compact(config) {
        let result = runtime.compact(config);
        // The dropped region now lives only in the runtime buffer; archive it
        // before the next snapshot save replaces the transcript.
        archive_pending(state, runtime);
        note_mirror_rewrite(state);
        println!(
            "auto-compacted {} older messages into a summary (context pressure).",
            result.removed_message_count
        );
    }
}

#[cfg(test)]
mod mode_segment_tests {
    use super::mode_prompt_segment;

    #[test]
    fn mode_segments_cover_the_three_contract_modes_and_skip_the_default() {
        assert!(mode_prompt_segment("plan")
            .expect("plan")
            .contains(".heartflow/plans/"));
        assert!(mode_prompt_segment("plan")
            .expect("plan")
            .contains("token-frugal"));
        assert!(mode_prompt_segment("spec")
            .expect("spec")
            .contains(".heartflow/specs/"));
        assert!(mode_prompt_segment("spec")
            .expect("spec")
            .contains("Do NOT implement"));
        assert!(mode_prompt_segment("loop")
            .expect("loop")
            .contains("full permissions"));
        assert_eq!(mode_prompt_segment("workspace-write"), None);
        // ACP modes (§20) carry their own contracts: read-only forbids writes,
        // full warns about destructive steps. workspace-write, the default,
        // stays contract-free.
        assert!(mode_prompt_segment("read-only")
            .expect("read-only")
            .contains("refused by the permission layer"));
        assert!(mode_prompt_segment("full")
            .expect("full")
            .contains("unrestricted permissions"));
        assert_eq!(mode_prompt_segment(""), None);
    }
}

pub(crate) fn mode_prompt_segment(mode: &str) -> Option<&'static str> {
    match mode {
        "plan" => Some(
            "You are in plan mode: read and research freely (web search included), but the only writable location is .heartflow/plans/ as Markdown. Be token-frugal: answer directly, avoid reading large files end-to-end, outline rather than implement, and never modify existing files.",
        ),
        "spec" => Some(
            "You are in spec mode: research the topic with web search first, then write a self-consistent, minimal design spec as Markdown under .heartflow/specs/ plus a task list via todo_write. Do NOT implement anything - implementation happens only after the spec is approved. When the spec is complete, stop and present it.",
        ),
        "loop" => Some(
            "You are in loop mode: you hold full permissions and drive autonomously. Work toward the mission in large verified steps, consult the task ledger, persist durable findings to memory, avoid repeating known pitfalls, and keep going until the mission completes or you are genuinely blocked - then say exactly what is blocked and why.",
        ),
        // ACP session modes ride the same contract mechanism (§20): the
        // client picks the mode, this segment tells the model what it means.
        "read-only" => Some(
            "You are in read-only mode: read and research freely (web search included), but every action that writes, executes, or modifies is refused by the permission layer - plan and advise, do not edit.",
        ),
        "full" => Some(
            "You are in full-access mode: you hold unrestricted permissions for writes and command execution. Verify before destructive actions, and prefer a reversible step over an irreversible one.",
        ),
        _ => None,
    }
}

/// Render a tool result, folding outputs longer than `fold_lines` to a head
/// preview. The full text is stashed in the session state and reachable via
/// `/expand <id>`; short results render whole.
pub(crate) fn fold_tool_output(
    state: &SessionShared,
    name: &str,
    output: &str,
    fold_lines: usize,
) -> String {
    let lines: Vec<&str> = output.lines().collect();
    if lines.len() <= fold_lines {
        return format!("### Tool `{name}`\n\n```text\n{output}\n```\n");
    }
    let id = match state.lock() {
        Ok(mut guard) => {
            guard.expandable.push(output.to_string());
            guard.expandable.len()
        }
        // Poisoned state: render the whole output rather than lose it.
        Err(_) => return format!("### Tool `{name}`\n\n```text\n{output}\n```\n"),
    };
    let head = lines[..fold_lines].join("\n");
    format!(
        "### Tool `{name}`\n\n```text\n{head}\n```\n\n_\u{2026} {} more lines folded \u{2014} run `/expand {id}` to show._\n",
        lines.len() - fold_lines
    )
}

/// Compose the final prompt from a CLI instruction and piped stdin, Unix-style:
/// instruction + stdin data become "instruction\n\n<data>"; stdin alone is used
/// verbatim; an instruction with no stdin is unchanged.
fn compose_prompt(instruction: &str, stdin_data: Option<&str>) -> String {
    let instr = instruction.trim();
    let data = stdin_data.map(str::trim).filter(|s| !s.is_empty());
    match (instr.is_empty(), data) {
        (false, Some(d)) => format!("{instr}\n\n{d}"),
        (false, None) => instr.to_string(),
        (true, Some(d)) => d.to_string(),
        (true, None) => String::new(),
    }
}

/// Read all of stdin when it is piped/redirected (not an interactive terminal).
/// Returns `None` for a TTY or empty input, so interactive runs never block.
fn read_piped_stdin() -> Option<String> {
    if io::stdin().is_terminal() {
        return None;
    }
    let mut buffer = String::new();
    match io::stdin().read_to_string(&mut buffer) {
        Ok(_) if !buffer.trim().is_empty() => Some(buffer),
        _ => None,
    }
}

/// Paths named by `@mention` in one line. A bare mention runs to the next space;
/// a quoted one (`@"my shot.png"`) may contain spaces, which paths routinely do.
/// Only a mention starting at a word boundary counts, so `mail@example.com` is
/// left alone.
fn mention_paths(text: &str) -> Vec<&str> {
    let mut paths = Vec::new();
    for (index, _) in text.match_indices('@') {
        if text[..index]
            .chars()
            .next_back()
            .is_some_and(|ch| !ch.is_whitespace())
        {
            continue;
        }
        let rest = &text[index + 1..];
        let candidate = match rest.strip_prefix('"') {
            Some(quoted) => match quoted.find('"') {
                Some(end) => &quoted[..end],
                None => continue,
            },
            None => &rest[..rest.find(char::is_whitespace).unwrap_or(rest.len())],
        };
        let path = candidate
            .trim_matches('\'')
            .trim_end_matches([',', '.', ';', ':', ')', ']', '}']);
        if !path.is_empty() {
            paths.push(path);
        }
    }
    paths
}

/// Turn the typed line into content blocks, promoting every `@path` that names
/// a supported image into an attachment. The text is kept verbatim so the model
/// can still tell which file each image came from; an unreadable attachment is
/// reported and skipped instead of failing the turn.
pub(crate) fn expand_attachments(text: &str) -> Vec<ContentBlock> {
    let mut blocks = vec![ContentBlock::Text {
        text: text.to_string(),
    }];
    let mut paths: Vec<&str> = Vec::new();
    for candidate in mention_paths(text) {
        if tools::attachment_media_type(candidate).is_none() || paths.contains(&candidate) {
            continue;
        }
        paths.push(candidate);
    }
    for path in paths {
        match tools::read_image_attachment(path) {
            Ok(block) => {
                println!("· attached {path}");
                blocks.push(block);
            }
            Err(error) => eprintln!("skipped {path}: {error}"),
        }
    }
    blocks
}

/// Drive one turn silently and return the final assistant text plus its usage.
/// Used by `--quiet`/`--json` and §1 workers so scripts receive only the
/// answer. The per-turn context projection (§26/§27) rides like on any other
/// host: armed before the turn, cleared after.
async fn run_turn_capture(
    state: &SessionShared,
    runtime: &mut AgentRuntime,
    input: &str,
    record_summary: bool,
) -> Result<(String, Option<TokenUsage>), Box<dyn std::error::Error>> {
    let cancel = CancellationToken::new();
    let mut sink = |_event: &AgentEvent| {};
    crate::turn::arm_turn_context(state, runtime, input, true);
    let turn_summary = match runtime
        .run_turn_with_blocks(expand_attachments(input), None, &mut sink, &cancel)
        .await
    {
        Ok(summary) => Some(summary),
        Err(error) => {
            crate::turn::disarm_turn_context(runtime);
            return Err(error.to_string().into());
        }
    };
    crate::turn::disarm_turn_context(runtime);
    // §26 P2: the `--json` one-shot host feeds the same summary ledger as
    // every other surface, so a later resume sees this work in "Recent work".
    // Nothing is printed — scripts receive only the answer. Workers skip the
    // ledger: their sessions are ephemeral and never saved, so a record would
    // linger in shared memory pointing at a transcript that does not exist.
    if record_summary {
        crate::turn::record_turn_summary(state, input, turn_summary.as_ref());
    }
    let session = runtime.session();
    let last_assistant = session
        .messages
        .iter()
        .rev()
        .find(|message| message.role == MessageRole::Assistant);
    let text = last_assistant
        .map(|message| {
            message
                .blocks
                .iter()
                .filter_map(|block| match block {
                    ContentBlock::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default();
    let usage = last_assistant.and_then(|message| message.usage);
    Ok((text, usage))
}

/// Serialize a captured turn to a stable JSON object for scripting.
fn turn_json(text: &str, usage: Option<&TokenUsage>, saved: Option<&Path>) -> String {
    let session_id = saved
        .and_then(|p| p.file_stem())
        .map(|s| s.to_string_lossy().into_owned());
    let value = serde_json::json!({
        "text": text,
        "usage": usage.map(|u| serde_json::json!({
            "input_tokens": u.input_tokens,
            "output_tokens": u.output_tokens,
            "cache_creation_input_tokens": u.cache_creation_input_tokens,
            "cache_read_input_tokens": u.cache_read_input_tokens,
            "total_tokens": u.total_tokens(),
        })),
        "session_id": session_id,
    });
    serde_json::to_string(&value).unwrap_or_else(|_| "{}".to_string())
}

/// Non-interactive history search over the store; `--json` emits an array.
fn run_search(query: &str, limit: i64, json: bool) -> Result<(), Box<dyn std::error::Error>> {
    let path = store_path();
    if !path.exists() {
        eprintln!("no conversation history yet (finish a turn or run /save to create it).");
        process::exit(1);
    }
    let hits = Store::open_read_only(&path)?.search(query, None, limit)?;
    if json {
        let array: Vec<serde_json::Value> = hits.iter().map(search_hit_json).collect();
        println!("{}", serde_json::to_string(&array)?);
    } else if hits.is_empty() {
        println!("no matches for {query:?}.");
    } else {
        for line in format_search_hits(&hits) {
            println!("{line}");
        }
    }
    Ok(())
}

fn search_hit_json(hit: &SearchHit) -> serde_json::Value {
    serde_json::json!({
        "session_id": hit.session_id,
        "seq": hit.seq,
        "role": role_str(hit.role),
        "snippet": hit.snippet,
        "method": match hit.method {
            SearchMethod::Fts => "fts",
            SearchMethod::Like => "like",
        },
    })
}

pub(crate) fn build_runtime(
    state: &SessionShared,
    session: Session,
    selection: ProviderSelection,
    interactive: bool,
    mode: &str,
) -> Result<AgentRuntime, Box<dyn std::error::Error>> {
    let cwd = env::current_dir()?;
    // Single-runtime paths own their MCP connections; the multi-section shell
    // connects once and shares one toolset via `build_runtime_with_mcp`.
    let mcp = Arc::new(connect_mcp_servers(&cwd, &home_dir()));
    build_runtime_with_mcp(state, session, selection, interactive, mode, mcp)
}

/// Assemble a runtime over an already-connected, shared MCP toolset. The
/// multi-section shell connects every server once and hands the same `Arc` to
/// each section, so N sections cost one set of MCP server processes rather than
/// N. `McpClient` serializes requests per connection (internal mutex), so the
/// shared handle stays correct even once sections run turns concurrently.
pub(crate) fn build_runtime_with_mcp(
    state: &SessionShared,
    session: Session,
    selection: ProviderSelection,
    interactive: bool,
    mode: &str,
    mcp: Arc<McpToolset>,
) -> Result<AgentRuntime, Box<dyn std::error::Error>> {
    let cwd = env::current_dir()?;
    let (os_name, os_version) = os_platform();
    let workspace = resolve_workspace_scope(&cwd);
    let system_prompt = load_system_prompt(
        cwd.clone(),
        home_dir(),
        current_date(),
        os_name,
        os_version,
        workspace,
    )?;
    // §42 observability: capture what this build just injected (instruction
    // files with source paths, rules, skills, memory layers, git snapshot
    // scope) for the startup line and `/status`. Same discovery under the
    // same scope, computed right after the prompt itself, so presentation
    // matches injection; a failure degrades to no presentation, never a
    // failed startup.
    lock_state(state).workspace_brief = workspace_context_brief(&cwd, home_dir(), workspace).ok();
    // §27 P2/P3: arm the deferred-tool predicate on the shared state so the
    // reminder controller knows discovery is active. Computed from the same
    // threshold `specs()` uses, so the reminder can never contradict the
    // advertised toolset.
    {
        let count = mcp.tool_count();
        lock_state(state).deferred_tools_active = count > MCP_DEFERRED_THRESHOLD;
    }
    let compaction = compaction_config(&selection);
    // Remember the concrete credential values so redaction can scrub them from
    // disk even when they match no structural secret pattern.
    match &selection {
        ProviderSelection::Env { .. } => {
            if let Ok(key) = env::var("ANTHROPIC_API_KEY") {
                register_secret(state, &key);
            }
        }
        ProviderSelection::Profile(profile) => {
            register_secret(state, &profile.api_key);
            if let Some(token) = &profile.auth_token {
                register_secret(state, token);
            }
        }
    }
    // The image tool has its own key that never appears in provider config;
    // register it too or an error echo carrying it survives redaction.
    if let Ok(key) = env::var("HEARTFLOW_IMAGE_API_KEY") {
        register_secret(state, &key);
    }
    // D2 (security.dev.md §五): job persistence (`events.jsonl`,
    // `status.json`) sits outside the save-path redaction boundary — feed it
    // the same literal set so worker output reaching disk is scrubbed too.
    runtime::set_job_redaction_secrets(registered_secrets(state));
    // A malformed `HEARTFLOW_CASSETTE` is fatal before any turn runs: silently
    // recording nothing would be worse than a clear startup error.
    // §26 P1: label before the transport match — the match moves `selection`.
    let snapshot_provider = selection_label(&selection);
    let client = match CassetteMode::from_env()? {
        // Replay deliberately does not build a transport. That is what makes a
        // recorded session runnable offline — no endpoint, and no key to exist.
        Some(CassetteMode::Replay(path)) => CassetteClient::replay(path),
        cassette => {
            let live = match selection {
                ProviderSelection::Env { model } => {
                    TransportClient::Anthropic(AnthropicStreamClient::from_env(model, true)?)
                }
                ProviderSelection::Profile(profile) => {
                    TransportClient::from_profile(&profile, true)
                }
            };
            CassetteClient::live(live, cassette.unwrap_or(CassetteMode::Off))
        }
    };
    let mcp_read_only = mcp.read_only_tool_names();
    let questioner: Option<Arc<dyn UserQuestioner>> =
        interactive.then(|| Arc::new(InteractiveQuestioner) as Arc<dyn UserQuestioner>);
    // Every runtime rebuild shares one journal (one open segment file); the
    // base is the current transcript length the segment extends.
    let journal = ensure_journal(state, session.messages.len());
    // §26 P1: the ledger is shared with `SessionState`, so the save path can
    // stamp its projection into snapshots; a restored session's projection is
    // replayed into the live ledger here, on every rebuild (idempotent — the
    // projection equals the ledger unless a resume just replaced it).
    let todo = {
        let mut guard = lock_state(state);
        if let Some(tasks) = &session.tasks {
            guard.todo.restore_state(tasks.clone());
        }
        // §26 P2: replay the persisted summaries into the shared state on
        // every rebuild (idempotent, like the ledger); the restore path is
        // the only way a resumed session sees prior work in a fresh context.
        if let Some(summaries) = &session.turn_summaries {
            guard.turn_summaries = summaries.clone();
        }
        guard.selection = Some(snapshot_provider);
        Arc::clone(&guard.todo)
    };
    // Hoisted to its own statement on purpose: the state lock may never be
    // held across the executor construction below (AgentToolExecutor::new
    // locks the same state for the shared read ledger; the debug tripwire
    // turns a nested lock into a loud panic instead of a silent hang).
    let web_access = std::sync::Arc::clone(&lock_state(state).web_access);
    // §41: the lifecycle hook bus comes from the merged config layers; an
    // unconfigured workspace installs no rules, and the empty bus spawns
    // nothing. Rebuilt on every runtime build, so a hot-reloaded [hooks]
    // table takes effect then.
    let hooks = std::sync::Arc::new(crate::hooks::HookBus::for_cwd(&cwd));
    let runtime = ConversationRuntime::new(
        session,
        client,
        AgentToolExecutor::new(mcp, questioner, web_access, todo, hooks, state.clone()),
        permission_policy_for_mode(mode, &mcp_read_only),
        system_prompt,
    )
    .with_compaction(compaction)
    .with_journal(journal);
    // KI-015: every host gets the same step budget, since every host builds
    // its runtime here.
    let runtime =
        match resolve_max_iterations(&provider::config::load_merged_settings(&cwd, &home_dir())) {
            Some(max) => runtime.with_max_iterations(max),
            None => runtime,
        };
    Ok(runtime)
}

/// The `(provider, model)` metadata a snapshot carries (§26 P1): the env
/// selection reports as `env`; a profile reports its protocol plus the masked
/// credential source (`/model`'s identity contract — the source is named,
/// never the value), which is the closest snapshot-safe provider identity.
fn selection_label(selection: &ProviderSelection) -> (String, String) {
    let model = selection.model().to_string();
    let provider = match selection {
        ProviderSelection::Env { .. } => "env".to_string(),
        ProviderSelection::Profile(profile) => {
            format!(
                "{} ({})",
                protocol_label(profile.protocol),
                profile.credential_source.describe()
            )
        }
    };
    (provider, model)
}

/// Lowercase wire name of a protocol, for compact identity lines.
fn protocol_label(protocol: provider::ProviderProtocol) -> &'static str {
    match protocol {
        provider::ProviderProtocol::Anthropic => "anthropic",
        provider::ProviderProtocol::OpenAi => "openai",
        provider::ProviderProtocol::OpenAiResponses => "openai-responses",
    }
}

#[cfg(test)]
mod tests {
    use super::{
        compose_prompt, current_date, expand_attachments, human_bytes, mention_paths,
        resolve_max_iterations, resume_cwd_decision, workspace_brief_details,
        workspace_brief_summary, write_agents_skeleton, Action, Cli, ResumeCwdChoice,
    };
    use clap::Parser;
    use provider::ProviderSettings;
    use runtime::{InstructionFileBrief, InstructionProjection, TurnStop, WorkspaceContextBrief};
    use std::path::{Path, PathBuf};

    /// KI-015: `[turn] max_iterations` reaches the runtime, and an untouched
    /// config leaves the runtime's own default alone.
    #[test]
    fn step_budget_comes_from_the_turn_table() {
        let mut settings = ProviderSettings::default();
        if std::env::var("HEARTFLOW_MAX_ITERATIONS").is_err() {
            assert_eq!(
                resolve_max_iterations(&settings),
                None,
                "an untouched config keeps the built-in default"
            );
        }
        settings.turn.max_iterations = Some(128);
        if std::env::var("HEARTFLOW_MAX_ITERATIONS").is_err() {
            assert_eq!(resolve_max_iterations(&settings), Some(128));
        }
    }

    /// KI-015: the notice says what happened and how to go on.
    #[test]
    fn budget_stop_notice_names_the_way_forward() {
        assert_eq!(crate::turn::budget_stop_notice(TurnStop::Completed), None);
        let notice = crate::turn::budget_stop_notice(TurnStop::StepBudget { max: 64 })
            .expect("a step budget stop is announced");
        assert!(
            notice.contains("64/64")
                && notice.contains("continue")
                && notice.contains("max_iterations"),
            "{notice}"
        );
        let notice = crate::turn::budget_stop_notice(TurnStop::TokenBudget { budget: 5_000 })
            .expect("a token budget stop is announced");
        assert!(notice.contains("5000 tokens"), "{notice}");
    }

    /// §42 observability fixture: one cwd-relative inline file, one ancestor
    /// index file, a user rule, every layer present, default scopes.
    fn brief_fixture() -> WorkspaceContextBrief {
        WorkspaceContextBrief {
            cwd: PathBuf::from("/repo"),
            instruction_files: vec![
                InstructionFileBrief {
                    path: PathBuf::from("/repo/AGENTS.md"),
                    bytes: 4300,
                    projection: InstructionProjection::Inline,
                },
                InstructionFileBrief {
                    path: PathBuf::from("/elsewhere/AGENTS.md"),
                    bytes: 12 * 1024,
                    projection: InstructionProjection::Index { sections: 14 },
                },
            ],
            rules: vec![PathBuf::from("/home/u/.agent/rules/style.md")],
            skill_count: 12,
            memory_user: true,
            memory_project: true,
            git_snapshot: true,
            git_status_subtree: false,
            instruction_cwd: false,
        }
    }

    #[test]
    fn workspace_brief_summary_reports_each_segment() {
        let line = workspace_brief_summary(&brief_fixture());
        assert!(
            line.starts_with("context injected: agents 2 · rules 1 · skills 12"),
            "{line}"
        );
        assert!(line.contains("memory user+project"), "{line}");
        assert!(line.contains("git repo"), "{line}");
        // Default scopes stay silent (dock status-line convention).
        assert!(!line.contains("instruction=cwd"), "{line}");
    }

    #[test]
    fn workspace_brief_summary_marks_non_default_scope_and_absence() {
        let mut brief = brief_fixture();
        brief.instruction_files.clear();
        brief.rules.clear();
        brief.memory_user = false;
        brief.memory_project = false;
        brief.git_snapshot = false;
        brief.instruction_cwd = true;
        brief.git_status_subtree = true;
        let line = workspace_brief_summary(&brief);
        assert!(line.contains("agents 0 · rules 0"), "{line}");
        assert!(line.contains("memory none"), "{line}");
        // No snapshot attached: the scope it would have used stays out.
        assert!(line.contains("git none"), "{line}");
        assert!(!line.contains("git cwd-subtree"), "{line}");
        assert!(line.contains("instruction=cwd"), "{line}");
    }

    #[test]
    fn workspace_brief_details_render_paths_and_projection() {
        let brief = brief_fixture();
        let home = Path::new("/home/u");
        let lines = workspace_brief_details(&brief, home);
        assert_eq!(lines.len(), 3, "{lines:?}");
        // The cwd-relative file shows its relative path; the ancestor file
        // keeps the full path; the projection names match the injection.
        assert!(
            lines[0].starts_with("AGENTS.md — 4.2K, inline"),
            "{}",
            lines[0]
        );
        assert!(lines[1].contains("elsewhere"), "{}", lines[1]);
        assert!(
            lines[1].contains("12.0K, index (14 sections)"),
            "{}",
            lines[1]
        );
        // User rules abbreviate the home prefix (separator-agnostic assert).
        assert!(lines[2].starts_with("rules: ~"), "{}", lines[2]);
        assert!(lines[2].contains("style.md"), "{}", lines[2]);
    }

    #[test]
    fn human_bytes_stays_readable_across_scales() {
        assert_eq!(human_bytes(512), "512B");
        assert_eq!(human_bytes(4300), "4.2K");
        assert_eq!(human_bytes(3 * 1024 * 1024), "3.0M");
    }

    #[test]
    fn resume_cwd_decisions_cover_both_hosts() {
        let saved = PathBuf::from("/work/parser");
        let current = PathBuf::from("/work/web");
        // A one-shot run cannot ask: it keeps the current directory with a
        // loud warning, never a silent mix.
        assert_eq!(
            resume_cwd_decision(&saved, &current, false, None),
            Some(ResumeCwdChoice::Current)
        );
        // Interactive: bare Enter / `o` stays in the session's own project
        // (the conservative default — the transcript was written against it);
        // an explicit `c` adopts the current directory.
        assert_eq!(
            resume_cwd_decision(&saved, &current, true, None),
            Some(ResumeCwdChoice::Original)
        );
        for answer in ["", "  ", "o", "O", "original", "something else"] {
            assert_eq!(
                resume_cwd_decision(&saved, &current, true, Some(answer)),
                Some(ResumeCwdChoice::Original),
                "answer {answer:?} defaults to the original project"
            );
        }
        assert_eq!(
            resume_cwd_decision(&saved, &current, true, Some("c")),
            Some(ResumeCwdChoice::Current)
        );
        assert_eq!(
            resume_cwd_decision(&saved, &current, true, Some(" Current ")),
            Some(ResumeCwdChoice::Current)
        );
        // Matching directories (lexically here; canonicalization is the
        // same-directory helper's job) need no decision at all.
        assert_eq!(resume_cwd_decision(&saved, &saved, true, None), None);
    }

    fn action(args: &[&str]) -> Action {
        Cli::try_parse_from(args)
            .expect("args should parse")
            .into_action()
            .expect("action should build")
    }

    #[test]
    fn mirror_append_routing_tracks_transcript_growth() {
        use super::MirrorTracker;
        let tracker = |last_len: usize, force_full: bool| MirrorTracker {
            id: String::from("x"),
            last_len,
            force_full,
        };
        // Nothing mirrored yet: always full-write, never append onto an empty base.
        assert!(!tracker(0, true).can_append(5));
        assert!(!tracker(0, false).can_append(5), "no base to extend");
        // A grown transcript over a trustworthy base extends by append.
        assert!(tracker(5, false).can_append(6));
        // A shrink (compaction) invalidated the prefix: fall back to full rewrite.
        assert!(!tracker(5, false).can_append(3));
        // A forced rewrite (pin/task reset) must full-write even when it grew.
        assert!(
            !tracker(5, true).can_append(8),
            "forced rewrite wins over growth"
        );
    }

    #[test]
    fn anthropic_keeps_a_longer_verbatim_compaction_window() {
        use super::{compaction_profile, ProviderProtocol};
        let anthropic = compaction_profile(Some(ProviderProtocol::Anthropic));
        let openai = compaction_profile(Some(ProviderProtocol::OpenAi));
        let responses = compaction_profile(Some(ProviderProtocol::OpenAiResponses));
        let env = compaction_profile(None);
        assert!(
            anthropic.0 > openai.0 && anthropic.1 > openai.1,
            "anthropic preserves more recent + deeper replay tail"
        );
        // Stateless dialects and env mode share the shorter default profile.
        assert_eq!(openai, responses);
        assert_eq!(openai, env);
    }

    #[test]
    fn secret_registry_dedups_and_ignores_short_values() {
        use super::{new_session_state, register_secret, registered_secrets};
        let state = new_session_state();
        let before = registered_secrets(&state);
        // A <4-char value is ordinary text and must never be registered.
        register_secret(&state, "ab");
        assert_eq!(registered_secrets(&state).len(), before.len());
        // Repeated registration of the same credential collapses to one entry.
        register_secret(&state, "sk-supersecret-value-xyz");
        register_secret(&state, "sk-supersecret-value-xyz");
        let after = registered_secrets(&state);
        assert_eq!(
            after
                .iter()
                .filter(|value| *value == "sk-supersecret-value-xyz")
                .count(),
            1,
            "credential literals are de-duplicated"
        );
    }

    #[test]
    fn session_identity_adopts_a_transcript_and_rotates_to_a_new_id() {
        use super::{adopt_session_path, current_session_id, new_session_state, rotate_session_id};
        use std::path::Path;
        let state = new_session_state();
        // Adopting a transcript rebinds persistence to its file stem, so a
        // resumed conversation keeps writing the same file and history row.
        adopt_session_path(&state, Path::new("/x/sessions/123-45.json"));
        assert_eq!(current_session_id(&state), "123-45");
        // Rotating (after /clear) mints a fresh, non-empty, different id.
        let before = current_session_id(&state);
        rotate_session_id(&state);
        let after = current_session_id(&state);
        assert!(!after.is_empty(), "a fresh id is never empty");
        assert_ne!(before, after, "rotate must start a new conversation id");
    }

    #[test]
    fn session_topic_extracts_first_user_message_as_one_line() {
        use super::session_topic;
        use runtime::{ContentBlock, ConversationMessage, Session};
        use std::fs;
        let dir = std::env::temp_dir().join(format!("hf-topic-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");
        let mut session = Session::new();
        session.messages = vec![
            ConversationMessage::assistant(vec![ContentBlock::Text {
                text: "assistant preamble first".to_string(),
            }]),
            ConversationMessage::user_text("  fix the\n\tlogin  bug  "),
        ];
        let path = dir.join("s.json");
        session.save_to_path(&path).expect("save fixture");
        // The assistant preamble is skipped; the user opener collapses to one
        // line and loses its padding.
        assert_eq!(session_topic(&path).as_deref(), Some("fix the login bug"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn native_read_only_tools_are_the_only_concurrent_safe_ones() {
        use super::NativeToolExecutor;
        use runtime::ToolExecutor;
        let exec = NativeToolExecutor::new(
            None,
            std::sync::Arc::new(std::sync::atomic::AtomicU8::new(
                crate::tool_exec::WebAccess::On as u8,
            )),
            std::sync::Arc::new(tools::TodoLedger::new()),
            std::sync::Arc::new(crate::tool_exec::ReadLedger::default()),
            crate::storage::new_session_state(),
        );
        // Pure reads/searches/fetches may overlap.
        for tool in [
            "read_file",
            "glob_search",
            "grep_search",
            "search_files",
            "verify_graphics",
            "web_fetch",
            "web_search",
            "session_search",
            "session_read",
        ] {
            assert!(
                exec.is_concurrent_safe(tool),
                "{tool} must be concurrent-safe"
            );
        }
        // Anything that mutates the workspace, the ledger, or needs the
        // terminal runs alone.
        for tool in [
            "bash",
            "write_file",
            "edit_file",
            "apply_patch",
            "generate_image",
            "todo_write",
            "ask_user",
        ] {
            assert!(
                !exec.is_concurrent_safe(tool),
                "{tool} must run sequentially"
            );
        }
        // Unknown/fail-closed.
        assert!(!exec.is_concurrent_safe("mcp__server__do_thing"));
    }

    #[test]
    fn iso_date_matches_known_epoch_anchors() {
        use super::format_iso_date;
        assert_eq!(format_iso_date(0), "1970-01-01");
        assert_eq!(format_iso_date(946_684_800), "2000-01-01");
        // Leap day: proves the Gregorian century rules are honored.
        assert_eq!(format_iso_date(1_709_164_800), "2024-02-29");
        // One day before the epoch exercises the negative-side era math.
        assert_eq!(format_iso_date(-86_400), "1969-12-31");
    }

    #[test]
    fn current_date_has_iso_shape() {
        use super::current_date;
        let date = current_date();
        let bytes = date.as_bytes();
        assert_eq!(bytes.len(), 10, "expected YYYY-MM-DD, got {date}");
        assert!(bytes[..4].iter().all(u8::is_ascii_digit));
        assert_eq!(bytes[4], b'-');
        assert!(bytes[5..7].iter().all(u8::is_ascii_digit));
        assert_eq!(bytes[7], b'-');
        assert!(bytes[8..].iter().all(u8::is_ascii_digit));
    }

    #[test]
    fn remember_note_appends_once_and_dedups() {
        use super::{remember_note, DEFAULT_DATE};
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("after epoch")
            .as_nanos();
        let home = std::env::temp_dir().join(format!("hf-memory-{DEFAULT_DATE}-{nanos}"));

        assert!(remember_note(&home, "use Select-String on pwsh").expect("first write"));
        // Exact duplicate (ignoring surrounding whitespace) is not rewritten.
        assert!(
            !remember_note(&home, "  use Select-String on pwsh  ").expect("dup write"),
            "duplicate must be skipped"
        );
        // A distinct note still appends.
        assert!(remember_note(&home, "--offline is a hard constraint").expect("second"));

        let text = std::fs::read_to_string(home.join(".heartflow/MEMORY.md")).expect("read back");
        assert_eq!(
            text.lines()
                .filter(|l| l.trim() == "- use Select-String on pwsh")
                .count(),
            1
        );
        assert!(text.contains("- --offline is a hard constraint"));
        let _ = std::fs::remove_dir_all(home);
    }

    #[test]
    fn permission_modes_gate_bash_and_writers() {
        use super::permission_policy_for_mode;
        use runtime::PermissionMode;
        // read-only (plan mode): writers and bash denied, readers allowed.
        let plan = permission_policy_for_mode("read-only", &[]);
        assert_eq!(plan.mode_for("bash"), PermissionMode::Deny);
        assert_eq!(plan.mode_for("edit_file"), PermissionMode::Deny);
        assert_eq!(plan.mode_for("read_file"), PermissionMode::Allow);
        // workspace-write: bash prompts, and writers prompt too so the
        // confinement gate gets to see them (an Allow tool never consults it).
        let write = permission_policy_for_mode("workspace-write", &[]);
        assert_eq!(write.mode_for("bash"), PermissionMode::Prompt);
        assert_eq!(write.mode_for("edit_file"), PermissionMode::Prompt);
        assert_eq!(write.mode_for("write_file"), PermissionMode::Prompt);
        assert_eq!(write.mode_for("apply_patch"), PermissionMode::Prompt);
        // Readers stay unattended.
        assert_eq!(write.mode_for("read_file"), PermissionMode::Allow);
        assert_eq!(write.mode_for("glob_search"), PermissionMode::Allow);
        // web_fetch reaches the network: prompts in workspace-write, denied in read-only.
        assert_eq!(write.mode_for("web_fetch"), PermissionMode::Prompt);
        assert_eq!(plan.mode_for("web_fetch"), PermissionMode::Deny);
        // web_search reaches the network too: prompts in workspace-write, denied in read-only.
        assert_eq!(write.mode_for("web_search"), PermissionMode::Prompt);
        assert_eq!(plan.mode_for("web_search"), PermissionMode::Deny);
        // full: everything auto-approves.
        assert_eq!(
            permission_policy_for_mode("full", &[]).mode_for("bash"),
            PermissionMode::Allow
        );
    }

    #[test]
    fn hook_rules_never_enter_the_permission_decision_input() {
        // §41 invariant (the §27 P4 family): hooks are an advisor bolted onto
        // the executor — they fire after the policy has spoken, never shift a
        // decision. The policy constructor takes a mode and read-only names
        // only; this pins the resulting decisions for every mode so a future
        // refactor that threads hooks into the policy input breaks here
        // instead of silently. The executor-level half of the invariant (a
        // policy-denied tool never runs, so its hooks never fire) lives in
        // tool_exec's tests.
        use super::permission_policy_for_mode;
        use runtime::PermissionMode;
        let expected_bash = [
            ("read-only", PermissionMode::Deny),
            ("plan", PermissionMode::Deny),
            ("workspace-write", PermissionMode::Prompt),
            ("full", PermissionMode::Allow),
        ];
        for (mode, expected) in expected_bash {
            let policy = permission_policy_for_mode(mode, &[]);
            assert_eq!(
                policy.mode_for("read_file"),
                PermissionMode::Allow,
                "{mode}: reads stay allowed"
            );
            assert_eq!(
                policy.mode_for("bash"),
                expected,
                "{mode}: bash is untouched by any hook configuration"
            );
        }
    }

    #[tokio::test]
    async fn workspace_write_confirms_only_dangerous_bash() {
        use super::permission_policy_for_mode;
        use runtime::PermissionOutcome;
        let write = permission_policy_for_mode("workspace-write", &[]);
        // Routine command auto-runs without prompting (no prompter needed).
        assert!(matches!(
            write
                .authorize("bash", r#"{"command":"ls -la"}"#, None)
                .await,
            PermissionOutcome::Allow
        ));
        // Destructive command falls through to interactive approval.
        assert!(matches!(
            write
                .authorize("bash", r#"{"command":"rm -rf /"}"#, None)
                .await,
            PermissionOutcome::Deny { .. }
        ));
        // web_fetch always confirms.
        assert!(matches!(
            write
                .authorize("web_fetch", r#"{"url":"https://x"}"#, None)
                .await,
            PermissionOutcome::Deny { .. }
        ));
        // ...and so does a harmless command that asks to keep the agent's
        // credentials in its environment. The opt-out is the escalation.
        assert!(matches!(
            write
                .authorize(
                    "bash",
                    r#"{"command":"ls -la","dangerouslyDisableSandbox":true}"#,
                    None
                )
                .await,
            PermissionOutcome::Deny { .. }
        ));
    }

    #[tokio::test]
    async fn workspace_write_confines_writes_to_the_workspace_root() {
        use super::permission_policy_for_mode_in;
        use runtime::PermissionOutcome;
        let workspace = std::env::temp_dir().join("hf-ws-confine-test");
        let _ = std::fs::create_dir_all(&workspace);
        let write = permission_policy_for_mode_in("workspace-write", &[], &workspace);
        let inside = workspace.join("src").join("lib.rs");
        let inside_json = serde_json::json!({ "path": inside.to_string_lossy() }).to_string();

        // A write that resolves inside the workspace still runs unattended.
        assert!(matches!(
            write.authorize("write_file", &inside_json, None).await,
            PermissionOutcome::Allow
        ));

        // `..` traversal is caught even though the path is not absolute.
        assert!(matches!(
            write
                .authorize("write_file", r#"{"path":"../../etc/passwd"}"#, None)
                .await,
            PermissionOutcome::Deny { .. }
        ));

        // A writer with no parseable path fails closed.
        assert!(matches!(
            write
                .authorize("write_file", r#"{"content":"no path here"}"#, None)
                .await,
            PermissionOutcome::Deny { .. }
        ));

        // An `apply_patch` batch is judged on every change, not just the first.
        assert!(matches!(
            write
                .authorize(
                    "apply_patch",
                    r#"{"changes":[{"path":"src/ok.rs"},{"path":"../escape.rs"}]}"#,
                    None
                )
                .await,
            PermissionOutcome::Deny { .. }
        ));

        let _ = std::fs::remove_dir_all(&workspace);
    }

    #[tokio::test]
    async fn plan_mode_gates_writes_to_the_plan_document() {
        use super::{permission_policy_for_mode, BlockPrompter};
        use runtime::{PermissionMode, PermissionOutcome};
        let plan = permission_policy_for_mode("plan", &[]);
        // Readers and research allowed; bash and unknown actions denied.
        assert_eq!(plan.mode_for("read_file"), PermissionMode::Allow);
        assert_eq!(plan.mode_for("web_fetch"), PermissionMode::Allow);
        assert_eq!(plan.mode_for("bash"), PermissionMode::Deny);
        assert_eq!(plan.mode_for("write_file"), PermissionMode::Prompt);
        // Writing the plan document clears the gate and auto-runs (no prompter).
        assert_eq!(
            plan.authorize(
                "write_file",
                r#"{"path":".heartflow/plans/1-add-auth.md","content":"x"}"#,
                None
            )
            .await,
            PermissionOutcome::Allow
        );
        // Windows separators still resolve to a plan document (on Unix a
        // backslash is a legal filename character, so the gate correctly
        // denies there).
        #[cfg(windows)]
        assert_eq!(
            plan.authorize(
                "edit_file",
                r#"{"path":".heartflow\\plans\\plan.md"}"#,
                None
            )
            .await,
            PermissionOutcome::Allow
        );
        // Any other write reaches BlockPrompter and is refused (the hard gate).
        assert!(matches!(
            plan.authorize(
                "write_file",
                r#"{"path":"src/main.rs","content":"x"}"#,
                Some(&mut BlockPrompter)
            )
            .await,
            PermissionOutcome::Deny { .. }
        ));
        // Non-plan writes with no prompter cannot silently proceed.
        assert!(matches!(
            plan.authorize("write_file", r#"{"path":"README.md"}"#, None)
                .await,
            PermissionOutcome::Deny { .. }
        ));
        // A `..` escape spelled from inside the plan directory is not a plan doc.
        assert!(matches!(
            plan.authorize(
                "write_file",
                r#"{"path":".heartflow/plans/../../src/lib.rs"}"#,
                Some(&mut BlockPrompter)
            )
            .await,
            PermissionOutcome::Deny { .. }
        ));
        // An `apply_patch` that nominates the plans folder but also writes a
        // source file is refused: every change must be a plan document.
        assert!(matches!(
            plan.authorize(
                "apply_patch",
                r#"{"changes":[{"path":".heartflow/plans/p.md"},{"path":"src/lib.rs"}]}"#,
                Some(&mut BlockPrompter)
            )
            .await,
            PermissionOutcome::Deny { .. }
        ));
        // A non-Markdown file inside the plan directory is still not a plan doc.
        assert!(matches!(
            plan.authorize(
                "write_file",
                r#"{"path":".heartflow/plans/notes.txt"}"#,
                Some(&mut BlockPrompter)
            )
            .await,
            PermissionOutcome::Deny { .. }
        ));
    }

    #[test]
    fn read_only_mcp_tools_are_allowed_in_denying_modes() {
        use super::permission_policy_for_mode;
        use runtime::PermissionMode;
        let names = vec!["mcp__db__query".to_string()];
        for mode in ["read-only", "plan"] {
            let policy = permission_policy_for_mode(mode, &names);
            // The advertised read-only MCP tool is reachable...
            assert_eq!(policy.mode_for("mcp__db__query"), PermissionMode::Allow);
            // ...but a write-capable MCP tool on the same server is still denied.
            assert_eq!(policy.mode_for("mcp__db__drop"), PermissionMode::Deny);
        }
        // Allow-default modes ignore the list (everything already permitted).
        let write = permission_policy_for_mode("workspace-write", &names);
        assert_eq!(write.mode_for("mcp__db__drop"), PermissionMode::Allow);
    }

    #[test]
    fn expand_env_vars_substitutes_and_keeps_literals() {
        use super::expand_env_vars;
        std::env::set_var("HF_TEST_TOKEN", "secret");
        assert_eq!(expand_env_vars("Bearer ${HF_TEST_TOKEN}"), "Bearer secret");
        // Unset variables collapse to empty rather than leaking the placeholder.
        assert_eq!(expand_env_vars("x-${HF_TEST_UNSET}y"), "x-y");
        // A dangling `${` without a closing brace is left verbatim.
        assert_eq!(expand_env_vars("100${"), "100${");
        std::env::remove_var("HF_TEST_TOKEN");
    }

    #[test]
    fn parse_plan_tasks_reads_checkboxes() {
        use super::parse_plan_tasks;
        let md = "# Plan\n## Tasks\n- [ ] write the module\n  - [X] already done\n* [ ] star bullet\n- not a task\n## Verification\nplain line\n";
        let tasks = parse_plan_tasks(md);
        assert_eq!(tasks.len(), 3);
        assert_eq!(tasks[0], (String::from("write the module"), "pending"));
        assert_eq!(tasks[1], (String::from("already done"), "completed"));
        assert_eq!(tasks[2], (String::from("star bullet"), "pending"));
    }

    #[test]
    fn plan_seed_json_is_valid_todo_input() {
        use super::plan_seed_json;
        let tasks = vec![
            (String::from("a"), "pending"),
            (String::from("b"), "completed"),
        ];
        let value: serde_json::Value =
            serde_json::from_str(&plan_seed_json(&tasks)).expect("valid json");
        assert_eq!(value["todos"][0]["content"], "a");
        assert_eq!(value["todos"][0]["status"], "pending");
        assert_eq!(value["todos"][1]["status"], "completed");
    }

    #[test]
    fn plan_seed_json_carries_ids() {
        use super::plan_seed_json;
        let tasks = vec![
            (String::from("a"), "pending"),
            (String::from("b"), "completed"),
        ];
        let value: serde_json::Value =
            serde_json::from_str(&plan_seed_json(&tasks)).expect("valid json");
        assert_eq!(value["todos"][0]["id"], "t1");
        assert_eq!(value["todos"][1]["id"], "t2");
    }

    #[test]
    fn task_seed_and_kickoff_target_one_focused_task() {
        use super::{attempt_note, task_kickoff, task_seed_json};
        let value: serde_json::Value =
            serde_json::from_str(&task_seed_json("t4", "add auth")).expect("valid json");
        assert_eq!(value["todos"].as_array().expect("array").len(), 1);
        assert_eq!(value["todos"][0]["id"], "t4");
        assert_eq!(value["todos"][0]["status"], "in_progress");

        // Attempt ladder: clean, retry, then change strategy.
        assert_eq!(attempt_note(1), "");
        assert!(attempt_note(2).contains("Retry the same approach"));
        assert!(attempt_note(3).contains("fundamentally different"));
        assert!(task_kickoff("t4", "add auth", 1).contains("TASK [t4]: add auth"));
    }

    #[test]
    fn build_task_seeds_carries_prior_memory() {
        use super::build_task_seeds;
        assert_eq!(build_task_seeds(&[]).len(), 0);
        let seeds = build_task_seeds(&[
            String::from("[t1] scaffold -> done"),
            String::from("[t2] wire -> done"),
        ]);
        assert_eq!(seeds.len(), 1);
        let text = match &seeds[0].blocks[0] {
            runtime::ContentBlock::Text { text } => text.clone(),
            _ => panic!("expected text seed"),
        };
        assert!(text.contains("[t1] scaffold"));
        assert!(text.contains("[t2] wire"));
    }

    #[test]
    fn usage_line_reports_cache_hit_and_session_total() {
        use super::{usage_line, TurnTiming};
        use provider::StatusConfig;
        use runtime::TokenUsage;
        let current = TokenUsage {
            input_tokens: 2800,
            output_tokens: 120,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 8400,
        };
        let session = TokenUsage {
            input_tokens: 50_000,
            output_tokens: 900,
            cache_creation_input_tokens: 200,
            cache_read_input_tokens: 120_000,
        };
        // hit = 8400 / (2800 + 8400) = 75%; session total sums all four axes.
        // No window configured: ctx shows the absolute humanized count
        // (current turn's context_input = 2800 + 8400 = 11200 -> 11K).
        assert_eq!(
            usage_line(
                &current,
                &session,
                0,
                None,
                StatusConfig::default(),
                TurnTiming::default(),
                None
            ),
            "[ctx 11K · in 2800 / out 120 · cache 75% · session 171100]"
        );
        // Zero input guards the divide; no cache reads report 0%.
        let empty = TokenUsage {
            input_tokens: 0,
            output_tokens: 0,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 0,
        };
        assert_eq!(
            usage_line(
                &empty,
                &empty,
                0,
                None,
                StatusConfig::default(),
                TurnTiming::default(),
                None
            ),
            "[ctx 0 · in 0 / out 0 · cache 0% · session 0]"
        );
    }

    /// `[status] icons = true`: the worded labels swap for the glyph ladder —
    /// same numbers, fewer cells. Off keeps the worded readout byte-for-byte.
    #[test]
    fn usage_line_icon_labels_compact_the_readout() {
        use super::{usage_line, TurnTiming};
        use provider::StatusConfig;
        use runtime::TokenUsage;
        let current = TokenUsage {
            input_tokens: 2800,
            output_tokens: 120,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 8400,
        };
        let session = TokenUsage {
            input_tokens: 50_000,
            output_tokens: 900,
            cache_creation_input_tokens: 200,
            cache_read_input_tokens: 120_000,
        };
        let icons = StatusConfig {
            icons: Some(true),
            ..StatusConfig::default()
        };
        // hit = 8400 / (2800 + 8400) = 75%; session total 171100 — the same
        // figures as the worded test, glyphs instead of labels, and the bar
        // carries no "ctx" caption. 11200/131072 = 8%, zero filled cells.
        assert_eq!(
            usage_line(
                &current,
                &session,
                131_072,
                None,
                icons,
                TurnTiming::default(),
                None
            ),
            "[▯▯▯▯▯▯▯▯▯▯ 8% 11K/131K · ↓ 2800 / ↑ 120 · ↻ 75% · Σ 171100]"
        );
    }

    /// §24 P2: a ceiling-capped turn renders `out N/ceiling` so the shortfall
    /// is readable at a glance; `None` keeps the plain `out N`.
    #[test]
    fn usage_line_renders_the_output_ceiling_when_the_turn_was_capped() {
        use super::{usage_line, TurnTiming};
        use provider::StatusConfig;
        use runtime::TokenUsage;
        let current = TokenUsage {
            input_tokens: 2_800,
            output_tokens: 4_013,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 0,
        };
        let session = TokenUsage::default();
        let line = usage_line(
            &current,
            &session,
            0,
            None,
            StatusConfig::default(),
            TurnTiming::default(),
            Some(4_096),
        );
        assert!(line.contains("in 2800 / out 4013/4096"), "{line}");
        // No ceiling: the out segment keeps the bare count.
        let plain = usage_line(
            &current,
            &session,
            0,
            None,
            StatusConfig::default(),
            TurnTiming::default(),
            None,
        );
        assert!(plain.contains("in 2800 / out 4013"), "{plain}");
        assert!(!plain.contains("4013/4096"), "{plain}");
    }

    #[test]
    fn usage_line_draws_the_context_bar_against_the_window() {
        use super::{usage_line, TurnTiming};
        use provider::StatusConfig;
        use runtime::TokenUsage;
        let current = TokenUsage {
            input_tokens: 2_800,
            output_tokens: 120,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 8_400,
        };
        let session = TokenUsage::default();
        // ctx = 11200, window = 128000 -> floor(8.75%) = 8 -> zero filled cells.
        let line = usage_line(
            &current,
            &session,
            128_000,
            None,
            StatusConfig::default(),
            TurnTiming::default(),
            None,
        );
        assert!(line.contains("ctx ▯▯▯▯▯▯▯▯▯▯ 8% 11K/128K"), "{line}");
        // Over-occupancy clamps at 100% with a full bar.
        let line = usage_line(
            &current,
            &session,
            4_000,
            None,
            StatusConfig::default(),
            TurnTiming::default(),
            None,
        );
        assert!(line.contains("ctx ▮▮▮▮▮▮▮▮▮▮ 100%"), "{line}");
    }

    #[test]
    fn usage_line_shows_estimated_cost_when_priced() {
        use super::{usage_line, TurnTiming};
        use provider::StatusConfig;
        use runtime::TokenUsage;
        let current = TokenUsage {
            input_tokens: 1_000_000,
            output_tokens: 500_000,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 0,
        };
        let session = TokenUsage::default();
        // in $0.28/Mtok x 1M + out $1.10/Mtok x 0.5M = $0.28 + $0.55 = $0.83.
        let line = usage_line(
            &current,
            &session,
            0,
            Some((0.28, 1.10, None, None)),
            StatusConfig::default(),
            TurnTiming::default(),
            None,
        );
        assert!(line.contains("$0.83 req / $0 session"), "{line}");
        // Sub-cent costs keep four decimals; unpriced models omit the segment.
        let tiny = TokenUsage {
            input_tokens: 1_000,
            output_tokens: 100,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 0,
        };
        let line = usage_line(
            &tiny,
            &tiny,
            0,
            Some((0.28, 1.10, None, None)),
            StatusConfig::default(),
            TurnTiming::default(),
            None,
        );
        assert!(line.contains("$0.0004 req / $0.0004 session"), "{line}");
        assert!(!usage_line(
            &tiny,
            &tiny,
            0,
            None,
            StatusConfig::default(),
            TurnTiming::default(),
            None
        )
        .contains('$'));
    }

    /// Cache pricing: configured cache sides split the billed input three
    /// ways; unset cache sides fall back to the input price and reproduce the
    /// old full-price estimate exactly.
    #[test]
    fn usage_line_cost_honors_cache_prices() {
        use super::{usage_line, TurnTiming};
        use provider::StatusConfig;
        use runtime::TokenUsage;
        // 1M billed input = 700K uncached + 200K cache-read + 100K cache-write.
        let current = TokenUsage {
            input_tokens: 700_000,
            output_tokens: 0,
            cache_creation_input_tokens: 100_000,
            cache_read_input_tokens: 200_000,
        };
        let no_cache_prices = usage_line(
            &current,
            &TokenUsage::default(),
            0,
            Some((0.28, 1.10, None, None)),
            StatusConfig::default(),
            TurnTiming::default(),
            None,
        );
        // All input at $0.28: exactly 1M x 0.28 / 1M = $0.28.
        assert!(no_cache_prices.contains("$0.28 req"), "{no_cache_prices}");
        // Cache sides at DeepSeek-ish discounts: 0.7x0.28 + 0.2x0.028 + 0.1x0.28
        // = 0.196 + 0.0056 + 0.028 = $0.2296 → rendered $0.23 at the >=1-cent
        // two-decimal precision.
        let discounted = usage_line(
            &current,
            &TokenUsage::default(),
            0,
            Some((0.28, 1.10, Some(0.028), Some(0.28))),
            StatusConfig::default(),
            TurnTiming::default(),
            None,
        );
        assert!(discounted.contains("$0.23 req"), "{discounted}");
        assert!(
            !discounted.contains("$0.28 req"),
            "configured cache prices must change the estimate: {discounted}"
        );
    }

    #[test]
    fn usage_line_toggles_drop_their_segments() {
        use super::{usage_line, TurnTiming};
        use provider::StatusConfig;
        use runtime::TokenUsage;
        let current = TokenUsage {
            input_tokens: 2_800,
            output_tokens: 120,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 8_400,
        };
        let session = TokenUsage {
            input_tokens: 50_000,
            output_tokens: 900,
            cache_creation_input_tokens: 200,
            cache_read_input_tokens: 120_000,
        };
        let toggles =
            |context_bar: bool, cache_hit: bool, cost: bool, session_total: bool| StatusConfig {
                context_bar: Some(context_bar),
                cache_hit: Some(cache_hit),
                cost: Some(cost),
                session_total: Some(session_total),
                icons: None,
            };

        // Bar off: the ctx segment keeps absolute counts, drops bar and pct.
        let line = usage_line(
            &current,
            &session,
            128_000,
            None,
            toggles(false, true, true, true),
            TurnTiming::default(),
            None,
        );
        assert!(line.contains("ctx 11K/128K"), "{line}");
        // Bar off removes only the glyphs; cache toggle is independent, so the
        // hit ratio (and its `%`) stays.
        assert!(!line.contains('▮') && !line.contains('▯'), "{line}");

        // Cache off: the hit ratio drops, siblings stay.
        let line = usage_line(
            &current,
            &session,
            0,
            None,
            toggles(true, false, true, true),
            TurnTiming::default(),
            None,
        );
        assert!(!line.contains("cache"), "{line}");
        assert!(line.contains("session 171100"), "{line}");

        // Session total off.
        let line = usage_line(
            &current,
            &session,
            0,
            None,
            toggles(true, true, true, false),
            TurnTiming::default(),
            None,
        );
        assert!(!line.contains("session"), "{line}");
        assert!(line.contains("cache 75%"), "{line}");

        // Cost off: no dollar figure even for a priced model.
        let line = usage_line(
            &current,
            &session,
            0,
            Some((0.28, 1.10, None, None)),
            toggles(true, true, false, true),
            TurnTiming::default(),
            None,
        );
        assert!(!line.contains('$'), "{line}");

        // Everything off: an empty line, which the caller never prints.
        let line = usage_line(
            &current,
            &session,
            128_000,
            Some((0.28, 1.10, None, None)),
            toggles(false, false, false, false),
            TurnTiming::default(),
            None,
        );
        assert_eq!(line, "");
    }

    #[test]
    fn catalog_output_ceiling_wins_only_when_present() {
        use super::apply_catalog_output_ceiling_from;
        use provider::{ProviderProfile, ProviderProtocol, ProviderSelection};

        // §24 P3: a catalog `max_output_tokens` beats the config-layer
        // budget; without it (or without any catalog entry) nothing changes.
        let mut provider = provider::CatalogProvider {
            protocol: Some(ProviderProtocol::OpenAi),
            base_url: Some("https://api.acme.test/v1".to_string()),
            api_key_env: None,
            models: Vec::new(),
        };
        provider.models = vec![provider::CatalogModel {
            id: "acme-large".to_string(),
            context_window: None,
            max_output_tokens: Some(32_768),
            price_in: None,
            price_cache_read: None,
            price_cache_write: None,
            price_out: None,
            note: None,
            source: provider::ModelSource::User,
            last_seen: None,
        }];
        let mut catalog = provider::ProviderCatalog::default();
        catalog.providers.insert("acme".to_string(), provider);

        let mut selection = ProviderSelection::Profile(ProviderProfile {
            protocol: ProviderProtocol::OpenAi,
            base_url: "https://api.acme.test/v1".to_string(),
            api_key: "sk-test".to_string(),
            auth_token: None,
            model: "acme-large".to_string(),
            max_tokens: 4096,
            reasoning_effort: None,
            context_window: None,
            sampling: api::SamplingParams::default(),
            credential_source: provider::CredentialSource::Missing,
        });
        apply_catalog_output_ceiling_from(&mut selection, &catalog);
        let ProviderSelection::Profile(profile) = &selection else {
            panic!("profile selection");
        };
        assert_eq!(profile.max_tokens, 32_768, "catalog ceiling wins");

        // A host with no catalog entry leaves the config budget alone.
        let mut other = ProviderSelection::Profile(ProviderProfile {
            protocol: ProviderProtocol::OpenAi,
            base_url: "https://elsewhere.test/v1".to_string(),
            api_key: "sk-test".to_string(),
            auth_token: None,
            model: "m".to_string(),
            max_tokens: 4096,
            reasoning_effort: None,
            context_window: None,
            sampling: api::SamplingParams::default(),
            credential_source: provider::CredentialSource::Missing,
        });
        apply_catalog_output_ceiling_from(&mut other, &catalog);
        let ProviderSelection::Profile(profile) = &other else {
            panic!("profile selection");
        };
        assert_eq!(profile.max_tokens, 4096, "no entry means no override");

        // Env selections have no profile to narrow.
        let mut env = ProviderSelection::Env {
            model: "m".to_string(),
        };
        apply_catalog_output_ceiling_from(&mut env, &catalog);
        assert!(matches!(env, ProviderSelection::Env { .. }));
    }

    #[test]
    fn active_model_price_requires_both_sides_and_a_catalog_hit() {
        use super::active_model_price;
        use provider::{
            CatalogModel, CatalogProvider, CredentialSource, ModelSource, ProviderCatalog,
            ProviderProfile, ProviderProtocol, ProviderSelection,
        };
        let mut catalog = ProviderCatalog::default();
        let mut provider = CatalogProvider {
            protocol: None,
            base_url: Some("https://api.deepseek.com/v1".to_string()),
            api_key_env: None,
            models: Vec::new(),
        };
        provider.models.push(CatalogModel {
            id: "deepseek-v4-flash".to_string(),
            context_window: Some(131_072),
            max_output_tokens: None,
            price_in: Some(0.28),
            price_out: None, // half-priced: no cost segment
            price_cache_read: None,
            price_cache_write: None,
            note: None,
            source: ModelSource::User,
            last_seen: None,
        });
        catalog.providers.insert("deepseek".to_string(), provider);

        let profile = ProviderSelection::Profile(ProviderProfile {
            protocol: ProviderProtocol::OpenAi,
            base_url: "https://api.deepseek.com/v1".to_string(),
            api_key: "sk-test".to_string(),
            auth_token: None,
            model: "deepseek-v4-flash".to_string(),
            max_tokens: 4096,
            reasoning_effort: None,
            context_window: None,
            sampling: api::SamplingParams::default(),
            credential_source: CredentialSource::Missing,
        });
        // price_out is None -> no cost segment, even though the model matched.
        assert_eq!(active_model_price(&profile, &catalog), None);
    }

    #[test]
    fn turn_outcome_scans_tool_errors_and_conclusion() {
        use super::{count_tool_errors, last_assistant_conclusion, task_memory_note, TurnOutcome};
        use runtime::{ContentBlock, ConversationMessage};

        let errs = vec![
            ConversationMessage::tool_result("1", "bash", "boom", true),
            ConversationMessage::tool_result("2", "read_file", "fine", false),
        ];
        assert_eq!(count_tool_errors(&errs), 1);
        assert_eq!(count_tool_errors(&[]), 0);

        let msgs = vec![
            ConversationMessage::user_text("do it"),
            ConversationMessage::assistant(vec![ContentBlock::Text {
                text: "  shipped the endpoint  ".to_string(),
            }]),
        ];
        assert_eq!(
            last_assistant_conclusion(&msgs).as_deref(),
            Some("shipped the endpoint")
        );
        assert_eq!(last_assistant_conclusion(&[]), None);

        let outcome = TurnOutcome {
            ok: true,
            tool_errors: 0,
            conclusion: Some("shipped the endpoint".to_string()),
            interrupted: false,
            error_class: None,
        };
        assert_eq!(
            task_memory_note("t3", "add auth", &outcome),
            "[t3] add auth -> shipped the endpoint"
        );
    }

    #[test]
    fn mark_plan_task_done_flips_only_the_target() {
        use super::mark_plan_task_done;
        let dir = std::env::temp_dir().join(format!("hf-plan-mark-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("plan.md");
        let original = "# Plan\n- [ ] one\n- [x] two\n* [ ] three\n- plain\n";
        std::fs::write(&path, original).expect("write plan");

        mark_plan_task_done(&path, 2).expect("mark index 2 (three)");
        let updated = std::fs::read_to_string(&path).expect("read back");
        assert_eq!(
            updated,
            "# Plan\n- [ ] one\n- [x] two\n* [x] three\n- plain\n"
        );
        // Idempotent: re-marking the already-checked target leaves it be.
        mark_plan_task_done(&path, 1).expect("mark index 1 (already done)");
        let again = std::fs::read_to_string(&path).expect("read back");
        assert_eq!(again, updated);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reflect_doc_lists_each_task_with_status() {
        use super::{build_reflection_doc, extract_plan_goal, skill_slug};
        use runtime::TokenUsage;
        let tasks = vec![
            (String::from("write module"), "pending"),
            (String::from("add tests"), "completed"),
        ];
        let memory = vec![String::from("[t1] write module -> shipped the endpoint")];
        let usage = TokenUsage {
            input_tokens: 100,
            output_tokens: 40,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 5,
        };
        let doc = build_reflection_doc(
            "1700ms since epoch (UTC)",
            &PathBuf::from(".heartflow/plans/p.md"),
            "ship feature",
            &tasks,
            &memory,
            &usage,
        );
        assert!(doc.contains("[t1] write module - not completed"));
        assert!(doc.contains("[t2] add tests - completed"));
        assert!(doc.contains("shipped the endpoint"));
        assert!(doc.contains("total 145"));

        // Goal extraction and slug shaping both have deterministic fallbacks.
        assert_eq!(
            extract_plan_goal("## Goal\n  Do the thing \n## Tasks\n- [ ] x", "fb"),
            "Do the thing"
        );
        assert_eq!(extract_plan_goal("no goal here", "fb"), "fb");
        assert_eq!(skill_slug("Add Auth & Tests!"), "add-auth-tests");
        assert_eq!(skill_slug("!!!"), "plan-reflection");
    }

    #[test]
    fn skill_sink_writes_nothing_without_confirmation() {
        use super::maybe_sink_skill;
        let dir = std::env::temp_dir().join(format!("hf-skill-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let reflection = dir.join(".heartflow/reflections/1.md");
        let mut confirm = || false;
        let written =
            maybe_sink_skill(&dir, "add auth", &reflection, true, &mut confirm).expect("ok");
        assert!(written.is_none());
        assert!(!dir.join(".agent").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn restart_depth_guard_increments_and_caps() {
        use super::{next_restart_depth, MAX_RESTART_DEPTH};
        assert_eq!(next_restart_depth(None), Some(1));
        assert_eq!(next_restart_depth(Some("2")), Some(3));
        assert_eq!(next_restart_depth(Some("not-a-number")), None);
        assert_eq!(
            next_restart_depth(Some(&MAX_RESTART_DEPTH.to_string())),
            None
        );
    }

    #[test]
    fn folds_long_tool_output_and_keeps_short() {
        use super::{fold_tool_output, new_session_state};
        let state = new_session_state();
        let short = fold_tool_output(&state, "bash", "one\ntwo", 40);
        assert!(short.contains("one\ntwo"));
        assert!(!short.contains("/expand"), "short output must not fold");

        let long = (0..50)
            .map(|i| format!("line {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let folded = fold_tool_output(&state, "read_file", &long, 40);
        assert!(folded.contains("line 0") && folded.contains("line 39"));
        assert!(!folded.contains("line 49"), "tail must be folded away");
        assert!(folded.contains("/expand"), "fold must advertise /expand");
        assert!(folded.contains("10 more lines folded"));
    }

    #[test]
    fn formats_search_hits_with_role_and_truncated_cjk() {
        use super::format_search_hits;
        use runtime::MessageRole;
        use store::{SearchHit, SearchMethod};

        let long = "汉".repeat(200);
        let hits = vec![SearchHit {
            session_id: "sess-1".to_string(),
            seq: 3,
            role: MessageRole::User,
            snippet: long,
            method: SearchMethod::Like,
        }];
        let lines = format_search_hits(&hits);
        assert_eq!(lines.len(), 1);
        let line = &lines[0];
        assert!(line.contains("[sess-1 #3] user:"), "got: {line}");
        // Snippet trimmed to 120 code points, never splitting a multi-byte char.
        assert!(line.contains(&"汉".repeat(120)), "should keep 120 chars");
        assert!(!line.contains(&"汉".repeat(121)), "must truncate to 120");
    }

    #[test]
    fn defaults_to_repl_when_no_args() {
        assert_eq!(
            action(&["hf"]),
            Action::Repl {
                provider: None,
                model: None,
            }
        );
    }

    #[test]
    fn parses_provider_and_model_flags() {
        assert_eq!(
            action(&["hf", "--provider=deepseek", "--model", "deepseek-v4-pro"]),
            Action::Repl {
                provider: Some("deepseek".to_string()),
                model: Some("deepseek-v4-pro".to_string()),
            }
        );
    }

    #[test]
    fn parses_doctor_subcommand_and_fix_flag() {
        assert_eq!(
            action(&["hf", "doctor"]),
            Action::Doctor {
                fix: false,
                ai: false
            }
        );
        assert_eq!(
            action(&["hf", "doctor", "--fix"]),
            Action::Doctor {
                fix: true,
                ai: false
            }
        );
        assert_eq!(
            action(&["hf", "doctor", "--ai"]),
            Action::Doctor {
                fix: false,
                ai: true
            }
        );
    }

    #[test]
    fn doctor_repair_prompt_lists_each_problem() {
        use super::doctor_repair_prompt;
        assert_eq!(doctor_repair_prompt(&[]), "");
        let prompt = doctor_repair_prompt(&[
            "provider: api key missing".to_string(),
            "/x is not valid TOML".to_string(),
        ]);
        assert!(prompt.contains("provider: api key missing"));
        assert!(prompt.contains("- /x is not valid TOML"));
    }

    #[test]
    fn parses_prompt_subcommand() {
        assert_eq!(
            action(&["hf", "prompt", "hello", "world"]),
            Action::Prompt {
                instruction: "hello world".to_string(),
                provider: None,
                model: None,
                quiet: false,
                json: false,
                jsonl: false,
            }
        );
    }

    #[test]
    fn parses_prompt_short_flag() {
        // `-p` is the short spelling of the `prompt` subcommand: same positional
        // text, same subcommand flags, same fold into `Action::Prompt`.
        assert_eq!(
            action(&["hf", "-p", "hello", "world"]),
            Action::Prompt {
                instruction: "hello world".to_string(),
                provider: None,
                model: None,
                quiet: false,
                json: false,
                jsonl: false,
            }
        );
        // Subcommand flags still apply through the short spelling.
        assert_eq!(
            action(&["hf", "-p", "summarize", "--quiet", "--json"]),
            Action::Prompt {
                instruction: "summarize".to_string(),
                provider: None,
                model: None,
                quiet: true,
                json: true,
                jsonl: false,
            }
        );
        // Bare `-p` with no text -> empty instruction, prompt read from stdin.
        assert_eq!(
            action(&["hf", "-p"]),
            Action::Prompt {
                instruction: String::new(),
                provider: None,
                model: None,
                quiet: false,
                json: false,
                jsonl: false,
            }
        );
        // A global flag composes with the short spelling.
        assert_eq!(
            action(&["hf", "--provider", "deepseek", "-p", "hi"]),
            Action::Prompt {
                instruction: "hi".to_string(),
                provider: Some("deepseek".to_string()),
                model: None,
                quiet: false,
                json: false,
                jsonl: false,
            }
        );
        // The long subcommand name is unchanged.
        assert_eq!(
            action(&["hf", "prompt", "hi"]),
            Action::Prompt {
                instruction: "hi".to_string(),
                provider: None,
                model: None,
                quiet: false,
                json: false,
                jsonl: false,
            }
        );
    }

    #[test]
    fn parses_prompt_quiet_and_json_flags() {
        assert_eq!(
            action(&["hf", "prompt", "summarize", "--quiet"]),
            Action::Prompt {
                instruction: "summarize".to_string(),
                provider: None,
                model: None,
                quiet: true,
                json: false,
                jsonl: false,
            }
        );
        assert_eq!(
            action(&["hf", "prompt", "x", "--json"]),
            Action::Prompt {
                instruction: "x".to_string(),
                provider: None,
                model: None,
                quiet: false,
                json: true,
                jsonl: false,
            }
        );
    }

    #[test]
    fn parses_search_subcommand() {
        assert_eq!(
            action(&["hf", "search", "中文", "笔记", "--limit", "5", "--json"]),
            Action::Search {
                query: "中文 笔记".to_string(),
                limit: 5,
                json: true,
            }
        );
        assert_eq!(
            action(&["hf", "search", "with"]),
            Action::Search {
                query: "with".to_string(),
                limit: 20,
                json: false,
            }
        );
        assert!(Cli::try_parse_from(["hf", "search", "  "])
            .unwrap()
            .into_action()
            .is_err());
    }

    #[test]
    fn parses_init_subcommand() {
        assert_eq!(action(&["hf", "init"]), Action::Init { force: false });
        assert_eq!(
            action(&["hf", "init", "--force"]),
            Action::Init { force: true }
        );
    }

    #[test]
    fn parses_models_subcommand_with_global_flags() {
        assert_eq!(
            action(&["hf", "models"]),
            Action::Models {
                provider: None,
                model: None,
                balance: false
            }
        );
        assert_eq!(
            action(&[
                "hf",
                "--provider",
                "deepseek",
                "--model",
                "deepseek-chat",
                "models",
                "--balance"
            ]),
            Action::Models {
                provider: Some("deepseek".to_string()),
                model: Some("deepseek-chat".to_string()),
                balance: true
            }
        );
    }

    #[test]
    fn parses_resume_flag_forms() {
        // Bare `--resume` -> most recent session (resolved in run()), no path.
        assert_eq!(
            action(&["hf", "--resume"]),
            Action::ResumeSession {
                session_path: None,
                command: None,
                provider: None,
                model: None,
            }
        );
        // `--resume=PATH --run CMD` is the single-flag carried form.
        assert_eq!(
            action(&["hf", "--resume=s.json", "--run", "/compact"]),
            Action::ResumeSession {
                session_path: Some(PathBuf::from("s.json")),
                command: Some("/compact".to_string()),
                provider: None,
                model: None,
            }
        );
        // `-r` is the short spelling of bare `--resume` (most recent session).
        assert_eq!(
            action(&["hf", "-r"]),
            Action::ResumeSession {
                session_path: None,
                command: None,
                provider: None,
                model: None,
            }
        );
        // `-r=PATH` carries an explicit path, same as `--resume=PATH`.
        assert_eq!(
            action(&["hf", "-r=s.json"]),
            Action::ResumeSession {
                session_path: Some(PathBuf::from("s.json")),
                command: None,
                provider: None,
                model: None,
            }
        );
        // `-c/--config` parses into the global config field (applied in run()).
        assert_eq!(
            Cli::try_parse_from(["hf", "-c", "custom.toml"])
                .expect("parses")
                .config,
            Some(PathBuf::from("custom.toml"))
        );
        assert_eq!(
            Cli::try_parse_from(["hf", "--config", "custom.json", "chat"])
                .expect("parses")
                .config,
            Some(PathBuf::from("custom.json"))
        );
        // A bare flag must not swallow a following subcommand token.
        assert!(Cli::try_parse_from(["hf", "--resume", "prompt", "hi"]).is_ok());
        // --run is meaningless without --resume.
        assert!(Cli::try_parse_from(["hf", "--run", "/compact"]).is_err());
        // Combining resume with a subcommand is rejected at fold time.
        assert!(Cli::try_parse_from(["hf", "--resume", "chat"])
            .expect("parses")
            .into_action()
            .is_err());
    }

    #[test]
    fn write_agents_skeleton_creates_then_refuses_overwrite() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("time should be after epoch")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("hf-init-{nanos}"));
        std::fs::create_dir_all(&dir).expect("temp dir");
        std::fs::write(dir.join("Cargo.toml"), "[package]").expect("marker");

        let first = write_agents_skeleton(&dir, false).expect("write");
        assert!(first.contains("wrote AGENTS.md"), "got {first}");
        let body = std::fs::read_to_string(dir.join("AGENTS.md")).expect("read");
        assert!(body.starts_with("# AGENTS.md"));
        assert!(
            body.contains("Rust (cargo)"),
            "toolchain should be detected"
        );

        // Without force a second run must not clobber an edited file.
        std::fs::write(dir.join("AGENTS.md"), "hand edited").expect("edit");
        let second = write_agents_skeleton(&dir, false).expect("second");
        assert!(second.contains("already exists"), "got {second}");
        assert_eq!(
            std::fs::read_to_string(dir.join("AGENTS.md")).expect("read"),
            "hand edited"
        );

        // Force overwrites with a fresh skeleton.
        write_agents_skeleton(&dir, true).expect("force");
        assert!(std::fs::read_to_string(dir.join("AGENTS.md"))
            .expect("read")
            .starts_with("# AGENTS.md"));

        std::fs::remove_dir_all(dir).expect("cleanup temp dir");
    }

    #[test]
    fn compose_prompt_handles_instruction_stdin_and_pipe_only() {
        assert_eq!(compose_prompt("review", None), "review");
        assert_eq!(compose_prompt("review", Some("  \n  ")), "review");
        assert_eq!(
            compose_prompt("review", Some("diff body\n")),
            "review\n\ndiff body"
        );
        assert_eq!(compose_prompt("", Some("piped text")), "piped text");
        assert_eq!(compose_prompt("", None), "");
    }

    #[test]
    fn parses_config_export_and_import() {
        assert_eq!(
            action(&["hf", "config", "export"]),
            Action::Config {
                action: super::ConfigAction::Export {
                    surface: super::ConfigSurface::Config,
                    output: None,
                },
            }
        );
        assert_eq!(
            action(&["hf", "config", "export", "--output=out.toml"]),
            Action::Config {
                action: super::ConfigAction::Export {
                    surface: super::ConfigSurface::Config,
                    output: Some(PathBuf::from("out.toml")),
                },
            }
        );
        // The SURFACE positional selects which file to emit; it composes with
        // --output and defaults to `config` when omitted (asserted above).
        assert_eq!(
            action(&["hf", "config", "export", "theme"]),
            Action::Config {
                action: super::ConfigAction::Export {
                    surface: super::ConfigSurface::Theme,
                    output: None,
                },
            }
        );
        assert_eq!(
            action(&["hf", "config", "export", "keymap", "--output=km.toml"]),
            Action::Config {
                action: super::ConfigAction::Export {
                    surface: super::ConfigSurface::Keymap,
                    output: Some(PathBuf::from("km.toml")),
                },
            }
        );
        assert_eq!(
            action(&["hf", "config", "export", "settings"]),
            Action::Config {
                action: super::ConfigAction::Export {
                    surface: super::ConfigSurface::Settings,
                    output: None,
                },
            }
        );
        assert_eq!(
            action(&["hf", "config", "import", "incoming.toml"]),
            Action::Config {
                action: super::ConfigAction::Import {
                    path: PathBuf::from("incoming.toml"),
                },
            }
        );
    }

    #[test]
    fn parses_system_prompt_options() {
        assert_eq!(
            action(&[
                "hf",
                "system-prompt",
                "--cwd",
                "/tmp/project",
                "--date",
                "2026-04-01",
            ]),
            Action::PrintSystemPrompt {
                cwd: PathBuf::from("/tmp/project"),
                date: "2026-04-01".to_string(),
                explain: false,
            }
        );
        assert_eq!(
            action(&["hf", "system-prompt", "--explain"]),
            Action::PrintSystemPrompt {
                cwd: std::env::current_dir().expect("cwd"),
                date: current_date(),
                explain: true,
            }
        );
    }

    #[test]
    fn parses_resume_flag_with_slash_command() {
        assert_eq!(
            action(&["hf", "--resume=session.json", "--run", "/compact"]),
            Action::ResumeSession {
                session_path: Some(PathBuf::from("session.json")),
                command: Some("/compact".to_string()),
                provider: None,
                model: None,
            }
        );
        assert_eq!(
            action(&["hf", "--resume=session.json"]),
            Action::ResumeSession {
                session_path: Some(PathBuf::from("session.json")),
                command: None,
                provider: None,
                model: None,
            }
        );
    }

    #[test]
    fn bare_resume_carries_no_explicit_path() {
        // Bare `--resume` folds to `session_path: None`; run() resolves it to the
        // most recent session (the interactive picker was retired).
        assert_eq!(
            action(&["hf", "--resume"]),
            Action::ResumeSession {
                session_path: None,
                command: None,
                provider: None,
                model: None,
            }
        );
    }

    #[test]
    fn mention_paths_tolerate_quotes_and_trailing_punctuation() {
        assert_eq!(mention_paths("@shot.png"), vec!["shot.png"]);
        assert_eq!(mention_paths("@\"my shot.png\""), vec!["my shot.png"]);
        assert_eq!(mention_paths("@a/b/c.gif,"), vec!["a/b/c.gif"]);
        assert_eq!(mention_paths("@mock(1).webp"), vec!["mock(1).webp"]);
        assert_eq!(mention_paths("@'shot.png'"), vec!["shot.png"]);
        // Mid-word `@` is an address, not a mention; empty mentions vanish.
        assert!(mention_paths("mail@example.com").is_empty());
        assert!(mention_paths("@").is_empty());
        assert!(mention_paths("@'").is_empty());
        // An unclosed quote names nothing rather than swallowing the line.
        assert!(mention_paths("@\"unclosed.png").is_empty());
    }

    #[test]
    fn expand_attachments_reads_only_supported_images() {
        let dir = std::env::temp_dir().join(format!("hf-attach-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let png = dir.join("shot.png");
        std::fs::write(&png, b"\x89PNG\r\n\x1a\npayload").expect("write png");
        let notes = dir.join("notes.md");
        std::fs::write(&notes, "plain text").expect("write md");

        // Quoted because the temp path contains a space; the same file mentioned
        // twice attaches once, and non-image mentions stay plain text.
        let text = format!(
            "compare @\"{0}\" and @\"{0}\" against @\"{1}\"",
            png.display(),
            notes.display()
        );
        let blocks = expand_attachments(&text);
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0], runtime::ContentBlock::Text { text });
        match &blocks[1] {
            runtime::ContentBlock::Image { media_type, data } => {
                assert_eq!(media_type, "image/png");
                assert_eq!(data, "iVBORw0KGgpwYXlsb2Fk");
            }
            other => panic!("expected an image block, got {other:?}"),
        }

        // A mention that does not resolve leaves the turn usable.
        assert_eq!(expand_attachments("@ghost.png").len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// R4 default-flip tests (roadmap §16): window mode arms the tail budget and
/// the hard trigger; env overrides win in both directions.
#[cfg(test)]
mod stability_defaults {
    use super::{effective_hard_trigger, effective_tail_budget, TAIL_BUDGET_DEFAULT};

    #[test]
    fn tail_budget_defaults_on_in_window_mode() {
        // No window configured -> old behavior (count-only cut).
        assert_eq!(effective_tail_budget(0, None), 0);
        // Window configured -> min(32k, window/8).
        assert_eq!(effective_tail_budget(400_000, None), TAIL_BUDGET_DEFAULT);
        assert_eq!(
            effective_tail_budget(200_000, None),
            25_000,
            "window/8 wins when it is below the 32k cap"
        );
        assert_eq!(
            effective_tail_budget(32_000, None),
            4_000,
            "small windows scale the budget down (window/8)"
        );
    }

    #[test]
    fn tail_budget_env_wins_including_zero() {
        assert_eq!(effective_tail_budget(200_000, Some(0)), 0);
        assert_eq!(effective_tail_budget(200_000, Some(4_096)), 4_096);
    }

    #[test]
    fn hard_trigger_defaults_armed_in_window_mode() {
        assert!(!effective_hard_trigger(0, None));
        assert!(effective_hard_trigger(200_000, None));
    }

    #[test]
    fn hard_trigger_env_wins_both_ways() {
        assert!(!effective_hard_trigger(200_000, Some(false)));
        assert!(effective_hard_trigger(0, Some(true)));
    }
}
