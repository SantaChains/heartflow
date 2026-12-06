//! The turn dock (§35 P0): while a turn runs, the REPL keeps a three-row
//! inline viewport pinned to the bottom of the screen — a blank gap row, a
//! rule+status row, the live input row, and a hint row — while turn output
//! is inserted into the history region above through a DECSTBM scroll
//! region (§39, the codex insert_history mechanism): the dock rows are
//! never written through, so output, status, and input stay three distinct
//! zones. The keyboard stays live for the
//! whole turn: typed text goes into the dock's draft, Enter queues it as a
//! follow-up (the loop top's `deliver_queued_injection` picks it up),
//! Ctrl+S steers it into the running turn at the next iteration boundary,
//! and the interrupt key cancels. Slash lines typed mid-turn are captured
//! and re-fed to the REPL loop once the turn settles — commands never run
//! as prompts.
//!
//! Terminal ownership follows the editor's rules: raw mode plus bracketed
//! paste while the dock is up, kitty CSI push/pop on unix only, and a full
//! suspend (raw off, viewport erased, reader thread joined) around cooked
//! stdin consumers — permission prompts and `ask_user` questions — so
//! nothing competes for keystrokes.

use std::io::{self, IsTerminal, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::event::{DisableBracketedPaste, EnableBracketedPaste};
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, BeginSynchronizedUpdate, EndSynchronizedUpdate,
};
use crossterm::{cursor::MoveTo, cursor::Show, execute};
use ratatui::backend::CrosstermBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Widget};
use ratatui_textarea::{DataCursor, TextArea};
use tokio::sync::mpsc::UnboundedSender;

use crate::editor::display_col;
use crate::keymap::{Action, Keymap};
use crate::mascot::Mascot;
use crate::theme::{glyphs, Theme};
use crate::viewport_term::CompanionTerminal;

/// The reader's poll window: keys land within this and idle costs one poll.
const KEY_POLL: Duration = Duration::from_millis(100);
/// How long a transient note stays on the hint row.
const NOTE_TTL: Duration = Duration::from_secs(2);

/// One decision the dock's key handler produced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DockKey {
    /// The key edited the draft (or was inert); the dock redraws.
    Edit,
    /// Submit action on a plain draft: queue it as a follow-up.
    Queue,
    /// Submit or steer action on a `/`-prefixed draft: hold for the REPL
    /// loop. A command must never enter a prompt queue nor a live turn.
    Held,
    /// Steer action: send the draft into the running turn.
    Steer,
    /// Interrupt action (or Ctrl+C): cancel the running turn.
    Cancel,
}

/// What the status row shows. Pure data so the line renderer and the
/// mid-turn refreshes can be unit-tested without a terminal.
#[derive(Debug, Clone, Default)]
pub(crate) struct DockStatus {
    /// Spinner-phase label: "Thinking", "Tool 3: `bash`", "Response".
    pub(crate) phase: Option<String>,
    pub(crate) spinner_frame: usize,
    pub(crate) queue_len: usize,
    /// Unfinished and total plan-ledger items.
    pub(crate) todo_open: usize,
    pub(crate) todo_total: usize,
    /// Running background jobs as `(label, elapsed seconds)`.
    pub(crate) jobs: Vec<(String, u64)>,
    pub(crate) mode: String,
    pub(crate) web: String,
    pub(crate) effort: Option<String>,
    pub(crate) model: String,
    /// Last request's charged context tokens and the model window (0 =
    /// unknown; the percentage only renders with a window).
    pub(crate) ctx_tokens: Option<(u64, usize)>,
    /// Steers queued into the live turn.
    pub(crate) steered: usize,
    /// Characters of streamed reasoning so far this turn (§35 P0 thinking
    /// counter). The dock hides the raw stream — the folded-by-default
    /// posture `[settings] fold_thinking` already encodes — and shows the
    /// volume instead, so a long reasoning phase reads as progress rather
    /// than silence.
    pub(crate) thinking_chars: usize,
    /// When the currently running tool started (§39: per-tool live timing on
    /// the tool's own status line). `None` outside a tool call; cleared by
    /// the next generic phase change.
    pub(crate) tool_started: Option<Instant>,
    /// A transient note (queued #id, interrupting…); replaces the hint row.
    pub(crate) note: Option<String>,
}

impl DockStatus {
    /// Left-to-right status segments, each a self-contained string.
    #[must_use]
    pub(crate) fn segments(&self) -> Vec<String> {
        let mut parts = Vec::new();
        match &self.phase {
            Some(label) => {
                let mut label = label.clone();
                // §39: a running tool counts up live on its own line, to a
                // tenth of a second under a minute.
                if let Some(started) = self.tool_started {
                    let elapsed = started.elapsed();
                    let stamp = if elapsed.as_secs() < 60 {
                        format!(
                            "{}.{:01}s",
                            elapsed.as_secs(),
                            elapsed.subsec_millis() / 100
                        )
                    } else {
                        fmt_elapsed(elapsed.as_secs())
                    };
                    label.push_str(&format!(" · {stamp}"));
                }
                parts.push(format!("{} {label}", Mascot::busy_face(self.spinner_frame)));
            }
            None => parts.push(format!("{} idle", glyphs::DONE)),
        }
        if self.queue_len > 0 {
            parts.push(format!("queue {}", self.queue_len));
        }
        if self.steered > 0 {
            parts.push(format!("steered {}", self.steered));
        }
        if self.thinking_chars > 0 {
            parts.push(format!("thinking {}", fmt_count(self.thinking_chars)));
        }
        if self.todo_total > 0 {
            parts.push(format!(
                "todo {}/{}",
                self.todo_total - self.todo_open,
                self.todo_total
            ));
        }
        match self.jobs.len() {
            0 => {}
            1 => {
                let (label, secs) = &self.jobs[0];
                parts.push(format!("job {label} ({})", fmt_elapsed(*secs)));
            }
            n => {
                let longest = self.jobs.iter().map(|(_, secs)| *secs).max().unwrap_or(0);
                parts.push(format!("jobs {n} · longest {}", fmt_elapsed(longest)));
            }
        }
        if !self.mode.is_empty() {
            parts.push(self.mode.clone());
        }
        if !self.web.is_empty() && self.web != "on" {
            // `on` is the default posture; only deviations earn a segment.
            parts.push(format!("web {}", self.web));
        }
        if let Some(effort) = &self.effort {
            parts.push(format!("effort {effort}"));
        }
        if !self.model.is_empty() {
            parts.push(self.model.clone());
        }
        if let Some((tokens, window)) = self.ctx_tokens {
            if window > 0 {
                let pct = (tokens.min(u64::from(u32::MAX)) as f64 / window as f64 * 100.0) as u64;
                parts.push(format!("ctx {pct}%"));
            } else {
                parts.push(format!("ctx {tokens}"));
            }
        }
        parts
    }

    /// The hint row: a live transient note wins over the static hints.
    #[must_use]
    pub(crate) fn hint(&self) -> String {
        if let Some(note) = &self.note {
            return note.clone();
        }
        String::from("Enter queue · Ctrl+S steer · interrupt cancels · /command runs after")
    }
}

/// `42s` / `3m12s` / `1h04m` — the jobs segment's elapsed clock.
#[must_use]
pub(crate) fn fmt_elapsed(secs: u64) -> String {
    if secs < 60 {
        return format!("{secs}s");
    }
    if secs < 3600 {
        return format!("{}m{:02}s", secs / 60, secs % 60);
    }
    format!("{}h{:02}m", secs / 3600, (secs % 3600) / 60)
}

/// `980` / `1.2k` / `38k` — the thinking segment's character volume.
#[must_use]
pub(crate) fn fmt_count(chars: usize) -> String {
    if chars < 1000 {
        return format!("{chars}");
    }
    if chars < 10_000 {
        return format!(
            "{:.1}k",
            f64::from(u32::try_from(chars).unwrap_or(u32::MAX)) / 1000.0
        );
    }
    format!("{}k", chars / 1000)
}

/// Decide what one key press means for the dock. Pure so tests pin the
/// precedence: Ctrl+C always cancels, the keymap's submit/steer/interrupt
/// actions come next, everything else edits.
#[must_use]
pub(crate) fn decide(key: &KeyEvent, keymap: &Keymap) -> DockKey {
    if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
        return DockKey::Cancel;
    }
    match keymap.resolve(key) {
        Some(Action::Submit) => DockKey::Queue,
        Some(Action::SteerSubmit) => DockKey::Steer,
        Some(Action::Interrupt) => DockKey::Cancel,
        _ => DockKey::Edit,
    }
}

/// Whether the draft is a held slash command rather than a queued prompt.
/// A lone `/` or `//`-prefixed line is text, and so is any path-looking line
/// that merely contains a slash.
#[must_use]
pub(crate) fn is_held(draft: &str) -> bool {
    let trimmed = draft.trim();
    trimmed.len() > 1 && trimmed.starts_with('/') && !trimmed.starts_with("//")
}

struct DockSharedInner {
    terminal: Option<Terminal>,
    textarea: TextArea<'static>,
    status: DockStatus,
    keymap: Keymap,
    layout: DockLayout,
    /// Everything between suspend/resume: raw mode off, viewport erased, the
    /// reader thread joined. Prints go straight to the scrollback.
    suspended: bool,
    /// Line-buffered remainder of a partial write (streaming deltas that
    /// have not reached a newline yet).
    partial: String,
    reader: Option<std::thread::JoinHandle<()>>,
    reader_stop: Arc<AtomicBool>,
    note_at: Option<Instant>,
    key_tx: UnboundedSender<Event>,
}

type Terminal = CompanionTerminal<CrosstermBackend<io::Stdout>>;
type Shared = Arc<Mutex<DockSharedInner>>;
/// Split the buffered stream into complete lines, leaving the trailing
/// partial line in `buffer`. Pure so tests pin the batching (a multi-line
/// block keeps its line order — the dock's scroll-region insert relies on
/// it, and the old per-line overwrite bug hid exactly this ordering).
#[must_use]
pub(crate) fn complete_lines(buffer: &mut String) -> String {
    let mut batch = String::new();
    while let Some(pos) = buffer.find('\n') {
        let line = buffer.drain(..=pos).collect::<String>();
        batch.push_str(&line);
    }
    batch
}

/// The dock's four-row layout: gap (breathing room from output), rule +
/// status, input, hint. `show_status`/`show_hints` drop their rows, and the
/// rule/status merge into one line either way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DockLayout {
    pub(crate) status: bool,
    pub(crate) hints: bool,
}

impl DockLayout {
    /// Viewport rows the dock occupies with this layout.
    #[must_use]
    pub(crate) fn rows(self) -> u16 {
        1 // gap
            + u16::from(self.status)
            + 1 // input
            + u16::from(self.hints)
    }

    /// 0-based row of the input row inside the viewport.
    #[must_use]
    pub(crate) fn input_row(self) -> u16 {
        1 + u16::from(self.status)
    }
}

/// The status rule row: status segments in the accent colour, the rest of
/// the width filled with a muted `─` rule so output, status, and input read
/// as three distinct zones. Pure so tests pin the truncation and the fill.
#[must_use]
pub(crate) fn rule_status_line(status: &DockStatus, width: u16) -> Line<'static> {
    let theme = Theme::current();
    let mut text = status.segments().join(" · ");
    let max = usize::from(width).max(1);
    // Reserve one cell for the leading space and one for the rule joint.
    if text.chars().count() > max.saturating_sub(4) {
        let cut: String = text.chars().take(max.saturating_sub(6)).collect();
        text = format!("{cut}…");
    }
    let used = text.chars().count() + 1;
    let rule: String = "─".repeat(max.saturating_sub(used).saturating_sub(1));
    Line::from(vec![
        Span::styled(
            format!(" {text} "),
            Style::default().fg(theme.accent().ratatui()),
        ),
        Span::styled(rule, Style::default().fg(theme.muted().ratatui())),
    ])
}

impl DockSharedInner {
    /// Start (or restart) the key reader thread. A failed spawn leaves the
    /// dock without key input: `begin` surfaces the error, `resume` degrades
    /// to an output-only dock rather than failing a turn already in flight.
    fn spawn_reader(&mut self) -> io::Result<()> {
        self.reader_stop.store(true, Ordering::Relaxed);
        let stop = Arc::new(AtomicBool::new(false));
        self.reader_stop = Arc::clone(&stop);
        let tx = self.key_tx.clone();
        self.reader = Some(
            std::thread::Builder::new()
                .name(String::from("hf-dock-keys"))
                .spawn(move || {
                    while !stop.load(Ordering::Relaxed) {
                        if event::poll(KEY_POLL).is_ok_and(|ready| ready) {
                            match event::read() {
                                Ok(ev) => {
                                    if tx.send(ev).is_err() {
                                        break;
                                    }
                                }
                                Err(_) => break,
                            }
                        }
                    }
                })?,
        );
        Ok(())
    }

    fn stop_reader(&mut self) {
        self.reader_stop.store(true, Ordering::Relaxed);
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }

    /// Draw one dock frame: gap row, rule+status row, input row, hint row
    /// (rows drop per [`DockLayout`]). The companion terminal diffs against
    /// the previous frame, so an unchanged frame writes nothing.
    fn redraw(&mut self) -> io::Result<()> {
        // Copy the viewport rect out before the mutable terminal borrow: the
        // anchor math and the status line both read `self` immutably.
        let Some(area) = self.terminal.as_ref().map(|t| t.viewport_area()) else {
            return Ok(());
        };
        let layout = self.layout;
        let hint = self.status.hint();
        let status = rule_status_line(&self.status, area.width);
        let prompt_width = glyphs::PROMPT_WIDTH;
        let input_row = layout.input_row();
        let anchor = Some(self.ime_anchor(area));
        let Some(terminal) = self.terminal.as_mut() else {
            return Ok(());
        };
        terminal.draw(layout.rows(), |buf: &mut Buffer, area: Rect| {
            let theme = Theme::current();
            // Zone 1: the rule+status row, one blank gap row above it keeps
            // output and dock visually apart.
            if layout.status {
                Paragraph::new(status.clone())
                    .render(Rect::new(area.x, area.y + 1, area.width, 1), buf);
            }
            // Zone 2: the input row.
            let input_y = area.y + input_row;
            let gutter = Rect::new(area.x, input_y, prompt_width.min(area.width), 1);
            let editor = Rect::new(
                area.x + prompt_width,
                input_y,
                area.width.saturating_sub(prompt_width),
                1,
            );
            Paragraph::new(Line::from(Span::styled(
                glyphs::PROMPT,
                Style::default().fg(theme.accent().ratatui()),
            )))
            .render(gutter, buf);
            self.textarea.render(editor, buf);
            // Zone 3: the hint row.
            if layout.hints {
                let hint_line = Line::from(Span::styled(
                    hint,
                    Style::default().fg(theme.muted().ratatui()),
                ));
                Paragraph::new(hint_line).render(
                    Rect::new(area.x, area.y + layout.rows() - 1, area.width, 1),
                    buf,
                );
            }
            anchor
        })?;
        Ok(())
    }

    /// The IME anchor: on the input row, right of the prompt, column
    /// counted in display cells (CJK counts two). Both the frame draw and
    /// the cursor-neutral insert restore to this spot.
    fn ime_anchor(&self, area: Rect) -> Position {
        let DataCursor(row, col) = self.textarea.cursor();
        let line = self.textarea.lines().first().cloned().unwrap_or_default();
        let col = u16::try_from(display_col(&line, col)).unwrap_or(u16::MAX);
        let row = u16::try_from(row).unwrap_or(0).min(1);
        Position::new(
            glyphs::PROMPT_WIDTH.saturating_add(col),
            area.y + self.layout.input_row() + row,
        )
    }

    /// Insert `batch` (complete lines) into the history region above the
    /// dock without ever writing through the dock rows (§39, codex
    /// `insert_history` Standard mode): a DECSTBM scroll region covers the
    /// screen rows above the dock's top, the cursor parks at the region's
    /// last row, and each `\r\n` inside the region scrolls exactly that
    /// region up — older history flows into the terminal's own scrollback
    /// while the dock rows below are never touched. Terminal-native soft
    /// wrap is fine: every wrapped row stays inside the region.
    ///
    /// **Cursor-neutral** (the v1→v2 晃动 lesson): the write ends by
    /// restoring the dock's own anchor position, so the next draw's anchor
    /// heal sees the cursor inside the viewport and never re-derives the
    /// rect — a heal here would scroll the screen and drag the dock to the
    /// cursor, which is exactly the v1 jump-and-flicker.
    fn insert_above(&mut self, batch: &str) {
        let Some(terminal) = self.terminal.as_mut() else {
            print!("{batch}");
            let _ = io::stdout().flush();
            return;
        };
        let area = terminal.viewport_area();
        let top = area.y; // 0-based first dock row
        if top == 0 {
            // No rows above the dock: fall back to plain writes and let the
            // next draw's anchor heal re-place the dock (rare, and only
            // until the screen scrolls).
            print!("{batch}");
            let _ = io::stdout().flush();
            return;
        }
        let anchor = self.ime_anchor(area);
        // Each line is *preceded* by `\r\n`: with the cursor parked on the
        // region's last row, the line feed scrolls exactly the region once —
        // content moves up into scrollback, a fresh blank row opens at the
        // region bottom, and the line is written there. The dock rows below
        // the region are never touched, and raw mode needs the `\r`.
        let mut body = String::with_capacity(batch.len() + 16);
        for line in batch.split('\n') {
            body.push_str("\r\n");
            body.push_str(line);
        }
        let mut out = String::with_capacity(body.len() + 48);
        out.push_str(&format!("\x1b[1;{top}r")); // DECSTBM: rows 1..=top (1-based)
        out.push_str(&format!("\x1b[{};1H", top)); // cursor to the region's last row
        out.push_str(&body);
        out.push_str("\x1b[r"); // reset the scroll region
        out.push_str(&format!(
            "\x1b[{};{}H", // restore the dock anchor: cursor-neutral insertion
            anchor.y + 1,
            anchor.x + 1
        ));
        let mut stdout = io::stdout().lock();
        let _ = stdout.write_all(out.as_bytes());
        let _ = stdout.flush();
    }
}

/// A cloneable handle to the live dock. The turn renderer, the key loop, and
/// the prompt/questioner suspend paths all share one.
#[derive(Clone)]
pub(crate) struct DockHandle(Shared);

impl DockHandle {
    fn lock(&self) -> std::sync::MutexGuard<'_, DockSharedInner> {
        // 污染后恢复: a panic while a frame was being drawn leaves the fields
        // independent (draft, status, terminal) with no cross-field invariant
        // to corrupt, so the guard is always usable.
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Print finished lines above the viewport. Line-buffered: a write
    /// without a newline stays buffered until one arrives, so streaming
    /// deltas never tear a row; complete lines go out in one scroll-region
    /// batch. A suspended dock prints plainly.
    pub(crate) fn print_above(&self, text: &str) {
        let mut shared = self.lock();
        if shared.suspended {
            print!("{text}");
            let _ = io::stdout().flush();
            return;
        }
        shared.partial.push_str(text);
        let batch = complete_lines(&mut shared.partial);
        if batch.is_empty() {
            return;
        }
        // Synchronized-update frame (the editor's maki present discipline):
        // the region switch, the batch, the anchor restore, and the frame
        // diff land as one paint — terminals that honour DEC 2026 never show
        // an intermediate frame, which is where the v2 闪屏 came from.
        let _ = execute!(io::stdout(), BeginSynchronizedUpdate);
        shared.insert_above(&batch);
        // One heal/repaint per batch keeps the dock frame honest; the
        // insertion just restored the cursor to the anchor, so the heal is
        // a no-op rather than a screen-scrolling re-anchor (v2 晃动 lesson).
        let _ = shared.redraw();
        let _ = execute!(io::stdout(), EndSynchronizedUpdate);
    }

    /// Update the spinner-phase label ("Thinking", "Tool 2: `bash`"). A
    /// generic phase clears the tool clock — only [`Self::set_tool`] starts
    /// one.
    pub(crate) fn set_phase(&self, label: &str) {
        {
            let mut shared = self.lock();
            shared.status.phase = Some(label.to_string());
            shared.status.tool_started = None;
            shared.status.spinner_frame += 1;
        }
        self.redraw();
    }

    /// Show a transient note on the hint row (queued #id, interrupting…).
    pub(crate) fn set_note(&self, note: &str) {
        {
            let mut shared = self.lock();
            shared.status.note = Some(note.to_string());
            shared.note_at = Some(Instant::now());
        }
        self.redraw();
    }

    /// Update the context-occupancy readout from the latest usage report.
    pub(crate) fn set_ctx(&self, tokens: u64, window: usize) {
        {
            let mut shared = self.lock();
            shared.status.ctx_tokens = Some((tokens, window));
        }
        self.redraw();
    }

    /// Count one steer queued into the live turn.
    pub(crate) fn add_steered(&self) {
        {
            let mut shared = self.lock();
            shared.status.steered += 1;
        }
        self.redraw();
    }

    /// Record streamed reasoning volume (§35 thinking counter). Redraws
    /// only on whole-k boundaries so a token-by-token stream does not
    /// repaint the dock per delta.
    pub(crate) fn add_thinking(&self, chars: usize) {
        let crossed = {
            let mut shared = self.lock();
            let before = shared.status.thinking_chars / 1000;
            shared.status.thinking_chars += chars;
            shared.status.thinking_chars / 1000 != before
        };
        if crossed {
            self.redraw();
        }
    }

    /// The current draft text.
    #[must_use]
    pub(crate) fn draft(&self) -> String {
        self.lock().textarea.lines().join("\n")
    }

    /// Clear and return the draft (a decision took it).
    pub(crate) fn take_draft(&self) -> String {
        let mut shared = self.lock();
        let text = shared.textarea.lines().join("\n");
        shared.textarea = crate::editor::blank_textarea();
        text
    }

    /// Record the start of tool N: the phase label grows a live elapsed
    /// clock that the status tick re-renders each frame (§39: the operator
    /// asked for per-tool timing on the tool's own line, counting in real
    /// time).
    pub(crate) fn set_tool(&self, label: &str) {
        {
            let mut shared = self.lock();
            shared.status.phase = Some(label.to_string());
            shared.status.tool_started = Some(Instant::now());
            shared.status.spinner_frame += 1;
        }
        self.redraw();
    }

    /// Feed one terminal event into the dock. Returns the decision; `Edit`
    /// results already updated the draft, and `Held`/`Queue`/`Steer`/`Cancel`
    /// leave the draft for the caller to take.
    #[must_use]
    pub(crate) fn handle_event(&self, event: Event) -> DockKey {
        let mut shared = self.lock();
        if shared.suspended {
            return DockKey::Edit;
        }
        match event {
            Event::Paste(text) => {
                shared.textarea.insert_str(text);
                DockKey::Edit
            }
            // Windows repeats key events with Release kinds; only presses act.
            Event::Key(key) if key.kind == KeyEventKind::Press => {
                let decision = decide(&key, &shared.keymap);
                if matches!(decision, DockKey::Queue | DockKey::Steer) {
                    let draft = shared.textarea.lines().join("\n");
                    if is_held(&draft) {
                        return DockKey::Held;
                    }
                    if draft.trim().is_empty() {
                        return DockKey::Edit;
                    }
                }
                if decision == DockKey::Edit {
                    shared.textarea.input(crate::editor::tui_input(key));
                }
                decision
            }
            _ => DockKey::Edit,
        }
    }

    /// Refresh the pull-sourced status segments and redraw. `pull` mutates
    /// the status in place (queue/todo/jobs counts read from live state).
    pub(crate) fn refresh(&self, pull: impl FnOnce(&mut DockStatus)) {
        {
            let mut shared = self.lock();
            pull(&mut shared.status);
            if shared.note_at.is_some_and(|at| at.elapsed() > NOTE_TTL) {
                shared.status.note = None;
                shared.note_at = None;
            }
        }
        let mut shared = self.lock();
        let _ = shared.redraw();
    }

    /// Redraw the dock frame. Cheap when nothing changed.
    pub(crate) fn redraw(&self) {
        let mut shared = self.lock();
        let _ = shared.redraw();
    }

    /// Suspend for a cooked-stdin consumer (permission prompt, ask_user):
    /// stop the reader, leave raw mode, erase the viewport, show the cursor.
    /// Turn output during suspension prints plainly to the scrollback.
    pub(crate) fn suspend(&self) {
        let mut shared = self.lock();
        if shared.suspended {
            return;
        }
        shared.stop_reader();
        let _ = disable_raw_mode();
        #[cfg(unix)]
        crate::editor::csi("<u");
        let _ = execute!(io::stdout(), DisableBracketedPaste);
        if let Some(terminal) = shared.terminal.as_mut() {
            let _ = terminal.clear();
            let _ = terminal.show_cursor();
        }
        shared.terminal = None;
        shared.suspended = true;
    }

    /// Resume after a cooked-stdin consumer: raw mode back on, the viewport
    /// re-pinned to the screen bottom, reader restarted.
    pub(crate) fn resume(&self) {
        let mut shared = self.lock();
        if !shared.suspended {
            return;
        }
        let _ = enable_raw_mode();
        #[cfg(unix)]
        crate::editor::csi(">1u");
        let _ = execute!(io::stdout(), EnableBracketedPaste);
        let rows = shared.layout.rows();
        // Same bottom-pinning contract as `begin`: the dock reads at the
        // last screen rows no matter where the prompt left the cursor.
        let _ = pin_bottom(rows);
        let backend = CrosstermBackend::new(io::stdout());
        shared.terminal = CompanionTerminal::with_inline(backend, rows).ok();
        shared.suspended = false;
        // A failed respawn degrades to an output-only dock; the turn in
        // flight must not fail over a missing key reader. The guard drops
        // BEFORE the warn: the dock-aware log writer re-enters this mutex,
        // and it is not reentrant.
        let spawn_result = shared.spawn_reader();
        let _ = shared.redraw();
        drop(shared);
        if spawn_result.is_err() {
            tracing::warn!(target: "heartflow::dock", "dock key reader could not restart; input is inert until the turn ends");
        }
    }
}

/// Move the cursor to the screen's last row, so a viewport anchored at the
/// cursor lands on the bottom `height` rows (the operator's contract: the
/// input bar lives at the bottom, never floating mid-screen). Returns false
/// when the terminal size cannot be read (the caller then anchors at the
/// cursor, as before). Moving to the bottom row without printing is safe in
/// raw mode; `with_inline` afterwards reserves the viewport's rows.
fn pin_bottom(height: u16) -> bool {
    let Ok((_, screen_rows)) = crossterm::terminal::size() else {
        return false;
    };
    if screen_rows < height {
        return false;
    }
    execute!(io::stdout(), MoveTo(0, screen_rows - height)).is_ok()
}

/// The live dock session: owns raw mode, the viewport, the key reader
/// thread, and the key channel for the duration of one docked turn.
pub(crate) struct DockSession {
    handle: DockHandle,
    key_rx: tokio::sync::mpsc::UnboundedReceiver<Event>,
}

impl DockSession {
    /// Take over the terminal for a turn: raw mode, kitty flags (unix),
    /// bracketed paste, and a three-row inline viewport at the cursor.
    ///
    /// # Errors
    /// Fails when raw mode, the paste bracket, or the viewport cannot be
    /// established; the caller falls back to the plain renderer.
    pub(crate) fn begin(
        status: DockStatus,
        keymap: Keymap,
        layout: DockLayout,
    ) -> io::Result<Self> {
        enable_raw_mode()?;
        #[cfg(unix)]
        crate::editor::csi(">1u");
        if let Err(error) = execute!(io::stdout(), EnableBracketedPaste) {
            #[cfg(unix)]
            crate::editor::csi("<u");
            let _ = disable_raw_mode();
            return Err(error);
        }
        // Bottom-pinning contract (the operator's ask): the dock reads at
        // the screen's last rows, never floating mid-screen. `with_inline`
        // then reserves the viewport rows; on a size-read failure the dock
        // anchors at the cursor as before.
        let _ = pin_bottom(layout.rows());
        let backend = CrosstermBackend::new(io::stdout());
        let terminal = CompanionTerminal::with_inline(backend, layout.rows())?;
        let (key_tx, key_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut inner = DockSharedInner {
            terminal: Some(terminal),
            textarea: crate::editor::blank_textarea(),
            status,
            keymap,
            layout,
            suspended: false,
            partial: String::new(),
            reader: None,
            reader_stop: Arc::new(AtomicBool::new(false)),
            note_at: None,
            key_tx,
        };
        inner.spawn_reader()?;
        let session = Self {
            handle: DockHandle(Arc::new(Mutex::new(inner))),
            key_rx,
        };
        session.handle.redraw();
        Ok(session)
    }

    /// Give up the terminal: erase the viewport, restore cooked mode, stop
    /// the reader. Later `print_above` calls on surviving handles degrade to
    /// plain prints, so nothing panics after the dock is gone.
    pub(crate) fn end(self) {
        let mut shared = self.handle.lock();
        shared.stop_reader();
        if let Some(terminal) = shared.terminal.as_mut() {
            let _ = terminal.hide_cursor();
            let _ = terminal.clear();
        }
        shared.terminal = None;
        shared.suspended = true;
        drop(shared);
        #[cfg(unix)]
        crate::editor::csi("<u");
        let _ = disable_raw_mode();
        let _ = execute!(io::stdout(), DisableBracketedPaste, Show);
    }

    /// The next terminal event, or `None` when the reader died (stdin closed
    /// or the channel fell away).
    pub(crate) async fn recv(&mut self) -> Option<Event> {
        self.key_rx.recv().await
    }

    /// The shared handle for the renderer, prompter wrapper, and pulls.
    #[must_use]
    pub(crate) fn handle(&self) -> DockHandle {
        self.handle.clone()
    }
}

/// True when the dock can run at all: both streams are terminals. Mirrors
/// the editor's own gate so pipes and tests keep the plain renderer.
#[must_use]
pub(crate) fn dock_available() -> bool {
    io::stdin().is_terminal() && io::stdout().is_terminal()
}

/// The dock's starting status: everything that can be read once at begin
/// (mode, web posture, model, effort, window). The queue/todo/jobs segments
/// are pulled live on every tick by [`pull_status`].
#[must_use]
pub(crate) fn initial_status(state: &crate::storage::SessionShared, window: usize) -> DockStatus {
    let guard = crate::storage::lock_state(state);
    let mut status = DockStatus {
        mode: guard.mode.clone(),
        web: crate::tool_exec::WebAccess::from_u8(
            guard.web_access.load(std::sync::atomic::Ordering::Relaxed),
        )
        .label()
        .to_string(),
        model: guard
            .selection
            .as_ref()
            .map(|(_, model)| model.clone())
            .unwrap_or_default(),
        ctx_tokens: Some((0, window)),
        ..DockStatus::default()
    };
    drop(guard);
    let settings = provider::config::load_merged_settings(
        &crate::slash::cwd_dir(),
        &crate::storage::home_dir(),
    );
    status.effort = settings.reasoning_effort.clone();
    status
}

/// Refresh the segments that move during a turn: queue length, task ledger,
/// running jobs. Mode/web read live too, so a config edit lands on the next
/// tick rather than the next turn.
pub(crate) fn pull_status(
    status: &mut DockStatus,
    state: &crate::storage::SessionShared,
    model: Option<&crate::core::HeartModel>,
    jobs: Option<&runtime::JobRegistry>,
) {
    status.queue_len = model.map_or(0, |model| model.queue().len());
    let guard = crate::storage::lock_state(state);
    status.mode = guard.mode.clone();
    status.web = crate::tool_exec::WebAccess::from_u8(
        guard.web_access.load(std::sync::atomic::Ordering::Relaxed),
    )
    .label()
    .to_string();
    if let Some(tasks) = guard.todo.export_state() {
        status.todo_total = tasks.items.len();
        status.todo_open = tasks.open_items().len();
    }
    drop(guard);
    if let Some(jobs) = jobs {
        status.jobs = jobs.running_elapsed();
    }
}

/// Wrapper that suspends the dock around a permission prompt: the prompt
/// reads stdin cooked, and a suspended dock neither paints nor reads keys.
pub(crate) struct DockedPrompter<'a> {
    pub(crate) inner: &'a mut dyn runtime::PermissionPrompter,
    pub(crate) handle: DockHandle,
}

impl runtime::PermissionPrompter for DockedPrompter<'_> {
    fn decide<'a>(
        &'a mut self,
        request: &'a runtime::PermissionRequest,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = runtime::PermissionPromptDecision> + 'a>>
    {
        Box::pin(async move {
            self.handle.suspend();
            let decision = self.inner.decide(request).await;
            self.handle.resume();
            decision
        })
    }
}

/// The dock currently up in this process, if any. `ask_user`'s questioner is
/// baked into the runtime at build time and cannot be re-wrapped per turn,
/// so it consults this slot to suspend/resume around its question.
static ACTIVE_DOCK: Mutex<Option<DockHandle>> = Mutex::new(None);

/// The live dock handle for a cooked-stdin consumer to suspend, or `None`
/// when no dock is up (plain renderer, TUI, scripts).
#[must_use]
pub(crate) fn active_dock() -> Option<DockHandle> {
    ACTIVE_DOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

/// RAII registration: the slot clears on drop, on every exit path.
pub(crate) struct ActiveDock;

impl ActiveDock {
    pub(crate) fn set(handle: DockHandle) -> Self {
        *ACTIVE_DOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(handle);
        Self
    }
}

impl Drop for ActiveDock {
    fn drop(&mut self) {
        *ACTIVE_DOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }
}

/// The `tracing` writer behind `init_logging` (§39): a live dock routes log
/// lines into the history region above the dock — raw stderr paints at the
/// cursor and would write straight through the pinned dock rows (observed
/// with a `repair_tool_pairing` WARN landing mid-transcript). No dock means
/// the historical stderr behavior. [`DockHandle::print_above`] is
/// line-buffered, so the fmt layer's field-by-field writes still assemble
/// into whole lines.
pub(crate) struct LogWriter;

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogWriter {
    type Writer = LogWriterSink;

    fn make_writer(&'a self) -> Self::Writer {
        LogWriterSink {
            handle: active_dock(),
        }
    }
}

/// The per-call writer: a snapshot of the dock handle at line start.
pub(crate) struct LogWriterSink {
    handle: Option<DockHandle>,
}

impl Write for LogWriterSink {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let text = String::from_utf8_lossy(buf);
        match &self.handle {
            Some(handle) => handle.print_above(&text),
            None => {
                let mut stderr = io::stderr();
                stderr.write_all(buf)?;
                let _ = stderr.flush();
            }
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{
        complete_lines, decide, fmt_elapsed, is_held, rule_status_line, DockKey, DockLayout,
        DockStatus,
    };
    use crate::keymap::Keymap;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    fn key(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    #[test]
    fn ctrl_c_always_cancels() {
        let keymap = Keymap::default();
        assert_eq!(
            decide(&key(KeyCode::Char('c'), KeyModifiers::CONTROL), &keymap),
            DockKey::Cancel
        );
    }

    #[test]
    fn keymap_actions_win_over_editing() {
        let keymap = Keymap::default();
        // The default submit binding (Enter) resolves through the keymap, not
        // through a hardcoded code, so a remap re-docks accordingly.
        let enter = key(KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(decide(&enter, &keymap), DockKey::Queue);
        // A plain character edits.
        let ch = key(KeyCode::Char('x'), KeyModifiers::NONE);
        assert_eq!(decide(&ch, &keymap), DockKey::Edit);
    }

    #[test]
    fn slash_lines_are_held_not_queued() {
        assert!(is_held("/status"));
        assert!(is_held("/model deepseek-flash"));
        assert!(!is_held("look at /usr/bin"));
        assert!(!is_held("//not a command"));
        assert!(!is_held("/"));
    }

    #[test]
    fn status_segments_follow_the_state() {
        let mut status = DockStatus {
            phase: Some(String::from("Tool 2: `bash`")),
            spinner_frame: 3,
            queue_len: 1,
            todo_open: 2,
            todo_total: 5,
            jobs: vec![(String::from("scout"), 191)],
            mode: String::from("workspace-write"),
            web: String::from("on"),
            effort: Some(String::from("high")),
            model: String::from("deepseek-flash"),
            ctx_tokens: Some((16_384, 131_072)),
            ..DockStatus::default()
        };
        let text = status_text(&status, 200);
        assert!(text.contains("queue 1"), "{text}");
        assert!(text.contains("todo 3/5"), "{text}");
        assert!(text.contains("job scout (3m11s)"), "{text}");
        assert!(text.contains("workspace-write"), "{text}");
        assert!(
            !text.contains("web"),
            "on is the default and stays silent: {text}"
        );
        assert!(text.contains("ctx 12%"), "{text}");
        // Deviations speak up.
        status.web = String::from("local");
        let text = status_text(&status, 200);
        assert!(text.contains("web local"), "{text}");
    }

    #[test]
    fn rule_truncation_respects_the_width() {
        let status = DockStatus {
            phase: Some(String::from("Thinking")),
            mode: String::from("workspace-write"),
            ..DockStatus::default()
        };
        let text = status_text(&status, 10);
        assert!(text.chars().count() <= 10, "{text}");
        assert!(text.contains('…'));
    }

    #[test]
    fn elapsed_clock_has_three_scales() {
        assert_eq!(fmt_elapsed(42), "42s");
        assert_eq!(fmt_elapsed(192), "3m12s");
        assert_eq!(fmt_elapsed(3870), "1h04m");
    }

    #[test]
    fn thinking_counter_has_three_scales() {
        assert_eq!(super::fmt_count(980), "980");
        assert_eq!(super::fmt_count(1_234), "1.2k");
        assert_eq!(super::fmt_count(38_400), "38k");
    }

    /// §35 P0 thinking counter: the volume shows on the status row.
    #[test]
    fn thinking_volume_shows_as_a_segment() {
        let status = DockStatus {
            phase: Some(String::from("Thinking")),
            thinking_chars: 3_456,
            ..DockStatus::default()
        };
        let text = status_text(&status, 200);
        assert!(text.contains("thinking 3.5k"), "{text}");
        // Silence (no reasoning yet) shows nothing.
        let quiet = DockStatus {
            phase: Some(String::from("Tool 1: `bash`")),
            ..DockStatus::default()
        };
        assert!(!status_text(&quiet, 200).contains("thinking"));
    }

    fn status_text(status: &DockStatus, width: u16) -> String {
        rule_status_line(status, width)
            .spans
            .into_iter()
            .map(|span| span.content)
            .collect()
    }

    /// The v2 separation contract: the rule row fills the width after the
    /// status, so output, status, and input read as three distinct zones.
    #[test]
    fn rule_row_fills_the_width_after_the_status() {
        let status = DockStatus {
            phase: Some(String::from("Thinking")),
            ..DockStatus::default()
        };
        let line = rule_status_line(&status, 40);
        let total: usize = line
            .spans
            .iter()
            .map(|span| span.content.chars().count())
            .sum();
        assert_eq!(total, 40, "the rule fills to the exact width");
        let rule_char = char::from_u32(0x2500).expect("box drawing light horizontal");
        assert!(
            line.spans[1].content.starts_with(rule_char),
            "the tail is a rule"
        );
    }

    /// KI regression (§39): a multi-line block must batch in order — the
    /// first line of a markdown block is usually its heading, and the v1
    /// per-line overwrite bug deleted exactly that line.
    #[test]
    fn batching_keeps_line_order_and_leaves_the_partial() {
        let mut buffer = String::from("## Title\n\nbody line\npartial without newline");
        let batch = complete_lines(&mut buffer);
        assert_eq!(batch, "## Title\n\nbody line\n");
        assert_eq!(buffer, "partial without newline");
    }

    #[test]
    fn layout_rows_follow_the_toggles() {
        let full = DockLayout {
            status: true,
            hints: true,
        };
        assert_eq!(full.rows(), 4);
        assert_eq!(full.input_row(), 2);
        let bare = DockLayout {
            status: false,
            hints: false,
        };
        assert_eq!(bare.rows(), 2);
        assert_eq!(bare.input_row(), 1);
    }
}
