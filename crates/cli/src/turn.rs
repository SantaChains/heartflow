//! Interactive turn rendering + driving (cli-thinning): the blocking REPL's
//! per-turn terminal renderer, the deterministic [`TurnOutcome`] the task loop
//! verifies against, and `run_turn_interactive` (stream events, Ctrl+C abort,
//! auto-save). Extracted verbatim from `main.rs` and re-exported crate-wide so
//! the REPL, `plan.rs` and `doctor` call sites and `super::` test paths keep
//! resolving. Input-prep helpers (`expand_attachments`, `fold_tool_output`) stay
//! in `main.rs` and are reached through the crate root.

use std::io::{self, Write};
use std::time::Duration;

use crossterm::style::Stylize;
use provider::StatusConfig;
use runtime::{
    auto_record_turn_attributed, continue_nudge_mission_id, truncate_chars,
    turn_reminder_with_input, turn_token_budget, AgentEvent, ContentBlock, ConversationMessage,
    ErrorKind, JobRegistry, MessageRole, Mission, PermissionPrompter, SteerMailbox, TokenUsage,
    TurnStop,
};
use tokio_util::sync::CancellationToken;

use crate::core::HeartModel;
use crate::keymap::Keymap;
use crate::render::{ColorTheme, Spinner, TerminalRenderer};
use crate::theme::glyphs;

#[allow(clippy::wildcard_imports)]
use crate::dock;
use crate::{
    display_price, expand_attachments, fold_tool_output, humanize_tokens, mode_prompt_segment,
    save_session_async, AgentRuntime, SessionShared, FOLD_TOOL_OUTPUT_LINES,
};

/// Where a turn's output goes. `Plain` writes straight to the scrollback
/// (the historical behavior, and the fallback for pipes and tests); `Dock`
/// routes through the turn dock so output lands above the pinned input rows
/// and the keyboard stays live (§35 P0).
#[derive(Clone)]
pub(crate) enum Sink {
    Plain,
    Dock(crate::dock::DockHandle),
}

/// What a caller hands the docked turn: the follow-up queue to submit into,
/// the job registry behind the status row, and a scratch list for slash
/// commands captured mid-turn (the REPL loop re-feeds them after settle).
pub(crate) struct DockEnv<'a> {
    pub(crate) model: Option<&'a mut HeartModel>,
    pub(crate) jobs: Option<&'a JobRegistry>,
    pub(crate) captured: Option<&'a mut Vec<String>>,
}

impl DockEnv<'_> {
    /// No queue, no jobs, no capture: turns that run outside the REPL loop
    /// (autopilot nudges, one-shot prompts, queue deliveries) dock without
    /// the follow-up surfaces.
    #[must_use]
    pub(crate) fn none() -> Self {
        Self {
            model: None,
            jobs: None,
            captured: None,
        }
    }
}

/// Aborts the wrapped task when the guard drops. tokio detaches a spawned task
/// once its `JoinHandle` is dropped, so an early `?` return between the spawn
/// and any explicit abort (e.g. a failing spinner `tick`) would orphan the
/// Ctrl+C listener for the rest of the process. Holding the handle in a Drop
/// guard makes the abort unconditional on every exit path.
struct AbortGuard(tokio::task::JoinHandle<()>);

impl Drop for AbortGuard {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Byte length of the settled portion of `pending` streamed markdown, if
/// any: everything up to (and including) the last blank line, provided the
/// code fences in that span are balanced (an open fence keeps the whole tail
/// live, since the blank line inside a fence is not a block boundary).
/// Returns `None` when nothing is settled yet.
#[must_use]
fn settle_ready(pending: &str) -> Option<usize> {
    let boundary = pending.rfind("\n\n")? + 2;
    let settled = &pending[..boundary];
    let fences = settled
        .lines()
        .filter(|line| line.trim_start().starts_with("```") || line.trim_start().starts_with("~~~"))
        .count();
    (fences % 2 == 0).then_some(boundary)
}

/// Incremental block-wise markdown streamer (the known "double-write" fix):
/// deltas accumulate into `pending`; each time a block boundary (blank line,
/// balanced fences) appears, that portion is handed out once as settled text,
/// rendered immediately and never redrawn. The trailing live block stays
/// unprinted until it settles or the message stops — no cursor moves, no line
/// accounting, no whole-message reflow jump.
#[derive(Debug, Default)]
struct StreamingMarkdown {
    pending: String,
}

impl StreamingMarkdown {
    /// Absorb one delta; returns the newly settled text (render and print it
    /// once), if any.
    fn push_delta(&mut self, delta: &str) -> Option<String> {
        self.pending.push_str(delta);
        let cut = settle_ready(&self.pending)?;
        let settled = self.pending[..cut].to_string();
        self.pending.drain(..cut);
        Some(settled)
    }

    /// The still-live tail (render at `MessageStop`, or print raw when the
    /// turn fails mid-stream).
    #[must_use]
    fn live_tail(&self) -> &str {
        &self.pending
    }

    /// Drop the live tail after it has been handled (stop or incomplete).
    fn clear(&mut self) {
        self.pending.clear();
    }
}

/// Terminal-side rendering state for one interactive turn.
struct TurnRenderer {
    state: SessionShared,
    spinner: Spinner,
    theme: ColorTheme,
    renderer: TerminalRenderer,
    /// Where output goes (scrollback or the dock above the pinned input).
    sink: Sink,
    /// The model window, for the dock's ctx readout on Usage events.
    window: usize,
    spinner_active: bool,
    saw_text: bool,
    last_usage: Option<TokenUsage>,
    /// §24 P2: the provider stopped this turn at the output ceiling, so the
    /// usage line renders `out N/ceiling` for the final request.
    hit_ceiling: bool,
    /// Number of tools started in this turn; shown in the spinner label so
    /// multi-tool turns give a sense of progress (tool 1 of N).
    tool_step: usize,
    /// Streamed reasoning characters this turn (§35 thinking counter); the
    /// dock shows the volume on its status row instead of the raw stream.
    thinking_chars: usize,
    /// Accumulated assistant text for the current message segment; rendered
    /// as finished markdown on `MessageStop`.
    assistant_text: String,
    /// Block-wise streamer: settled blocks print once, the live tail waits.
    stream: StreamingMarkdown,
}

impl TurnRenderer {
    fn with_sink(state: SessionShared, sink: Sink, window: usize) -> Self {
        let renderer = TerminalRenderer::new();
        let theme = *renderer.color_theme();
        Self {
            state,
            spinner: Spinner::new(),
            theme,
            renderer,
            sink,
            window,
            spinner_active: true,
            saw_text: false,
            last_usage: None,
            hit_ceiling: false,
            tool_step: 0,
            thinking_chars: 0,
            assistant_text: String::new(),
            stream: StreamingMarkdown::default(),
        }
    }

    /// Progress label for the current activity. The plain sink renders the
    /// sticky spinner line; the dock updates its status row instead.
    fn phase_tick(&mut self, label: &str) {
        if let Sink::Dock(handle) = &self.sink {
            handle.set_phase(label);
            return;
        }
        let mut out = io::stdout();
        self.spinner.tick(label, &self.theme, &mut out).ok();
    }

    /// Settle the spinner into a completed marker.
    fn phase_finish(&mut self, label: &str) {
        if let Sink::Dock(handle) = &self.sink {
            handle.set_phase(label);
            return;
        }
        let mut out = io::stdout();
        self.spinner.finish(label, &self.theme, &mut out).ok();
    }

    /// Settle the spinner into an interrupt marker (operator cancelled).
    fn phase_stop(&mut self, label: &str) {
        if let Sink::Dock(handle) = &self.sink {
            handle.set_phase(label);
            return;
        }
        let mut out = io::stdout();
        self.spinner.cancel(label, &self.theme, &mut out).ok();
    }

    /// Settle the spinner into a failure marker (the turn errored).
    fn phase_fail(&mut self, label: &str) {
        if let Sink::Dock(handle) = &self.sink {
            handle.set_phase(label);
            return;
        }
        let mut out = io::stdout();
        self.spinner.fail(label, &self.theme, &mut out).ok();
    }

    /// Write finished output. The dock sink is line-buffered, so partial
    /// writes (streaming deltas) wait for their newline.
    fn write(&self, text: &str) {
        match &self.sink {
            Sink::Plain => {
                print!("{text}");
                io::stdout().flush().ok();
            }
            Sink::Dock(handle) => handle.print_above(text),
        }
    }

    fn render(&mut self, event: &AgentEvent) {
        match event {
            AgentEvent::TextDelta(delta) => {
                if self.spinner_active {
                    self.phase_finish("Response");
                    self.spinner_active = false;
                }
                self.saw_text = true;
                self.assistant_text.push_str(delta.as_ref());
                // Block-wise streaming (the double-write fix): each settled
                // block (blank-line boundary, balanced fences) is rendered and
                // printed exactly once — never followed by a whole-message
                // reflow. The live tail stays unprinted until it settles or
                // the message stops.
                if let Some(settled) = self.stream.push_delta(delta.as_ref()) {
                    // KI-006: settled chunks keep their trailing separator —
                    // trimming it here glued the next block onto the last line
                    // ("### 标题 3普通段落"). Tails still render trimmed.
                    self.write(&self.renderer.render_markdown_settled(&settled));
                }
            }
            AgentEvent::ThinkingDelta(delta) => {
                if let Sink::Dock(handle) = &self.sink {
                    // The dock hides the raw stream (the folded-by-default
                    // posture) and shows the volume on the status row — a
                    // long reasoning phase reads as progress, not silence.
                    let chars = delta.as_str().chars().count();
                    self.thinking_chars += chars;
                    handle.add_thinking(chars);
                    return;
                }
                self.write(&format!(
                    "{}",
                    delta.as_str().with(self.theme.muted()).italic()
                ));
            }
            AgentEvent::ToolUse { name, .. } => {
                self.tool_step += 1;
                self.saw_text = false;
                if let Sink::Dock(handle) = &self.sink {
                    // The status row carries the progress with a live
                    // elapsed clock (§39); no scrollback line.
                    handle.set_tool(&format!("Tool {}: `{name}`", self.tool_step));
                    return;
                }
                let mut out = io::stdout();
                if self.spinner_active {
                    self.spinner
                        .tick(
                            &format!("Tool {}: `{name}`", self.tool_step),
                            &self.theme,
                            &mut out,
                        )
                        .ok();
                } else {
                    println!(
                        "{}",
                        format!("· tool {}: `{name}`", self.tool_step).with(self.theme.muted())
                    );
                }
            }
            AgentEvent::ToolResult {
                name,
                output,
                is_error,
                duration_ms,
                ..
            } => {
                let took = duration_ms
                    .map(|ms| format!(" ({})", fmt_duration(ms)))
                    .unwrap_or_default();
                let label = if *is_error {
                    format!("`{name}` failed{took}")
                } else {
                    format!("`{name}` done{took}")
                };
                if self.spinner_active {
                    self.phase_finish(&label);
                    self.spinner_active = false;
                } else {
                    self.write(&format!(
                        "{}\n",
                        format!("· {label}").with(self.theme.muted())
                    ));
                }
                let markdown = fold_tool_output(&self.state, name, output, FOLD_TOOL_OUTPUT_LINES);
                self.write(&format!("{}\n", self.renderer.render_markdown(&markdown)));
            }
            AgentEvent::Usage(usage) => {
                self.last_usage = Some(*usage);
                // The dock's ctx readout tracks the latest charged prompt size.
                if let Sink::Dock(handle) = &self.sink {
                    handle.set_ctx(u64::from(usage.context_input_tokens()), self.window);
                }
            }
            AgentEvent::MessageStop => {
                // Only the still-live tail renders here — settled blocks were
                // already printed as finished markdown during streaming, so
                // the message never appears twice and nothing jumps.
                let tail = self.stream.live_tail().to_string();
                self.stream.clear();
                if !tail.is_empty() {
                    self.write(&self.renderer.render_markdown(&tail));
                }
                self.assistant_text.clear();
            }
            AgentEvent::Truncated(reason) => {
                // Flush the live tail first: an iteration-limit stop can arrive
                // mid-paragraph, and the streamed-but-unsettled text must not
                // vanish behind the truncation note.
                self.hit_ceiling = provider::adapter::hit_output_ceiling(reason);
                let tail = self.stream.live_tail().to_string();
                self.stream.clear();
                if !tail.is_empty() {
                    self.write(&self.renderer.render_markdown(&tail));
                    self.assistant_text.clear();
                }
                if self.spinner_active {
                    self.phase_finish("Truncated");
                    self.spinner_active = false;
                }
                self.write(&format!(
                    "{}\n",
                    format!("· turn truncated ({reason})").with(self.theme.muted())
                ));
            }
            // Steered reaches a turn that armed a steer mailbox (the dock and
            // the TUI); the blocking plain REPL cannot type mid-turn, so it
            // stays silent there.
            AgentEvent::Steered(text) => {
                self.write(&format!(
                    "{}\n",
                    format!("· steered: {text}").with(self.theme.muted())
                ));
            }
            AgentEvent::Error { .. } => {}
        }
    }

    /// Render any partially-accumulated assistant text as an incomplete
    /// fragment. Called when a turn fails before `MessageStop` arrives, so
    /// the user keeps visibility into what was generated instead of losing
    /// it behind a bare error line. The output is marked clearly as
    /// incomplete (muted + italic + prefix label) and is intentionally
    /// NOT re-rendered through the full markdown pipeline — a truncated
    /// block can break fences/tables, so raw text with a clear label is
    /// safer and faster.
    fn render_incomplete(&mut self) {
        // Settled blocks were already rendered on arrival; only the live tail
        // is left, printed raw (muted, clearly labelled) because a truncated
        // block can break fences/tables and the full markdown pipeline would
        // garble it.
        let tail = self.stream.live_tail().to_string();
        self.stream.clear();
        if tail.is_empty() {
            return;
        }
        self.write("\n");
        let label = "· incomplete response";
        self.write(&format!("{}\n", label.with(self.theme.muted()).italic()));
        let trimmed = tail.trim_end_matches('\n');
        for line in trimmed.lines() {
            self.write(&format!(
                "{}\n",
                format!("  {line}").with(self.theme.muted())
            ));
        }
    }
}

/// Deterministic signals the task-loop verifier needs from one interactive
/// turn: whether the runtime errored, how many tool results came back as
/// errors, and a short tail of the assistant's final message for memory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TurnOutcome {
    pub(crate) ok: bool,
    pub(crate) tool_errors: usize,
    pub(crate) conclusion: Option<String>,
    /// The operator cancelled the turn with Ctrl+C. Distinct from `ok == false`
    /// (a real error) so the loop autopilot can stop on interrupt instead of
    /// counting the cancel as a blocked claim.
    pub(crate) interrupted: bool,
    /// Machine-readable failure class when `ok == false` (roadmap §16 R2).
    /// `None` on success. The loop autopilot excludes transport-class errors
    /// from its blocked streak and retries with backoff instead.
    pub(crate) error_class: Option<ErrorKind>,
}

/// Count tool results flagged as errors across a turn's transcript entries.
pub(crate) fn count_tool_errors(results: &[ConversationMessage]) -> usize {
    results
        .iter()
        .flat_map(|message| &message.blocks)
        .filter(|block| matches!(block, ContentBlock::ToolResult { is_error: true, .. }))
        .count()
}

/// The assistant's final text, truncated for a high-density memory line.
pub(crate) fn last_assistant_conclusion(messages: &[ConversationMessage]) -> Option<String> {
    let text = messages
        .iter()
        .rev()
        .find(|message| message.role == MessageRole::Assistant)
        .map(|message| {
            message
                .blocks
                .iter()
                .filter_map(|block| match block {
                    ContentBlock::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join(" ")
        })
        .map(|joined| joined.trim().to_string())
        .filter(|joined| !joined.is_empty())?;
    Some(truncate_chars(&text, 240))
}

/// Wall-clock segments appended to the per-turn usage line. Measured by the
/// runtime (`turn`, `tools`) and accumulated across the conversation (`ran`,
/// persisted in the snapshot).
#[allow(clippy::struct_field_names)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TurnTiming {
    pub(crate) turn_ms: u64,
    /// Tool execution only; excludes authorization and model time.
    pub(crate) tool_ms: u64,
    /// Accumulated turn wall time of the whole conversation.
    pub(crate) session_ms: u64,
}

/// One-line per-turn telemetry: context occupancy against the model window
/// (with a 10-cell bar when the window is known), per-turn cache hit ratio,
/// session total, wall-clock timings, and — when the catalog carries prices for
/// the active model — estimated cost. Pure so tests can pin the format.
///
/// `status` carries the `[status]` segment toggles: a switched-off segment
/// drops out (the ctx segment keeps its absolute counts without the bar), and
/// every toggle off yields an empty string so the caller can skip the line.
///
/// `ceiling` is `Some` only when the provider stopped the answer at the output
/// ceiling (§24 P2): the out segment then renders `out N/ceiling` so "how short
/// of the cap" is readable at a glance. `None` keeps the plain `out N`.
#[must_use]
pub(crate) fn usage_line(
    current: &TokenUsage,
    session: &TokenUsage,
    window_tokens: usize,
    price: Option<(f64, f64, Option<f64>, Option<f64>)>,
    status: StatusConfig,
    timing: TurnTiming,
    ceiling: Option<u32>,
) -> String {
    if !status.any_on() {
        return String::new();
    }
    let read = u64::from(current.cache_read_input_tokens);
    let input = u64::from(current.input_tokens);
    // None when the turn had no tokens yet (`input + read == 0`) -> 0.
    let hit = read
        .checked_mul(100)
        .and_then(|num| num.checked_div(input + read))
        .unwrap_or(0);
    // `context_input_tokens` is the prompt size actually charged for last
    // request — the honest proxy for "how full is the window right now".
    let ctx = u64::from(current.context_input_tokens());
    // `[status] icons = true` swaps the worded labels for the glyph ladder
    // (§41: the bar reads as occupancy without its caption, arrows read as
    // token flow, ↻ as reuse, Σ as a sum) — the same numbers, fewer cells.
    let icons = status.icons_on();
    let (in_label, out_label, cache_label, session_label) = if icons {
        (
            glyphs::TEL_IN,
            glyphs::TEL_OUT,
            glyphs::TEL_CACHE,
            glyphs::TEL_SESSION,
        )
    } else {
        ("in", "out", "cache", "session")
    };
    let ctx_part = if window_tokens == 0 {
        let label = if icons { "" } else { "ctx " };
        format!("{label}{}", humanize_tokens(ctx))
    } else if status.context_bar_on() {
        let window = window_tokens as u64;
        let pct = (ctx.saturating_mul(100) / window.max(1)).min(100);
        let cells = usize::try_from(pct / 10).unwrap_or(10);
        let bar = "▮".repeat(cells) + &"▯".repeat(10 - cells);
        let label = if icons { "" } else { "ctx " };
        format!(
            "{label}{bar} {pct}% {}/{}",
            humanize_tokens(ctx),
            humanize_tokens(window)
        )
    } else {
        // Bar off: the segment keeps the absolute counts, drops bar and pct.
        format!(
            "{}{}/{}",
            if icons { "" } else { "ctx " },
            humanize_tokens(ctx),
            humanize_tokens(window_tokens as u64)
        )
    };
    let out_part = match ceiling {
        Some(cap) => format!("{out_label} {}/{}", current.output_tokens, cap),
        None => format!("{out_label} {}", current.output_tokens),
    };
    let mut segments = vec![
        ctx_part,
        format!("{in_label} {} / {out_part}", current.input_tokens),
    ];
    if status.cache_hit_on() {
        segments.push(format!("{cache_label} {hit}%"));
    }
    if status.session_total_on() {
        segments.push(format!("{session_label} {}", session.total_tokens()));
    }
    if timing.turn_ms > 0 {
        let tools = if timing.tool_ms > 0 {
            format!(" (tools {})", fmt_duration(timing.tool_ms))
        } else {
            String::new()
        };
        segments.push(format!("turn {}{tools}", fmt_duration(timing.turn_ms)));
    }
    if timing.session_ms > 0 {
        segments.push(format!("ran {}", fmt_duration(timing.session_ms)));
    }
    if status.cost_on() {
        if let Some((price_in, price_out, price_cache_read, price_cache_write)) = price {
            let sides = PriceSides {
                input: price_in,
                output: price_out,
                cache_read: price_cache_read,
                cache_write: price_cache_write,
            };
            let turn_cost = estimate_cost(current, &sides);
            let session_cost = estimate_cost(session, &sides);
            segments.push(format!(
                "{} req / {} session",
                fmt_cost(turn_cost),
                fmt_cost(session_cost)
            ));
        }
    }
    format!("[{}]", segments.join(" · "))
}

/// The four USD-per-Mtok sides a cost estimate can charge, in catalog order.
/// Unset cache sides fall back to `input` in the estimate — the honest
/// full-price baseline rather than a guessed discount ratio.
#[derive(Debug, Clone, Copy)]
struct PriceSides {
    input: f64,
    output: f64,
    cache_read: Option<f64>,
    cache_write: Option<f64>,
}

/// Cost estimate at USD-per-Mtok [`PriceSides`]. The billed input
/// (`context_input_tokens`, the sum of all three input axes) splits three
/// ways: non-cached input at the input price, cache reads at the cache-read
/// price, cache creations at the cache-write price — unset cache sides fall
/// back to the input price, which reproduces the old full-price estimate
/// exactly. The "req" label on the per-side segment is deliberate:
/// `latest_turn` covers only the last API request of a turn (tool loops
/// issue several), while "session" sums every request via the cumulative
/// tracker.
fn estimate_cost(usage: &TokenUsage, sides: &PriceSides) -> f64 {
    let billed_input = u64::from(usage.context_input_tokens());
    let uncached = billed_input
        .saturating_sub(u64::from(usage.cache_read_input_tokens))
        .saturating_sub(u64::from(usage.cache_creation_input_tokens));
    let read_price = sides.cache_read.unwrap_or(sides.input);
    let write_price = sides.cache_write.unwrap_or(sides.input);
    (uncached as f64 * sides.input
        + u64::from(usage.cache_read_input_tokens) as f64 * read_price
        + u64::from(usage.cache_creation_input_tokens) as f64 * write_price
        + u64::from(usage.output_tokens) as f64 * sides.output)
        / 1_000_000.0
}

/// Render a USD cost with the precision its magnitude deserves.
fn fmt_cost(cost: f64) -> String {
    if cost >= 0.01 {
        format!("${cost:.2}")
    } else if cost > 0.0 {
        format!("${cost:.4}")
    } else {
        "$0".to_string()
    }
}

/// Compact wall time: milliseconds under a second, then one decimal for
/// seconds, then whole minutes/hours — enough precision to compare turns
/// without a column that jumps width.
#[must_use]
pub(crate) fn fmt_duration(ms: u64) -> String {
    if ms < 1_000 {
        return format!("{ms}ms");
    }
    let seconds = ms / 1_000;
    if seconds < 60 {
        // Integer tenths keep the format exact (no float rounding surprises).
        return format!("{seconds}.{}s", (ms % 1_000) / 100);
    }
    let minutes = seconds / 60;
    if minutes < 60 {
        return format!("{minutes}m{:02}s", seconds % 60);
    }
    let hours = minutes / 60;
    format!("{hours}h{:02}m", minutes % 60)
}

/// Assemble the per-turn context both hosts inject (§26 P1): mission reminder,
/// mode contract, the todo ledger's projection, and a workspace-drift note.
/// Everything here is a per-turn projection — set, never persisted — so the
/// task block survives compaction by being rebuilt every turn rather than
/// living in the transcript.
pub(crate) fn build_turn_context(
    state: &SessionShared,
    missions: &[Mission],
    has_user_input: bool,
    request: &str,
) -> Option<String> {
    let mission_section = turn_reminder_with_input(missions, has_user_input);
    // C-1 mode segment: the session's permission mode carries its own contract
    // (plan token-frugal / spec research-first / loop autonomous drive).
    let mode_section = mode_prompt_segment(&crate::storage::lock_state(state).mode);
    let task_section = task_ledger_section(state);
    // §27 P3 reminder controller: optional reminders are silent by default,
    // priority-ordered and capped per turn. Core sections above always ride;
    // these compete for the remaining slots, so a noisy turn cannot stack
    // every advisory at once.
    let optional = optional_reminders(state);
    // §27 P1 T3: full text of the constraint sections this request matches.
    // Recomputed every turn on purpose — turn context never persists into the
    // transcript, so last turn's hits are invisible to this turn's model.
    let on_demand = on_demand_constraints(state, request);
    // §41: today's journal tail when `inject_today_head` opts in — the
    // cross-session same-day continuity knob (default off; the journal is
    // the operator's file, never context stuffing unless asked).
    let journal_head = {
        let cwd = std::env::current_dir().unwrap_or_default();
        let settings = crate::journal::settings_for(&cwd);
        crate::journal::today_tail(&settings, 8, 1_500)
    };
    let sections: Vec<String> = [
        mission_section,
        mode_section.map(str::to_string),
        task_section,
        optional,
        on_demand,
        journal_head,
    ]
    .into_iter()
    .flatten()
    .collect();
    (!sections.is_empty()).then(|| sections.join("\n\n"))
}

/// Arm the per-turn context projection on a runtime (§26/§27): mission
/// reminder, mode contract, task ledger, optional reminders, and the §27 T3
/// on-demand constraints matched against `request`. Every host that drives a
/// turn goes through here (REPL/TUI/ACP/one-shot/worker), so the injected
/// context cannot drift between surfaces. Disarm with
/// [`disarm_turn_context`] when the turn ends. Generic over the client and
/// executor because the TUI drives a polymorphic runtime; the projection
/// itself only reads the shared state.
pub(crate) fn arm_turn_context<C, E>(
    state: &SessionShared,
    runtime: &mut runtime::ConversationRuntime<C, E>,
    request: &str,
    has_user_input: bool,
) where
    C: runtime::ApiClient,
    E: runtime::ToolExecutor,
{
    let missions_root = crate::storage::sessions_dir().join("missions");
    let missions = runtime::MissionLedger::load(&missions_root).list();
    let merged = build_turn_context(state, &missions, has_user_input, request);
    runtime.set_turn_context(merged);
    // D1.2 mid-turn half: arm the token guard with the single active
    // mission's remaining budget (uncapped when there is none).
    runtime.set_turn_token_budget(turn_token_budget(&missions));
}

/// Clear the per-turn projection after a turn (§26 P1: set, never persisted).
pub(crate) fn disarm_turn_context<C, E>(runtime: &mut runtime::ConversationRuntime<C, E>)
where
    C: runtime::ApiClient,
    E: runtime::ToolExecutor,
{
    runtime.set_turn_context(None);
    runtime.set_turn_token_budget(None);
}

/// Optional per-turn reminders (§27 P3), capped to [`MAX_OPTIONAL_REMINDERS`]
/// after priority ordering. Each entry is gated by its own predicate and
/// cooldown ledger; the cap is the last line of defense, so even three
/// simultaneously-armed advisories inject at most two.
const MAX_OPTIONAL_REMINDERS: usize = 2;

fn optional_reminders(state: &SessionShared) -> Option<String> {
    let sections: Vec<String> = [
        deferred_tools_reminder(state),
        recent_work_section(state),
        workspace_drift_note(state),
        // §40 P2: promotion candidates ride last — the least urgent source,
        // so a busy turn drops them before any operational advisory.
        crate::promotion::promotion_reminder(state),
    ]
    .into_iter()
    .flatten()
    .take(MAX_OPTIONAL_REMINDERS)
    .collect();
    (!sections.is_empty()).then(|| sections.join("\n\n"))
}

/// §27 P2/P3: one-shot reminder that MCP discovery is deferred. Predicated on
/// the session's toolset crossing the deferral threshold; the cooldown ledger
/// (`tools_reminder_shown`) keeps it to a single injection per session.
fn deferred_tools_reminder(state: &SessionShared) -> Option<String> {
    let mut guard = crate::storage::lock_state(state);
    if !guard.deferred_tools_active || guard.tools_reminder_shown {
        return None;
    }
    guard.tools_reminder_shown = true;
    Some(
        "Tool discovery is deferred for this session: MCP tools beyond the native core \
         are not listed in the toolset. Call search_tools(query) to materialize a tool's \
         full definition before calling it."
            .to_string(),
    )
}

/// §27 P1: the request-driven full text of workspace constraint sections.
/// Silent when the request is empty (a pure continuation turn) or matches
/// nothing — the T1 index already advertises every section. §45 P0 (B4):
/// matched sections are recorded into the session hit ledger, and prior
/// entries gain a mild selection prior — a section that kept matching is
/// evidence of active relevance, never fabricated relevance.
fn on_demand_constraints(state: &SessionShared, request: &str) -> Option<String> {
    if request.trim().is_empty() {
        return None;
    }
    let cwd = std::env::current_dir().ok()?;
    let ledger = {
        let guard = crate::storage::lock_state(state);
        guard.t3_section_hits.clone()
    };
    let (rendered, keys) = runtime::load_on_demand_constraints_with_hits(cwd, request, &ledger)?;
    {
        let mut guard = crate::storage::lock_state(state);
        for key in keys {
            *guard.t3_section_hits.entry(key).or_insert(0) += 1;
        }
    }
    Some(rendered)
}

/// The todo ledger's projection (§26 P1.5): carried into every turn's context
/// so the model sees its task list even after compaction folded the transcript
/// where the list was written. `None` when nothing has been written.
fn task_ledger_section(state: &SessionShared) -> Option<String> {
    crate::storage::lock_state(state)
        .todo
        .render()
        .map(|rendered| {
            format!(
                "Task ledger (runtime projection, survives compaction; update via todo_write):\n{rendered}"
            )
        })
}

/// Build, push, and render one brief turn digest (§26 P2.7). Shared by every
/// host so the record ledger cannot drift between surfaces: the record is
/// always pushed into the session state, and the rendered text is returned
/// for the host to display however its surface demands. `None` when the mode
/// is `off`, the turn produced no summary (a failure before any response),
/// or the digest folds to nothing.
///
/// The rendering is returned rather than printed so non-terminal hosts (ACP)
/// can push the record while keeping their stdout contract (JSON-RPC purity)
/// intact.
pub(crate) fn record_turn_summary(
    state: &SessionShared,
    request: &str,
    turn_summary: Option<&runtime::TurnSummary>,
) -> Option<String> {
    let mode = provider::config::load_merged_settings(
        &crate::slash::cwd_dir(),
        &crate::storage::home_dir(),
    )
    .summary
    .mode();
    if mode == provider::TurnSummaryMode::Off {
        return None;
    }
    let turn_summary = turn_summary?;
    let tasks = crate::storage::lock_state(state)
        .todo
        .export_state()
        .unwrap_or_default();
    let record = runtime::build_brief_record(request, turn_summary, &tasks, runtime::epoch_ms());
    let rendered = runtime::render_brief(&record);
    runtime::push_record(
        &mut crate::storage::lock_state(state).turn_summaries,
        record,
    );
    (!rendered.is_empty()).then_some(rendered)
}

/// REPL/TUI wrapper: push the digest record and print the rendered line.
pub(crate) fn emit_turn_summary(
    state: &SessionShared,
    request: &str,
    turn_summary: Option<&runtime::TurnSummary>,
) {
    if let Some(rendered) = record_turn_summary(state, request, turn_summary) {
        println!("{rendered}");
    }
}

/// Recent-work section (§26 P2.8): a restored session's summaries are injected
/// once into the first turn context, then the pending flag clears. Live turns
/// and `/effort` rebuilds never re-inject — the transcript already holds those
/// facts, so repeating them would only burn tokens.
fn recent_work_section(state: &SessionShared) -> Option<String> {
    let mut guard = crate::storage::lock_state(state);
    if !guard.turn_summaries_inject_pending {
        return None;
    }
    guard.turn_summaries_inject_pending = false;
    runtime::recent_section(&guard.turn_summaries)
}

/// Compare the workspace-context inventory against the last turn's baseline
/// (§26 P1.6). The session's first turn establishes the baseline silently; a
/// later turn whose AGENTS/rules/memory/git drifted gets one short note naming
/// what changed, so a startup snapshot is never mistaken for live truth.
fn workspace_drift_note(state: &SessionShared) -> Option<String> {
    let cwd = std::env::current_dir().ok()?;
    let inventory = runtime::workspace_context_inventory(&cwd, crate::storage::home_dir()).ok()?;
    let mut guard = crate::storage::lock_state(state);
    let note = guard.context_inventory.as_ref().and_then(|baseline| {
        runtime::inventory_changes(baseline, &inventory).map(|changes| {
            format!(
                "Workspace context changed since the last turn ({changes}). Anything \
                     read at session start (AGENTS, rules, memory, git status) may be \
                     stale; re-read what the current task depends on."
            )
        })
    });
    guard.context_inventory = Some(inventory);
    note
}

/// The notice for a turn stopped by a budget (KI-015): `None` when the turn
/// ended on its own. Loud on purpose — three real sessions ended this way and
/// were read as a hang, because the only sign was a muted line.
#[must_use]
pub(crate) fn budget_stop_notice(stop: TurnStop) -> Option<String> {
    match stop {
        TurnStop::Completed => None,
        TurnStop::StepBudget { max } => Some(format!(
            "{} step budget used up ({max}/{max}): the turn stopped here. Finished work is saved, \
             the task may be unfinished. Reply \"continue\" to resume from this point, or raise \
             the budget with [turn] max_iterations.",
            glyphs::STOPPED
        )),
        TurnStop::TokenBudget { budget } => Some(format!(
            "{} turn token budget used up ({budget} tokens): the turn stopped here. Finished \
             work is saved, the task may be unfinished. Send a follow-up, or raise the mission \
             budget.",
            glyphs::STOPPED
        )),
    }
}

/// The stable machine-readable name for how a turn ended, carried on the
/// JSONL `done` event as `stop` (KI-015). `stop_reason` there keeps its ACP
/// vocabulary, where every limit maps to `max_tokens`; `stop` says which one.
#[must_use]
pub(crate) fn stop_kind(stop: TurnStop) -> &'static str {
    match stop {
        TurnStop::Completed => "completed",
        TurnStop::StepBudget { .. } => "step_budget",
        TurnStop::TokenBudget { .. } => "token_budget",
    }
}

/// Run one interactive turn: stream events to the terminal, abort on Ctrl+C,
/// and auto-save the session afterwards. On a real terminal the turn runs
/// docked (§35 P0): a pinned three-row viewport keeps input, queue, and
/// status alive while output scrolls above it. Pipes and tests take the
/// plain renderer.
///
/// Returns a [`TurnOutcome`] the task loop verifies against; the failure is
/// rendered here so callers can keep running.
pub(crate) async fn run_turn_interactive(
    state: &SessionShared,
    runtime: &mut AgentRuntime,
    input_text: &str,
    prompter: Option<&mut dyn PermissionPrompter>,
    env: DockEnv<'_>,
) -> io::Result<TurnOutcome> {
    // The dock needs a real terminal AND the user's consent: the
    // `[settings] dock_enabled` knob turns it off and restores the plain
    // scrolling renderer.
    let settings =
        crate::settings::Settings::load(&crate::slash::cwd_dir(), &crate::storage::home_dir());
    if crate::dock::dock_available() && settings.dock_enabled {
        return run_turn_docked(state, runtime, input_text, prompter, env).await;
    }
    run_turn_interactive_in(state, runtime, input_text, prompter, Sink::Plain, None).await
}

/// The docked turn: own the terminal for the duration, keep the keyboard
/// live, and route output through the dock.
async fn run_turn_docked(
    state: &SessionShared,
    runtime: &mut AgentRuntime,
    input_text: &str,
    prompter: Option<&mut dyn PermissionPrompter>,
    mut env: DockEnv<'_>,
) -> io::Result<TurnOutcome> {
    let window = runtime.compaction().context_window_tokens;
    let status = crate::dock::initial_status(state, window);
    let keymap = Keymap::load(&crate::slash::cwd_dir(), &crate::storage::home_dir());
    // The `[settings]` dock knobs (dock_hints / dock_status) shape the
    // layout; `dock_enabled = false` never reaches this fn (the dispatcher
    // above falls back to plain).
    let settings =
        crate::settings::Settings::load(&crate::slash::cwd_dir(), &crate::storage::home_dir());
    let layout = dock::DockLayout {
        status: settings.dock_status,
        hints: settings.dock_hints,
    };
    let mut session = match dock::DockSession::begin(status, keymap, layout) {
        Ok(session) => session,
        // The dock could not take the terminal (setup race); the plain
        // renderer with its own SIGINT listener is the fallback. The note
        // matters: a silent fallback reads as "the dock is broken" from the
        // outside.
        Err(_) => {
            eprintln!("· dock unavailable this turn; plain renderer");
            return run_turn_interactive_in(
                state,
                runtime,
                input_text,
                prompter,
                Sink::Plain,
                None,
            )
            .await;
        }
    };
    let handle = session.handle();
    // ask_user's questioner is baked into the runtime at build time; the
    // active-dock slot lets it suspend/resume without a runtime rebuild.
    let _active = dock::ActiveDock::set(handle.clone());
    let cancel = CancellationToken::new();
    // SIGINT still fires while the dock is suspended around a cooked prompt.
    let _sigint = AbortGuard(tokio::spawn({
        let cancel = cancel.clone();
        async move {
            let _ = tokio::signal::ctrl_c().await;
            cancel.cancel();
        }
    }));
    let mailbox = SteerMailbox::default();
    runtime.set_steer_mailbox(mailbox.clone());
    if let Some(model) = env.model.as_deref_mut() {
        model.begin_turn();
    }
    // Permission prompts and ask_user questions read stdin in cooked mode;
    // the wrapper suspends the dock around each one so nothing competes for
    // keystrokes.
    let mut prompter_cell = prompter;
    let mut wrapped = prompter_cell.take().map(|inner| dock::DockedPrompter {
        inner,
        handle: handle.clone(),
    });
    let prompter_ref: Option<&mut dyn PermissionPrompter> = wrapped
        .as_mut()
        .map(|wrapper| wrapper as &mut dyn PermissionPrompter);
    let mut turn_future = Box::pin(run_turn_interactive_in(
        state,
        runtime,
        input_text,
        prompter_ref,
        Sink::Dock(handle.clone()),
        Some(cancel.clone()),
    ));
    let mut ticker = tokio::time::interval(Duration::from_millis(150));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let outcome = loop {
        tokio::select! {
            biased;
            maybe_event = session.recv() => {
                let Some(event) = maybe_event else {
                    // The reader died (stdin closed): interrupt like Ctrl+C.
                    cancel.cancel();
                    continue;
                };
                match handle.handle_event(event) {
                    dock::DockKey::Edit => handle.redraw(),
                    dock::DockKey::Cancel => {
                        handle.set_note("interrupting…");
                        cancel.cancel();
                    }
                    dock::DockKey::Queue => {
                        let draft = handle.draft();
                        match env.model.as_deref_mut() {
                            Some(model) => {
                                if model.enqueue(&draft) {
                                    handle.take_draft();
                                    let waiting = model.queue().len();
                                    handle.set_note(&format!("queued · {waiting} waiting"));
                                } else {
                                    handle.set_note("follow-up queue is full");
                                }
                            }
                            None => handle.set_note("no follow-up queue in this context"),
                        }
                    }
                    dock::DockKey::Held => {
                        let draft = handle.take_draft();
                        match env.captured.as_deref_mut() {
                            Some(captured) => {
                                captured.push(draft);
                                handle.set_note("command runs after the turn");
                            }
                            None => handle.set_note("commands cannot be captured here"),
                        }
                    }
                    dock::DockKey::Steer => {
                        let draft = handle.take_draft();
                        mailbox.push(draft);
                        handle.add_steered();
                    }
                }
            }
            _ = ticker.tick() => {
                handle.refresh(|status| {
                    dock::pull_status(status, state, env.model.as_deref(), env.jobs);
                });
            }
            res = &mut turn_future => break res,
        }
    };
    // The pinned future holds the runtime borrow; drop it before touching
    // the runtime again.
    drop(turn_future);
    if let Some(model) = env.model.as_deref_mut() {
        model.end_turn();
        // Steers the turn never consumed join the follow-up queue (TUI
        // parity: pi's "child completed before consuming steering" recovery).
        for text in mailbox.drain() {
            model.enqueue(&text);
        }
    }
    runtime.set_steer_mailbox(SteerMailbox::default());
    session.end();
    outcome
}

/// The turn body: stream events through `sink`, auto-save, and produce the
/// outcome. `cancel` comes from the dock's key loop; `None` arms the
/// historical SIGINT listener (cooked mode, plain renderer).
async fn run_turn_interactive_in(
    state: &SessionShared,
    runtime: &mut AgentRuntime,
    input_text: &str,
    prompter: Option<&mut dyn PermissionPrompter>,
    sink: Sink,
    cancel: Option<CancellationToken>,
) -> io::Result<TurnOutcome> {
    let mut _listener_guard: Option<AbortGuard> = None;
    let cancel = match cancel {
        Some(token) => token,
        None => {
            let token = CancellationToken::new();
            // Bound to a name (not `_`) so it lives until the function returns; the
            // guard then aborts the listener on every exit path, including the `?`
            // early-returns below that would otherwise skip an explicit abort.
            _listener_guard = Some(AbortGuard(tokio::spawn({
                let cancel = token.clone();
                async move {
                    let _ = tokio::signal::ctrl_c().await;
                    cancel.cancel();
                }
            })));
            token
        }
    };

    let window = runtime.compaction().context_window_tokens;
    let mut turn = TurnRenderer::with_sink(state.clone(), sink, window);
    turn.phase_tick("Thinking");
    // §41: the turn lifecycle fires from this single funnel so every host
    // (REPL/TUI/docked/piped) emits the same events. The bus re-resolves the
    // config once per turn — the same one-read-per-turn cost the journal and
    // the promotion reminders already pay — so a hot-reloaded [hooks] table
    // applies from the next turn.
    let hooks = crate::hooks::HookBus::for_cwd(&crate::slash::cwd_dir());
    hooks.turn_started(input_text);

    // D1.3 mission reminder: projected onto this turn by
    // [`arm_turn_context`] (§26 P1, one assembly for every host). The
    // missions_root stays loaded here for the attribution pass below.
    let missions_root = crate::storage::sessions_dir().join("missions");
    // §26 P0: an autopilot nudge is an explicit continuation (same request,
    // goal_continue still applies); any other non-empty input makes missions
    // background context for this turn.
    let nudge_mission_id = continue_nudge_mission_id(input_text);
    let has_user_input = !input_text.trim().is_empty() && nudge_mission_id.is_none();
    // §26 P1: the per-turn projection (mission reminder, mode contract, task
    // ledger, workspace drift) is assembled in one place and shared with every
    // host, so no two surfaces can drift.
    arm_turn_context(state, runtime, input_text, has_user_input);
    let mut notify = |event: &AgentEvent| turn.render(event);
    let result = runtime
        .run_turn_with_blocks(
            expand_attachments(input_text),
            prompter,
            &mut notify,
            &cancel,
        )
        .await;
    disarm_turn_context(runtime);

    // Auto-account the finished turn against the single active mission
    // (§11.3). Success only: a failed turn is not productive work, so it must
    // not reset a blocked streak or advance the turn budget. `turn_usage` is
    // this turn's own spend — the ledger debits per turn, so a session
    // cumulative here would re-bill every earlier turn (review, 2026-11-27).
    if let Ok(summary) = &result {
        let tokens = u64::from(summary.turn_usage.input_tokens)
            .saturating_add(u64::from(summary.turn_usage.output_tokens));
        if let Some(attention) =
            auto_record_turn_attributed(&missions_root, tokens, nudge_mission_id)
        {
            turn.write(&format!(
                "{}\n",
                format!("· {attention}").with(turn.theme.muted())
            ));
        }
    }

    // §26 P2: keep a snapshot of the turn's tool facts for the brief digest
    // built after the outcome is decided (the match below consumes `result`).
    let turn_summary_for_record = result.as_ref().ok().cloned();
    let outcome = match result {
        Ok(summary) => {
            // `runtime_ms` already includes this turn (the runtime wrapper adds
            // it before handing the summary back).
            let timing = TurnTiming {
                turn_ms: summary.duration_ms,
                tool_ms: summary.tool_time_ms,
                session_ms: runtime.session().runtime_ms,
            };
            if turn.saw_text {
                turn.write("\n");
            } else {
                turn.phase_finish("Done");
            }
            if let Some(usage) = turn.last_usage {
                let cumulative = runtime.usage().cumulative_usage();
                let window = runtime.compaction().context_window_tokens;
                let price = display_price(state);
                // [status] toggles come from one merged config.toml read at the
                // turn boundary: no in-process cache of ProviderSettings exists,
                // and one stat+parse per finished turn is negligible next to
                // the round trip.
                let settings = provider::config::load_merged_settings(
                    &crate::slash::cwd_dir(),
                    &crate::storage::home_dir(),
                );
                // §24 P2: the ceiling shows only when the provider actually
                // stopped at it, so the plain `out N` stays quiet otherwise.
                let ceiling = turn
                    .hit_ceiling
                    .then(|| provider::config::configured_output_ceiling(&settings))
                    .flatten();
                let line = usage_line(
                    &usage,
                    &cumulative,
                    window,
                    price,
                    settings.status,
                    timing,
                    ceiling,
                );
                // All segments toggled off renders nothing, not a bare pair.
                if !line.is_empty() {
                    turn.write(&format!("{}\n", line.with(turn.theme.muted())));
                }
            }
            // KI-015: a budget stop is a state of its own. It used to be one
            // muted line, which read as the program going quiet.
            if let Some(notice) = budget_stop_notice(summary.stop) {
                turn.write(&format!("{}\n", notice.with(turn.theme.error())));
                hooks.budget_stopped(stop_kind(summary.stop));
            }
            hooks.turn_finished(true, Some(stop_kind(summary.stop)), false);
            TurnOutcome {
                ok: true,
                tool_errors: count_tool_errors(&summary.tool_results),
                conclusion: last_assistant_conclusion(&summary.assistant_messages),
                interrupted: false,
                error_class: None,
            }
        }
        Err(error) => {
            // R2: classification comes from the structured kind — no more
            // string-matching the rendered message for "cancelled".
            let interrupted = error.kind() == ErrorKind::Cancelled;
            turn.render_incomplete();
            if turn.spinner_active {
                if interrupted {
                    turn.phase_stop("Interrupted");
                } else {
                    turn.phase_fail("Turn failed");
                }
            } else {
                turn.write("\n");
            }
            if interrupted {
                turn.write(&format!(
                    "{}\n",
                    "turn interrupted; the transcript stays consistent - give the next instruction or /exit to quit"
                        .with(turn.theme.muted())
                ));
            } else {
                turn.write(&format!(
                    "{}\n",
                    format!("{} {error}", glyphs::FAILED).with(turn.theme.error())
                ));
                // If the error carries a human-readable suggestion (common
                // failure modes like auth errors, rate limits, connection
                // issues), surface it as a muted hint so users know what to
                // try next without having to parse a raw status code.
                if let Some(hint) = error.hint() {
                    turn.write(&format!(
                        "{}\n",
                        format!("  hint: {hint}").with(turn.theme.muted())
                    ));
                } else {
                    // No specific suggestion attached: fall back to the generic
                    // triage line so a failure never dead-ends.
                    turn.write(&format!(
                        "{}\n",
                        "  hint: check the API key / proxy (hf doctor), or switch endpoint: /provider NAME [MODEL]"
                            .with(turn.theme.muted())
                    ));
                }
            }
            // Archive the compaction's dropped region before the snapshot
            // overwrites the transcript (the snapshot is the only other copy).
            crate::storage::archive_pending(state, runtime);
            if let Ok(path) = save_session_async(state, runtime.session()).await {
                turn.write(&format!(
                    "{}\n",
                    format!("· session saved to {}", path.display()).with(turn.theme.muted())
                ));
            }
            hooks.turn_finished(false, None, interrupted);
            return Ok(TurnOutcome {
                ok: false,
                tool_errors: 0,
                conclusion: None,
                interrupted,
                error_class: Some(error.kind()),
            });
        }
    };

    // §26 P2.7: a brief, deterministic digest of this turn, printed before
    // the save so it is visible and inspectable. `off` skips; `detailed`
    // currently uses the brief projection (model polish is a later phase).
    emit_turn_summary(state, input_text, turn_summary_for_record.as_ref());

    // Archive before the snapshot: compaction dropped the region in memory and
    // the save below makes the compacted transcript the only copy.
    crate::storage::archive_pending(state, runtime);
    // Silent-save discipline: a successful turn saves without a line (the
    // path is knowable via /status, /sessions and the exit resume hint); only
    // a failed save earns a warning, because that is the anomaly.
    if let Err(error) = save_session_async(state, runtime.session()).await {
        turn.write(&format!(
            "{}\n",
            format!("· session save failed: {error}").with(turn.theme.error())
        ));
    }
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::{build_turn_context, settle_ready, StreamingMarkdown};

    #[test]
    fn turn_context_carries_the_task_ledger_and_one_drift_note() {
        let state: crate::storage::SessionShared = std::sync::Arc::new(std::sync::Mutex::new(
            crate::storage::SessionState::default(),
        ));
        // Nothing written and no missions: the first call only establishes the
        // workspace baseline, silently.
        assert_eq!(build_turn_context(&state, &[], true, ""), None);

        // The ledger's projection rides every turn once something is written.
        crate::storage::lock_state(&state)
            .todo
            .write(r#"{"todos":[{"content":"fix parser","status":"in_progress"}]}"#)
            .expect("seed ledger");
        let context = build_turn_context(&state, &[], true, "").expect("task section");
        assert!(context.contains("Task ledger"), "{context}");
        assert!(context.contains("fix parser"), "{context}");

        // A drifted baseline yields exactly one note naming the label; the
        // refreshed baseline silences the next turn.
        let cwd = std::env::current_dir().expect("cwd");
        let mut baseline = runtime::workspace_context_inventory(&cwd, crate::storage::home_dir())
            .expect("inventory");
        if let Some(entry) = baseline.iter_mut().find(|entry| entry.label == "git") {
            entry.hash ^= 1;
        }
        crate::storage::lock_state(&state).context_inventory = Some(baseline);
        let note = build_turn_context(&state, &[], true, "").expect("drift note");
        assert!(note.contains("Workspace context changed"), "{note}");
        assert!(note.contains("git"), "{note}");
        let next = build_turn_context(&state, &[], true, "").expect("task section");
        assert!(!next.contains("Workspace context changed"), "{next}");
        assert!(next.contains("Task ledger"), "{next}");
    }

    /// §26 P2.8: restored-session summaries inject exactly once, gated by the
    /// pending flag. Live turns keep the flag down, so a transcript that
    /// already holds these facts never pays for them twice; an armed flag with
    /// an empty ledger still clears (a restored session that never recorded).
    #[test]
    fn recent_work_injects_once_from_the_pending_flag_then_goes_silent() {
        let state: crate::storage::SessionShared = std::sync::Arc::new(std::sync::Mutex::new(
            crate::storage::SessionState::default(),
        ));
        // Records without the pending flag are silent.
        crate::storage::lock_state(&state).turn_summaries = vec![runtime::TurnSummaryRecord {
            at: 1,
            goal: "fix the parser bug".to_string(),
            changed: vec!["src/parser.rs".to_string()],
            commands: vec!["cargo test (ok)".to_string()],
            open: Vec::new(),
            next: "all green".to_string(),
        }];
        assert_eq!(super::recent_work_section(&state), None);

        // Arming the flag (the session-restore path) rides the turn context
        // exactly once; the next turn never repeats it.
        crate::storage::lock_state(&state).turn_summaries_inject_pending = true;
        let context = build_turn_context(&state, &[], true, "").expect("recent work rides");
        assert!(context.contains("fix the parser bug"), "{context}");
        let next = build_turn_context(&state, &[], true, "");
        assert!(
            !next
                .as_deref()
                .is_some_and(|text| text.contains("fix the parser bug")),
            "recent work must not re-inject: {next:?}"
        );

        // Armed flag with an empty ledger: clears silently, injects nothing.
        {
            let mut guard = crate::storage::lock_state(&state);
            guard.turn_summaries_inject_pending = true;
            guard.turn_summaries.clear();
        }
        assert_eq!(super::recent_work_section(&state), None);
        assert!(
            !crate::storage::lock_state(&state).turn_summaries_inject_pending,
            "the pending flag must clear even when nothing renders"
        );
    }

    #[test]
    fn deferred_tools_reminder_fires_once_then_stays_silent() {
        let state: crate::storage::SessionShared = std::sync::Arc::new(std::sync::Mutex::new(
            crate::storage::SessionState::default(),
        ));
        {
            let mut guard = crate::storage::lock_state(&state);
            guard.deferred_tools_active = true;
            guard
                .todo
                .write(r#"{"todos":[{"content":"x","status":"pending"}]}"#)
                .expect("seed");
        }
        let first = build_turn_context(&state, &[], true, "").expect("reminder rides");
        assert!(first.contains("search_tools"), "{first}");
        // Cooldown ledger: the second turn stays silent about discovery.
        let second = build_turn_context(&state, &[], true, "").expect("task section");
        assert!(!second.contains("search_tools"), "{second}");
    }

    #[test]
    fn optional_reminders_cap_at_two_even_when_three_are_armed() {
        let state: crate::storage::SessionShared = std::sync::Arc::new(std::sync::Mutex::new(
            crate::storage::SessionState::default(),
        ));
        // Arm all three optional advisories: deferred discovery, recent work,
        // and workspace drift.
        {
            let mut guard = crate::storage::lock_state(&state);
            guard.deferred_tools_active = true;
            guard
                .todo
                .write(r#"{"todos":[{"content":"x","status":"pending"}]}"#)
                .expect("seed ledger");
            guard.turn_summaries.push(runtime::TurnSummaryRecord {
                at: 1,
                goal: "did things".to_string(),
                changed: Vec::new(),
                commands: Vec::new(),
                open: Vec::new(),
                next: String::new(),
            });
            guard.turn_summaries_inject_pending = true;
        }
        let cwd = std::env::current_dir().expect("cwd");
        let mut baseline = runtime::workspace_context_inventory(&cwd, crate::storage::home_dir())
            .expect("inventory");
        if let Some(entry) = baseline.iter_mut().find(|entry| entry.label == "git") {
            entry.hash ^= 1;
        }
        crate::storage::lock_state(&state).context_inventory = Some(baseline);

        let first = build_turn_context(&state, &[], true, "").expect("reminders ride");
        assert!(first.contains("search_tools"), "priority 1: {first}");
        assert!(first.contains("Recent work"), "priority 2: {first}");
        // The cap drops the lowest-priority advisory this turn.
        assert!(
            !first.contains("Workspace context changed"),
            "capped: {first}"
        );

        // Both one-shot advisories are consumed; the capped drift note was
        // dropped (its baseline refreshed during the first call), so the next
        // turn carries only the core task ledger.
        let second = build_turn_context(&state, &[], true, "").expect("task section");
        assert!(!second.contains("search_tools"));
        assert!(!second.contains("Recent work"));
        assert!(!second.contains("Workspace context changed"));
        assert!(second.contains("Task ledger"), "{second}");
    }

    #[test]
    fn settle_waits_for_a_blank_line_and_includes_it() {
        // No blank line yet: everything stays live.
        assert_eq!(settle_ready("hello wor"), None);
        assert_eq!(settle_ready("first line\nstill first"), None);
        // A blank line settles everything up to and including it.
        assert_eq!(settle_ready("para one\n\n"), Some("para one\n\n".len()));
        // Only the LAST boundary counts; later live text rides along unsettled.
        let pending = "para one\n\npara two still grow";
        assert_eq!(settle_ready(pending), Some("para one\n\n".len()));
    }

    #[test]
    fn an_open_fence_keeps_the_whole_tail_live() {
        // The blank line inside an unclosed fence is not a block boundary.
        let fenced = "intro\n\n```rust\nfn a() {}\n\nstill inside";
        assert_eq!(settle_ready(fenced), None);
        // Once the fence closes and a blank line follows, settling resumes.
        let closed = "intro\n\n```rust\nfn a() {}\n```\n\ntail";
        assert_eq!(
            settle_ready(closed),
            Some("intro\n\n```rust\nfn a() {}\n```\n\n".len())
        );
    }

    #[test]
    fn tilde_fences_are_boundaries_too_and_cjk_is_safe() {
        let pending = "段落一\n\n~~~\ncode\n";
        assert_eq!(settle_ready(pending), Some("段落一\n\n".len()));
    }

    #[test]
    fn streamer_hands_out_settled_blocks_in_order_and_keeps_the_tail() {
        let mut stream = StreamingMarkdown::default();
        // Grow a first paragraph across deltas: nothing settles until the
        // blank line arrives.
        assert_eq!(stream.push_delta("Hel"), None);
        assert_eq!(stream.push_delta("lo\n\n"), Some("Hello\n\n".to_string()));
        // A fenced block stays live across its internal blank line...
        assert_eq!(stream.push_delta("```sh\nls\n\nmore"), None);
        assert_eq!(stream.live_tail(), "```sh\nls\n\nmore");
        // ...and settles once closed plus a trailing blank line.
        assert_eq!(
            stream.push_delta("\n```\n\nafter"),
            Some("```sh\nls\n\nmore\n```\n\n".to_string())
        );
        assert_eq!(stream.live_tail(), "after");
        // Clear drops the tail (handled by stop/incomplete).
        stream.clear();
        assert_eq!(stream.live_tail(), "");
    }
}
