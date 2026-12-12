//! Persistence subsystem for one conversation: session save/restore,
//! incremental credential redaction, the searchable `SQLite` history mirror,
//! the runtime credential registry, and conversation-id rotation. Extracted
//! verbatim from `main.rs` (Phase 1 thinning) with no behavior change; all
//! state is instance-scoped behind `SessionShared`, never a process singleton.

use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use runtime::{
    redact_messages, redact_session, CompactionAudit, ContextInventoryEntry, ConversationMessage,
    ConversationRuntime, SegmentWriter, Session, SessionJournal,
};
use store::{SessionMeta, Store, StoreError};
use tokio::sync::{mpsc as tokio_mpsc, oneshot};
use tools::TodoLedger;

pub(crate) fn home_dir() -> PathBuf {
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("."))
}

pub(crate) fn sessions_dir() -> PathBuf {
    home_dir().join(".heartflow").join("sessions")
}

/// System-level `SQLite` history database (searchable mirror of saved sessions).
pub(crate) fn store_path() -> PathBuf {
    home_dir().join(".heartflow").join("heartflow.db")
}

pub(crate) fn unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or_default()
}

pub(crate) fn unix_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_millis())
        .unwrap_or_default()
}

/// Restore a saved session: the snapshot file plus any append-only segment
/// beside it. A segment that cannot be placed on the snapshot never fails the
/// restore — the snapshot is complete on its own — so it is dropped with a note
/// on stderr. See `Session::load_with_segment`.
///
/// A conversation whose snapshot was never written (every save failed, or the
/// process died before the first turn ended) survives as its journal only.
/// `path` may name the snapshot or the journal; both resolve to the same stem.
/// The rebuilt session is written back to the snapshot path at once: until
/// then the journal is the only copy, and reopening it against the rebuilt
/// length would reset it.
pub(crate) fn load_saved_session(path: &Path) -> Result<Session, String> {
    let snapshot = path.with_extension("json");
    if !snapshot.exists() {
        let segment = snapshot.with_extension("jsonl");
        if !segment.exists() {
            return Err(format!("session snapshot {} not found", snapshot.display()));
        }
        let (session, read) = Session::from_segment_alone(&snapshot).map_err(|error| {
            format!("cannot rebuild from journal {}: {error}", segment.display())
        })?;
        session.save_to_path(&snapshot).map_err(|error| {
            format!(
                "rebuilt {} messages from the journal but the snapshot write failed ({error}); the journal at {} is still the only copy",
                session.messages.len(),
                segment.display()
            )
        })?;
        let note = read
            .warning()
            .unwrap_or_else(|| format!("recovered {} messages", session.messages.len()));
        eprintln!(
            "{}: journal-only session recovered, snapshot written ({note})",
            snapshot.display()
        );
        return Ok(session);
    }
    let (session, segment) =
        Session::load_with_segment(&snapshot).map_err(|error| error.to_string())?;
    if let Some(warning) = segment.warning() {
        eprintln!("{}: {warning}", snapshot.display());
    }
    Ok(session)
}

/// Single-line topic snippet of a saved session: the first user text message,
/// whitespace-collapsed and capped. Backs `/sessions` rows (a bare `<id>.json`
/// path is unreadable as a list entry) and `/sessions FILTER` + `/open TOPIC`
/// matching. Read/parse failures degrade to `None` — a listing row just shows
/// the path; a broken segment never fails the whole listing.
///
/// Journal-only conversations (no snapshot) show their topic too, via the same
/// rebuild [`load_saved_session`] uses — without materializing: a listing must
/// not write.
pub(crate) fn session_topic(path: &Path) -> Option<String> {
    let snapshot = path.with_extension("json");
    let loaded = Session::load_with_segment(&snapshot).ok();
    let session = match loaded {
        Some((session, _)) => session,
        None if !snapshot.exists() => Session::from_segment_alone(&snapshot).ok()?.0,
        None => return None,
    };
    let text = session
        .messages
        .iter()
        .find(|message| message.role == runtime::MessageRole::User)
        .and_then(|message| {
            message.blocks.iter().find_map(|block| match block {
                runtime::ContentBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
        })?;
    let one_line: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    (!one_line.is_empty()).then(|| runtime::truncate_chars(&one_line, 96))
}

/// Instance-scoped session state, replacing the former process-global statics.
/// One `hf` run owns exactly one of these; a future parallel section (Phase 6)
/// owns its own, so nothing here may assume a process singleton. Held behind
/// `Arc<Mutex<_>>` because the async save path (`spawn_blocking`) touches it
/// from a blocking thread while the REPL thread may register a secret or note a
/// mirror rewrite.
pub(crate) struct SessionState {
    /// Cached redacted transcript prefix so each save scrubs only new messages.
    pub(crate) save_cache: Option<SaveTracker>,
    /// Credential literals learned this run, replayed against every save.
    pub(crate) secrets: Vec<String>,
    /// Lazily opened history-store handle, reused across turns.
    pub(crate) store: Option<Store>,
    /// Whether the store open has been attempted (former `OnceLock` semantics).
    pub(crate) store_opened: bool,
    /// Incremental `SQLite` mirror bookkeeping.
    pub(crate) mirror: Option<MirrorTracker>,
    /// Stable on-disk identity of the conversation this state persists.
    pub(crate) session_id: Option<String>,
    /// Where compaction archives go; `None` = the default under
    /// [`sessions_dir`]. Set when a snapshot outside that directory is
    /// resumed, so its archive travels with the snapshot.
    pub(crate) archive_root: Option<PathBuf>,
    /// Full text of tool outputs folded during rendering, indexed for `/expand`.
    pub(crate) expandable: Vec<String>,
    /// 联网三态 (roadmap C-1): shared with the tool executor so both the REPL
    /// command and the TUI keybind flip it live — no runtime rebuild.
    pub(crate) web_access: std::sync::Arc<std::sync::atomic::AtomicU8>,
    /// Session permission mode ("workspace-write" default); mirrored here so
    /// `run_turn_interactive` can inject the mode's prompt segment without
    /// threading the string through every call site.
    pub(crate) mode: String,
    /// Display price for the active model (USD per 1M tokens: input, output,
    /// then optional cache-read / cache-write) from the catalog, mirrored here
    /// so the per-turn usage line can show cost without threading the catalog
    /// through every call site (same pattern as `mode`). Unset cache sides
    /// fall back to the input price in the estimate — the honest full-price
    /// baseline rather than a guessed discount.
    pub(crate) price: Option<(f64, f64, Option<f64>, Option<f64>)>,
    /// Shared todo ledger (§26 P1): owned here so the save path can stamp its
    /// projection into the snapshot and a resumed session can restore it,
    /// while the tool executor keeps its live handle. Same sharing pattern as
    /// `web_access`.
    pub(crate) todo: Arc<TodoLedger>,
    /// Provider/model of the last runtime build (§26 P1), stamped into every
    /// snapshot so resuming under a different endpoint is visible metadata.
    pub(crate) selection: Option<(String, String)>,
    /// Workspace-context inventory of the last turn boundary (§26 P1.6), the
    /// baseline the next turn compares against; `None` until the first turn
    /// computes it, which suppresses the note for the session's first turn.
    pub(crate) context_inventory: Option<Vec<ContextInventoryEntry>>,
    /// Deterministic turn summaries (§26 P2): owned here so the save path can
    /// stamp them into the snapshot and a resumed session can replay them into
    /// the fresh-context section. Same sharing pattern as the todo ledger.
    pub(crate) turn_summaries: Vec<runtime::TurnSummaryRecord>,
    /// Set only at the resume entry point when the restored snapshot carries
    /// summaries; consumed once by the first turn context. A pending flag (not
    /// a newest-`at` marker) is what keeps `/effort` runtime rebuilds and live
    /// turns from re-injecting a section already in the transcript.
    pub(crate) turn_summaries_inject_pending: bool,
    /// MCP tools exceeded the deferral threshold this session (§27 P2), so
    /// `search_tools` discovery applies. Computed at runtime build; `false`
    /// means every tool is advertised verbatim and no reminder is due.
    pub(crate) deferred_tools_active: bool,
    /// Whether the deferred-discovery reminder (§27 P3) has been injected
    /// once. Cooldown ledger: the reminder fires on the first turn after the
    /// flag is armed, then stays silent — repeating it every turn would be the
    /// noise the reminder controller exists to prevent.
    pub(crate) tools_reminder_shown: bool,
    /// §45 P0 (B4): T3 section hit ledger for this session, keyed
    /// `{path}#{title}` — sections matched on earlier requests gain a mild
    /// selection prior next turn (context-rot counter-signal). In-memory
    /// session scope only: a resumed session starts fresh, matching how the
    /// T3 projection itself is recomputed every turn.
    pub(crate) t3_section_hits: std::collections::BTreeMap<String, u32>,
    /// §42 observability: what the current runtime injected (instruction files
    /// with source paths, rules, skills, memory layers, git snapshot scope) so
    /// the startup line and `/status` can show it. Captured at every runtime
    /// build; in-memory only like `context_inventory` — the snapshot never
    /// persists it. `None` degrades presentation silently.
    pub(crate) workspace_brief: Option<runtime::WorkspaceContextBrief>,
    /// Append-only segment writer for this conversation. Created lazily by
    /// [`ensure_journal`] when a runtime is built; shared by every runtime
    /// rebuild so there is exactly one writer (and one open file) per session.
    pub(crate) journal: Option<Arc<DiskJournal>>,
    /// §40 promotion cooldown ledger: candidate keys already surfaced this
    /// session, so a recurring theme never nags twice. In-memory session
    /// scope, like `t3_section_hits` — a resumed session starts fresh.
    pub(crate) promotion_proposed: Vec<String>,
    /// §40 promotion: pitfall notes armed by a plan/spec wrap-up, consumed
    /// (and cleared) by the next turn's proposal face. Only ever filled when
    /// `[memory.promotion] enabled` — the default keeps the legacy silent
    /// write and this stays empty.
    pub(crate) promotion_pending: Vec<String>,
    /// §40 promotion signal source: the duplicate-read detector, shared with
    /// the native tool executor so the executor records into the same ledger
    /// the proposal face reads. Session-lifetime in-process (the executor's
    /// own discipline), never persisted.
    pub(crate) read_ledger: Arc<crate::tool_exec::ReadLedger>,
}

impl Default for SessionState {
    fn default() -> Self {
        Self {
            save_cache: None,
            secrets: Vec::new(),
            store: None,
            store_opened: false,
            mirror: None,
            session_id: None,
            archive_root: None,
            expandable: Vec::new(),
            web_access: std::sync::Arc::default(),
            mode: String::new(),
            price: None,
            todo: Arc::new(TodoLedger::new()),
            selection: None,
            context_inventory: None,
            turn_summaries: Vec::new(),
            turn_summaries_inject_pending: false,
            deferred_tools_active: false,
            tools_reminder_shown: false,
            t3_section_hits: std::collections::BTreeMap::new(),
            workspace_brief: None,
            journal: None,
            promotion_proposed: Vec::new(),
            promotion_pending: Vec::new(),
            read_ledger: Arc::new(crate::tool_exec::ReadLedger::default()),
        }
    }
}

/// Shared handle to one conversation's mutable state.
pub(crate) type SessionShared = Arc<Mutex<SessionState>>;

// Debug-build bookkeeping for `StateGuard`: which session states the thread
// holds and how many times.
#[cfg(debug_assertions)]
thread_local! {
    static HELD_STATES: std::cell::RefCell<Vec<(usize, usize)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// The session state lock. Constructed only by [`lock_state`]; derefs to
/// [`SessionState`], so every former `MutexGuard` use is unchanged.
///
/// Debug builds also make it the tripwire for the one mistake nothing else can
/// see: the mutex is not reentrant, so a second [`lock_state`] on the thread
/// that already holds it never returns. KI-014 was exactly that, a named guard
/// kept alive across a helper that locked again, and it hung every turn end in
/// silence. The guard records what the thread holds and the second lock fails
/// loudly instead. Release builds carry none of that bookkeeping.
#[must_use = "dropping the guard at once releases the lock it just took"]
pub(crate) struct StateGuard<'a> {
    inner: std::sync::MutexGuard<'a, SessionState>,
    #[cfg(debug_assertions)]
    address: usize,
}

impl std::ops::Deref for StateGuard<'_> {
    type Target = SessionState;

    fn deref(&self) -> &SessionState {
        &self.inner
    }
}

impl std::ops::DerefMut for StateGuard<'_> {
    fn deref_mut(&mut self) -> &mut SessionState {
        &mut self.inner
    }
}

#[cfg(debug_assertions)]
impl Drop for StateGuard<'_> {
    fn drop(&mut self) {
        HELD_STATES.with(|held| {
            let mut held = held.borrow_mut();
            if let Some(index) = held
                .iter()
                .position(|(address, _)| *address == self.address)
            {
                held[index].1 -= 1;
                if held[index].1 == 0 {
                    held.swap_remove(index);
                }
            }
        });
    }
}

/// Lock the shared session state, recovering a poisoned guard instead of
/// surrendering the work.
///
/// Poison means an earlier holder panicked while the guard was live. Every field
/// of [`SessionState`] is an independent `Option`/`Vec`/`String` with no
/// cross-field invariant a half-finished write could corrupt, so a poisoned
/// value is still perfectly usable. Refusing to take it is never the safer
/// choice here: it silently drops a credential out of the redaction set, drops
/// search results, or routes a save at the wrong conversation. This is the same
/// `PoisonError::into_inner` idiom already used by `tools/todo.rs`,
/// `provider/cassette.rs` and `cli/theme.rs`.
///
/// The two sites that genuinely have a safer fallback keep their explicit `Err`
/// arm and say why: [`redact_for_save`] redoes the always-correct full scrub,
/// and the folded-output renderer prints the whole output rather than nothing.
pub(crate) fn lock_state(state: &SessionShared) -> StateGuard<'_> {
    #[cfg(debug_assertions)]
    let address = Arc::as_ptr(state) as usize;
    // The check has to come first: once the second lock begins it never
    // returns, and a hang is the one failure this guard exists to rule out.
    #[cfg(debug_assertions)]
    HELD_STATES.with(|held| {
        let held = held.borrow();
        assert!(
            !held.iter().any(|(held_address, _)| *held_address == address),
            "session state locked again on the thread that holds it: the mutex is not reentrant, so this call would never return"
        );
    });
    let inner = state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    #[cfg(debug_assertions)]
    HELD_STATES.with(|held| {
        let mut held = held.borrow_mut();
        match held
            .iter_mut()
            .find(|(held_address, _)| *held_address == address)
        {
            Some((_, times)) => *times += 1,
            None => held.push((address, 1)),
        }
    });
    StateGuard {
        inner,
        #[cfg(debug_assertions)]
        address,
    }
}

/// A fresh, empty state handle for one conversation/section.
pub(crate) fn new_session_state() -> SessionShared {
    Arc::new(Mutex::new(SessionState::default()))
}

/// Mirror the active model's display price (USD per 1M tokens: in, out,
/// optional cache-read / cache-write) into the shared state so the per-turn
/// usage line can render cost. Called at REPL startup and on every
/// `/model`//`/provider` switch.
pub(crate) fn set_display_price(
    state: &SessionShared,
    price: Option<(f64, f64, Option<f64>, Option<f64>)>,
) {
    lock_state(state).price = price;
}

/// The mirrored display price, if the active model has one in the catalog.
pub(crate) fn display_price(state: &SessionShared) -> Option<(f64, f64, Option<f64>, Option<f64>)> {
    lock_state(state).price
}

pub(crate) fn save_session(state: &SessionShared, session: &Session) -> io::Result<PathBuf> {
    save_session_in(state, session, &sessions_dir())
}

/// [`save_session`] with the sessions directory given, so a test can point it
/// at a scratch directory. Every read of the shared state is a single-statement
/// guard: the state mutex is not reentrant, and a named guard held across a
/// helper that locks again deadlocks the save (KI-014).
fn save_session_in(state: &SessionShared, session: &Session, dir: &Path) -> io::Result<PathBuf> {
    fs::create_dir_all(dir)?;
    // Owner-only traversal (security.dev.md D9): covers the snapshots plus
    // missions/schedules/queue siblings under the same root. Best effort.
    runtime::harden_dir(dir);
    // Never persist a live credential: scrub the transcript that reaches disk
    // (both the authoritative JSON and the SQLite mirror) on a clone, so the
    // in-memory session that talks to the provider is left verbatim.
    let secrets = registered_secrets(state);
    let mut redacted = redact_for_save(state, session, &secrets);
    // The cached redaction prefix may predate this turn's runtime; the timing
    // figure is metadata, not message content, so copy it through unchanged.
    redacted.runtime_ms = session.runtime_ms;
    // §26 P1 metadata: where the session lives, what it runs on, and the todo
    // ledger's current projection, so a resume can restore the task panel and
    // flag a directory change instead of silently mixing projects.
    // All state reads must be single-statement guards to avoid deadlock.
    let session_id = {
        let guard = lock_state(state);
        redacted.cwd = Some(std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
        redacted.provider_model = guard.selection.clone();
        redacted.tasks = guard.todo.export_state();
        guard.session_id.clone()
    };
    // §26 P2: the deterministic summaries travel with the snapshot, so a
    // restart can inject "already done, do not redo" into a fresh context.
    let turn_summaries = {
        let guard = lock_state(state);
        (!guard.turn_summaries.is_empty()).then_some(guard.turn_summaries.clone())
    };
    redacted.turn_summaries = turn_summaries;
    // One file per conversation, keyed by the stable id (see current_session_id):
    // each turn overwrites it via the atomic temp+rename in `save_to_path`, so a
    // crash keeps the last complete snapshot rather than a truncated tail.
    let path = dir.join(format!(
        "{}.json",
        session_id.unwrap_or_else(new_session_id)
    ));
    redacted
        .save_to_path(&path)
        .map_err(|error| io::Error::other(error.to_string()))?;
    // Best-effort mirror into the searchable store; the JSON file stays
    // authoritative, so a store failure must never fail the save.
    mirror_to_store(state, &path, &redacted);
    Ok(path)
}

/// Async wrapper around [`save_session`]: the whole chain (regex scrub,
/// multi-MB serialize, file rename, `SQLite` mirror) is blocking work, so it
/// runs on the blocking pool instead of stalling a reactor worker mid-turn.
///
/// This is the turn-boundary persistence point, so it owns the segment order:
/// 1. flush the journal (nothing may still be queued when the snapshot moves),
/// 2. atomically replace the snapshot,
/// 3. reset the segment header to the saved length — only after the rename
///    succeeded, so a crash in between leaves a stale (rejected) segment rather
///    than a segment describing a snapshot that never landed.
pub(crate) async fn save_session_async(
    state: &SessionShared,
    session: &Session,
) -> io::Result<PathBuf> {
    let session = session.clone();
    let state = state.clone();
    tokio::task::spawn_blocking(move || {
        // Clone the handle out before flushing: the writer thread locks the
        // same state to redact, and holding the guard here would deadlock.
        let journal = lock_state(&state).journal.clone();
        if let Some(journal) = &journal {
            // Recovery is best-effort: a segment failure must never block the
            // authoritative snapshot save.
            if let Err(error) = journal.flush() {
                warn_journal(&error);
            }
        }
        let path = save_session(&state, &session)?;
        if let Some(journal) = &journal {
            if let Err(error) = journal.rotate(session.messages.len()) {
                warn_journal(&error);
            }
        }
        Ok(path)
    })
    .await
    .map_err(|error| io::Error::other(error.to_string()))?
}

/// Turn-boundary persistence, injected into the TUI loop (`tui::drive_loop`)
/// as a port so the loop itself names no disk path: production binds
/// [`DiskSaver`], tests bind a recorder and never touch the real home
/// directory. One call per finished turn, success or failure.
pub(crate) trait TurnSaver {
    async fn save(&mut self, state: &SessionShared, session: &Session) -> io::Result<PathBuf>;
}

// ---------------------------------------------------------------------------
// Compaction archive. The snapshot is a per-turn cache that each save
// overwrites, so a compaction's dropped region would otherwise exist only in
// memory. Every compaction writes its dropped messages to
// `sessions/archive/<id>/NNNN.json` before the snapshot is saved; the archive
// is append-only and nothing here ever deletes or rewrites a record.
// ---------------------------------------------------------------------------

/// Root of the append-only compaction archive (normal sessions live directly
/// under the sessions directory).
pub(crate) fn archive_dir() -> PathBuf {
    sessions_dir().join("archive")
}

/// Archive root for the active conversation. A resumed snapshot may live
/// outside the sessions directory (`hf --resume <path>`), and its archive
/// belongs beside it, not under the default home tree.
fn archive_root(state: &SessionShared) -> PathBuf {
    lock_state(state)
        .archive_root
        .clone()
        .unwrap_or_else(archive_dir)
}

/// Warn only once per process: a failing disk must not print per compaction.
static ARCHIVE_WARNED: AtomicBool = AtomicBool::new(false);

/// Drain the runtime's dropped regions into the archive. Callers invoke this
/// *before* saving the snapshot: afterwards the compacted transcript is the
/// only live copy. Failures warn once and never fail the turn — losing the
/// archive is bad, losing the turn is worse.
pub(crate) fn archive_pending<C, T>(state: &SessionShared, runtime: &mut ConversationRuntime<C, T>)
where
    C: runtime::ApiClient,
    T: runtime::ToolExecutor,
{
    archive_audits(state, runtime.take_compaction_audit());
}

/// Same contract as [`archive_pending`] for callers that hold the audits
/// directly (the `--run /compact` path, which never builds a runtime).
pub(crate) fn archive_audits(state: &SessionShared, audits: Vec<CompactionAudit>) {
    for audit in audits {
        if let Err(error) = archive_compaction(state, &audit) {
            if !ARCHIVE_WARNED.swap(true, Ordering::Relaxed) {
                eprintln!("warning: could not archive compacted messages: {error}");
                tracing::warn!(
                    target: "heartflow::storage",
                    %error,
                    "could not archive compacted messages; the snapshot is still saved"
                );
            }
        }
    }
}

/// Archive one dropped region; `None` when there was nothing to drop.
fn archive_compaction(
    state: &SessionShared,
    audit: &CompactionAudit,
) -> io::Result<Option<PathBuf>> {
    if audit.messages.is_empty() {
        return Ok(None);
    }
    // Same scrub rule as the snapshot (security.dev.md D9): the archive must
    // never persist a live credential either.
    let messages = redact_messages(&audit.messages, &registered_secrets(state));
    let session_id = current_session_id(state);
    let dir = archive_root(state).join(&session_id);
    fs::create_dir_all(&dir)?;
    runtime::harden_dir(&dir);
    let epoch = next_epoch(&dir)?;
    let ts = u64::try_from(unix_millis()).unwrap_or(u64::MAX);
    let removed = messages.len();
    let record = serde_json::json!({
        "version": 1,
        "ts": ts,
        "session": session_id,
        "epoch": epoch,
        "reason": &audit.reason,
        "removed": removed,
        "messages": messages,
    });
    let path = dir.join(format!("{epoch:04}.json"));
    let bytes = serde_json::to_vec_pretty(&record).map_err(io::Error::other)?;
    runtime::write_atomic(&path, &bytes)?;
    append_manifest(&dir, &path, epoch, ts, removed, &audit.reason)?;
    Ok(Some(path))
}

/// Epoch = one past the highest epoch already on disk, counting both manifest
/// lines and record file names. Reading file names too keeps append-only
/// intact on the failure path: a record written before a failed manifest
/// append is never overwritten by the next compaction.
fn next_epoch(dir: &Path) -> io::Result<u64> {
    let manifest = dir.join("manifest.jsonl");
    let lines = match fs::read_to_string(&manifest) {
        Ok(text) => text.lines().filter(|line| !line.trim().is_empty()).count(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => 0,
        Err(error) => return Err(error),
    };
    let highest_file = match fs::read_dir(dir) {
        Ok(entries) => entries
            .flatten()
            .filter_map(|entry| {
                let path = entry.path();
                if path.extension().is_none_or(|extension| extension != "json") {
                    return None;
                }
                path.file_stem()
                    .and_then(|stem| stem.to_str())
                    .and_then(|stem| stem.parse::<u64>().ok())
            })
            .max()
            .unwrap_or(0),
        Err(error) if error.kind() == io::ErrorKind::NotFound => 0,
        Err(error) => return Err(error),
    };
    let seen = highest_file.max(u64::try_from(lines).unwrap_or(u64::MAX));
    Ok(seen.saturating_add(1))
}

/// Append one single-line manifest entry (`O_APPEND` + flush). The manifest is
/// the index a reader replays; the record files stay self-describing.
fn append_manifest(
    dir: &Path,
    path: &Path,
    epoch: u64,
    ts: u64,
    removed: usize,
    reason: &str,
) -> io::Result<()> {
    use std::io::Write;
    let line = serde_json::json!({
        "version": 1,
        "ts": ts,
        "epoch": epoch,
        "file": path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default(),
        "removed": removed,
        "bytes": fs::metadata(path).map_or(0, |meta| meta.len()),
        "reason": reason,
    });
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("manifest.jsonl"))?;
    writeln!(file, "{line}")?;
    file.flush()
}

/// Archive totals for `hf doctor`. Orphans are the two broken pairings a
/// failed archive append can leave: a record file with no manifest line, and
/// a manifest line whose record file is missing.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ArchiveStats {
    pub(crate) sessions: usize,
    pub(crate) files: usize,
    pub(crate) bytes: u64,
    pub(crate) latest_ts: Option<u64>,
    pub(crate) orphans: usize,
}

pub(crate) fn archive_stats() -> ArchiveStats {
    let mut stats = ArchiveStats::default();
    let Ok(sessions) = fs::read_dir(archive_dir()) else {
        return stats;
    };
    for session in sessions.flatten() {
        let dir = session.path();
        if !dir.is_dir() {
            continue;
        }
        stats.sessions += 1;
        let mut referenced: HashSet<String> = HashSet::new();
        if let Ok(text) = fs::read_to_string(dir.join("manifest.jsonl")) {
            for line in text.lines().filter(|line| !line.trim().is_empty()) {
                let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
                    stats.orphans += 1;
                    continue;
                };
                if let Some(file) = value.get("file").and_then(|v| v.as_str()) {
                    referenced.insert(file.to_string());
                }
                if let Some(ts) = value.get("ts").and_then(serde_json::Value::as_u64) {
                    stats.latest_ts = Some(stats.latest_ts.map_or(ts, |seen| seen.max(ts)));
                }
            }
        }
        let mut present: HashSet<String> = HashSet::new();
        if let Ok(entries) = fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().is_none_or(|extension| extension != "json") {
                    continue;
                }
                let Some(name) = path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                else {
                    continue;
                };
                stats.files += 1;
                stats.bytes += fs::metadata(&path).map_or(0, |meta| meta.len());
                present.insert(name);
            }
        }
        stats.orphans += referenced.symmetric_difference(&present).count();
    }
    stats
}

/// The production [`TurnSaver`]: the real on-disk snapshot save, offloaded to
/// the blocking pool by [`save_session_async`].
pub(crate) struct DiskSaver;

impl TurnSaver for DiskSaver {
    async fn save(&mut self, state: &SessionShared, session: &Session) -> io::Result<PathBuf> {
        let path = save_session_async(state, session).await;
        // §41: the engineering journal rides the turn-boundary save — the
        // ledger's latest brief becomes a dated bullet in the workspace's
        // journal. Opt-in ([journal] enabled), best-effort, never fails the
        // save. The record's `next` already carries the budget-stop marker
        // (KI-015), so a cut turn reads as cut here too.
        if let Some(record) = session
            .turn_summaries
            .as_ref()
            .and_then(|records| records.last())
        {
            let cwd = std::env::current_dir().unwrap_or_default();
            let settings = crate::journal::settings_for(&cwd);
            crate::journal::append_turn_summary(&settings, record);
        }
        path
    }
}

// ---------------------------------------------------------------------------
// Active segment journal. Every message a turn appends is written to
// `<id>.jsonl` beside the snapshot before it enters memory, so a crash mid-turn
// recovers the completed work. The snapshot stays authoritative: the segment
// only carries messages appended after the last save and is reset at every
// turn boundary.
// ---------------------------------------------------------------------------

/// Segment path for a conversation: same directory and stem as its snapshot.
fn segment_path(id: &str) -> PathBuf {
    sessions_dir().join(format!("{id}.jsonl"))
}

enum JournalCmd {
    Record {
        ts: u64,
        message: ConversationMessage,
    },
    Flush(oneshot::Sender<io::Result<()>>),
    Rotate {
        base: usize,
        ack: oneshot::Sender<io::Result<()>>,
    },
}

/// Non-blocking journal handle. [`SessionJournal::record`] only enqueues;
/// one dedicated thread owns the open segment file, redacts new messages with
/// the same rules as the snapshot, and services flush/rotate at turn
/// boundaries. `record` must never block a turn, which is why no locking,
/// redaction or I/O happens on the caller's thread.
pub(crate) struct DiskJournal {
    tx: tokio_mpsc::UnboundedSender<JournalCmd>,
    /// Snapshot length the segment extends. Updated on rotate and on every
    /// runtime rebuild; read only when (re)opening the file.
    base: Arc<AtomicUsize>,
}

impl DiskJournal {
    fn start(state: &SessionShared, base: usize) -> Self {
        let (tx, rx) = tokio_mpsc::unbounded_channel();
        let shared_base = Arc::new(AtomicUsize::new(base));
        let _ = std::thread::Builder::new()
            .name(String::from("hf-session-journal"))
            .spawn({
                let state = Arc::clone(state);
                let shared_base = Arc::clone(&shared_base);
                move || journal_writer_loop(state, rx, shared_base)
            });
        Self {
            tx,
            base: shared_base,
        }
    }

    /// Point the segment at a new snapshot length. Called when a runtime is
    /// built (the session may have grown since the last rotate) — only the
    /// next open reads it, so a live writer is never disturbed.
    fn rebase(&self, base: usize) {
        self.base.store(base, Ordering::SeqCst);
    }

    /// Reset the segment for the snapshot just saved and drop the writer's open
    /// handle. Blocking; call only from the blocking persistence path.
    fn rotate(&self, base: usize) -> io::Result<()> {
        let (ack, done) = oneshot::channel();
        self.tx
            .send(JournalCmd::Rotate { base, ack })
            .map_err(|_| io::Error::other("session journal writer stopped"))?;
        done.blocking_recv()
            .map_err(|_| io::Error::other("session journal writer stopped"))?
    }
}

impl SessionJournal for DiskJournal {
    fn record(&self, ts_ms: u64, message: &ConversationMessage) {
        // Unbounded: a send that fails means the writer thread is gone, and a
        // lost recovery record must never fail the turn that produced it.
        let _ = self.tx.send(JournalCmd::Record {
            ts: ts_ms,
            message: message.clone(),
        });
    }

    fn flush(&self) -> io::Result<()> {
        let (ack, done) = oneshot::channel();
        self.tx
            .send(JournalCmd::Flush(ack))
            .map_err(|_| io::Error::other("session journal writer stopped"))?;
        done.blocking_recv()
            .map_err(|_| io::Error::other("session journal writer stopped"))?
    }
}

/// Warn once per process: a failing disk must not print per message.
static JOURNAL_WARNED: AtomicBool = AtomicBool::new(false);

fn warn_journal(error: &io::Error) {
    if !JOURNAL_WARNED.swap(true, Ordering::Relaxed) {
        eprintln!("warning: could not write the session segment: {error}");
        tracing::warn!(
            target: "heartflow::storage",
            %error,
            "session segment write failed; the snapshot at the turn boundary is still authoritative"
        );
    }
}

// The writer thread owns its `SessionShared`/`base` handles for the process
// lifetime: passing them by value is the point (they must be `'static`), not an
// accidental clone.
#[allow(clippy::needless_pass_by_value)]
fn journal_writer_loop(
    state: SessionShared,
    mut rx: tokio_mpsc::UnboundedReceiver<JournalCmd>,
    base: Arc<AtomicUsize>,
) {
    let mut sink: Option<(String, SegmentWriter)> = None;
    while let Some(command) = rx.blocking_recv() {
        match command {
            JournalCmd::Record { ts, message } => {
                let id = current_session_id(&state);
                if sink.as_ref().is_none_or(|(open_id, _)| open_id != &id) {
                    // A rotated/opened conversation points at a different file;
                    // drop the stale handle instead of writing across ids.
                    sink = None;
                    match SegmentWriter::open(segment_path(&id), base.load(Ordering::SeqCst)) {
                        Ok(writer) => sink = Some((id, writer)),
                        Err(error) => {
                            warn_journal(&error);
                            continue;
                        }
                    }
                }
                let Some((_, writer)) = sink.as_mut() else {
                    continue;
                };
                // Same scrub rule as the snapshot (security.dev.md D9): the
                // segment must never persist a live credential either.
                let secrets = registered_secrets(&state);
                let scrubbed = redact_messages(std::slice::from_ref(&message), &secrets);
                let message = scrubbed.into_iter().next().unwrap_or(message);
                if let Err(error) = writer.append(ts, &message) {
                    warn_journal(&error);
                }
            }
            JournalCmd::Flush(ack) => {
                let result = match sink.as_mut() {
                    Some((_, writer)) => writer.sync(),
                    None => Ok(()),
                };
                let _ = ack.send(result);
            }
            JournalCmd::Rotate {
                base: new_base,
                ack,
            } => {
                let mut result = match sink.take() {
                    Some((_, mut writer)) => writer.sync(),
                    None => Ok(()),
                };
                if result.is_ok() {
                    let path = segment_path(&current_session_id(&state));
                    // No segment yet (nothing journalled): do not create an
                    // empty file just to reset its header.
                    if path.exists() {
                        result = runtime::reset_segment(&path, new_base);
                    }
                }
                base.store(new_base, Ordering::SeqCst);
                let _ = ack.send(result);
            }
        }
    }
}

/// The journal for this conversation, created on first use and shared by every
/// runtime rebuild. `base` is the current snapshot length: it only matters when
/// the segment file has to be created or rebuilt.
pub(crate) fn ensure_journal(state: &SessionShared, base: usize) -> Arc<DiskJournal> {
    let mut guard = lock_state(state);
    if let Some(journal) = &guard.journal {
        journal.rebase(base);
        return Arc::clone(journal);
    }
    let journal = Arc::new(DiskJournal::start(state, base));
    guard.journal = Some(Arc::clone(&journal));
    journal
}

/// Per-process redaction cache: the redacted prefix of the current transcript,
/// so each save scrubs only the newly added messages instead of re-running the
/// four structural regexes over the whole (multi-MB) transcript every turn.
///
/// A single hf run is one conversation, so the tracker needs no id: it is
/// invalidated whenever the cached prefix stops being a trustworthy base —
/// a compaction shortened the transcript, or a pin toggle / task-context reset
/// mutated rows in place (`note_mirror_rewrite` forces both caches, whose
/// invalidation sources are identical). Credentials registered at runtime build
/// time always predate the messages that follow, so extending the prefix with
/// the current literal set stays sound.
pub(crate) struct SaveTracker {
    pub(crate) last_len: usize,
    pub(crate) force_full: bool,
    pub(crate) redacted: Session,
}

impl SaveTracker {
    /// Whether this save may extend the cached redacted prefix. Sound only when
    /// the transcript strictly grows past an already-scrubbed base and no
    /// in-place rewrite was forced.
    #[must_use]
    pub(crate) fn can_extend(&self, len: usize) -> bool {
        !self.force_full && self.last_len > 0 && len > self.last_len
    }
}

/// Scrub the transcript for persistence, extending the cached redacted prefix
/// when possible. The clone handed back is what reaches disk and the mirror;
/// the tracker keeps its own authoritative copy so a failed save simply leaves
/// the cache intact and the next save redoes the same extension.
pub(crate) fn redact_for_save(
    state: &SessionShared,
    session: &Session,
    secrets: &[String],
) -> Session {
    let len = session.messages.len();
    let Ok(mut guard) = state.lock() else {
        // Poisoned lock: the always-correct full scrub.
        return redact_session(session, secrets);
    };
    if let Some(tracker) = guard.save_cache.as_mut() {
        if tracker.can_extend(len) {
            // Scrub only the new tail: the cached prefix was already
            // scrubbed, and credentials registered at runtime build time
            // always predate the messages that follow.
            tracker.redacted.messages.extend(redact_messages(
                &session.messages[tracker.last_len..],
                secrets,
            ));
            tracker.last_len = len;
            return tracker.redacted.clone();
        }
    }
    let redacted = redact_session(session, secrets);
    guard.save_cache = Some(SaveTracker {
        last_len: len,
        force_full: false,
        redacted: redacted.clone(),
    });
    redacted
}

/// Credential literals learned this run (the resolved API key / auth token).
/// Registered when a runtime is built and replayed against every saved
/// transcript so a key that matches no structural redaction pattern is still
/// scrubbed before it reaches disk. De-duplicated; a redeployed provider just
/// re-registers its (identical) value.
pub(crate) fn register_secret(state: &SessionShared, value: &str) {
    let value = value.trim();
    // Mirrors redact_text's floor: a shorter string is ordinary text.
    if value.len() < 4 {
        return;
    }
    let mut guard = lock_state(state);
    if !guard.secrets.iter().any(|existing| existing == value) {
        guard.secrets.push(value.to_string());
    }
}

pub(crate) fn registered_secrets(state: &SessionShared) -> Vec<String> {
    lock_state(state).secrets.clone()
}

/// Mirror the transcript into the searchable history store, opening the shared
/// handle on first write. Reusing one connection across turns avoids re-running
/// the pragmas and migration on every save; WAL still lets other processes
/// read/search safely.
pub(crate) fn mirror_to_store(state: &SessionShared, json_path: &Path, session: &Session) {
    let now = unix_secs();
    let meta = SessionMeta {
        created_at: now,
        updated_at: now,
        source_path: Some(json_path.display().to_string()),
        provider: None,
        model: None,
    };
    let mut guard = lock_state(state);
    let SessionState {
        store,
        store_opened,
        mirror,
        session_id,
        ..
    } = &mut *guard;
    // Open the store handle once (former `OnceLock`), keeping it for the run.
    if !*store_opened {
        *store_opened = true;
        let path = store_path();
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        *store = Store::open(&path).ok();
    }
    // Store unavailable (e.g. unwritable home): the JSON file is authoritative,
    // so a mirror failure is logged and never blocks the save.
    let Some(store) = store.as_ref() else {
        return;
    };
    // Mint the stable id if absent, mirroring `current_session_id` semantics;
    // the lock is already held, so it is inlined rather than re-locking.
    let id = if let Some(existing) = session_id {
        existing.clone()
    } else {
        let minted = new_session_id();
        *session_id = Some(minted.clone());
        minted
    };
    let tracker = mirror.get_or_insert_with(|| MirrorTracker {
        id,
        last_len: 0,
        force_full: true,
    });

    // Append is only sound when the transcript is a strict extension of the last
    // mirrored prefix; a shrink (compaction) or forced rewrite (pin/task reset)
    // falls through to the full rewrite, which is always correct.
    let len = session.messages.len();
    let can_append = tracker.can_append(len);
    let result = if can_append {
        store.append_messages(
            &tracker.id,
            &meta,
            tracker.last_len,
            &session.messages[tracker.last_len..],
            tracker.last_len,
        )
    } else {
        store.save_session(&tracker.id, &meta, &session.messages)
    };

    match result {
        Ok(()) => {
            tracker.last_len = len;
            tracker.force_full = false;
        }
        // The stored base moved under us (another process rewrote it, or the DB
        // was rebuilt): recover once with a full rewrite, which cannot drift.
        Err(StoreError::Drift { .. }) => {
            if store
                .save_session(&tracker.id, &meta, &session.messages)
                .is_ok()
            {
                tracker.last_len = len;
                tracker.force_full = false;
            } else {
                tracing::debug!("history store mirror fallback failed");
            }
        }
        Err(error) => tracing::debug!("history store mirror failed: {error}"),
    }
}

/// Per-process mirror bookkeeping so the `SQLite` history is written incrementally
/// instead of re-dumping the whole transcript every turn.
///
/// The JSON transcript stays authoritative and keeps its per-save file naming;
/// this governs only the *mirror*. A single stable `id` represents the current
/// conversation inside the history DB, so search returns one row per
/// conversation rather than a snapshot per turn. `last_len` is how many messages
/// are already mirrored under `id`; `force_full` marks that the stored prefix is
/// no longer a trustworthy base (an in-place pin toggle, a compaction, or a
/// task-context reset changed/shortened already-mirrored rows), so the next
/// write must be a full rewrite rather than a tail append.
pub(crate) struct MirrorTracker {
    pub(crate) id: String,
    pub(crate) last_len: usize,
    pub(crate) force_full: bool,
}

impl MirrorTracker {
    /// Whether this turn's mirror may be an incremental append onto the existing
    /// base. Sound only when the transcript strictly extends the last mirrored
    /// prefix: no rewrite was forced (pin/compaction/task-reset), at least one
    /// row is already stored (otherwise there is no base to extend), and the
    /// session did not shrink (a shorter transcript means earlier rows changed).
    /// When false, the caller performs a full `save_session` rewrite.
    #[must_use]
    pub(crate) fn can_append(&self, len: usize) -> bool {
        !self.force_full && self.last_len > 0 && len >= self.last_len
    }
}

/// Force the next mirror to fully rewrite. Called after any operation that
/// mutates already-mirrored rows without necessarily growing the transcript.
pub(crate) fn note_mirror_rewrite(state: &SessionShared) {
    let mut guard = lock_state(state);
    if let Some(tracker) = guard.mirror.as_mut() {
        tracker.force_full = true;
    }
    // The JSON snapshot's redaction cache shares every invalidation source
    // (pin toggle / compaction / task reset change rows in place), so it is
    // forced here rather than threading a second note call through each site.
    if let Some(tracker) = guard.save_cache.as_mut() {
        tracker.force_full = true;
    }
}

/// A fresh conversation id: start millis then PID, unique across concurrent
/// `hf` processes sharing the history DB and sortable by recency.
pub(crate) fn new_session_id() -> String {
    format!("{}-{}", unix_millis(), std::process::id())
}

/// The active conversation id, minted on first use.
pub(crate) fn current_session_id(state: &SessionShared) -> String {
    lock_state(state)
        .session_id
        .get_or_insert_with(new_session_id)
        .clone()
}

/// Rebind persistence to `id`: point future saves at that conversation and drop
/// the mirror tracker so the next write re-initializes (full, not append) under
/// the same id, keeping the JSON file and the `SQLite` row keyed identically.
pub(crate) fn rebind_conversation(state: &SessionShared, id: String) {
    let mut guard = lock_state(state);
    guard.session_id = Some(id);
    guard.mirror = None;
}

/// Start a brand-new conversation (after `/clear`): a fresh id for both the
/// transcript file and the history mirror.
pub(crate) fn rotate_session_id(state: &SessionShared) {
    rebind_conversation(state, new_session_id());
    // A fresh conversation is saved under the sessions directory again.
    lock_state(state).archive_root = None;
}

/// Adopt the conversation persisted at `path` (resume / `/open`): continuing it
/// overwrites the same file and updates the same history row instead of
/// branching into a new one.
pub(crate) fn adopt_session_path(state: &SessionShared, path: &Path) {
    let id = path
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .filter(|stem| !stem.is_empty())
        .unwrap_or_else(new_session_id);
    // The archive belongs beside the snapshot it documents.
    let archive = path.parent().map(|parent| parent.join("archive"));
    rebind_conversation(state, id);
    lock_state(state).archive_root = archive;
}

/// On-disk conversation footprint for `hf doctor`, which runs in its own
/// process and cannot see live counters.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct SessionStats {
    pub(crate) snapshots: usize,
    pub(crate) snapshot_bytes: u64,
    pub(crate) segments: usize,
    pub(crate) segment_bytes: u64,
    /// Newest snapshot: id, accumulated turn runtime, message count, and age in
    /// seconds since its last write.
    pub(crate) newest: Option<(String, u64, usize, u64)>,
}

/// Scan the sessions directory. Snapshot names are `<millis>-<pid>.json`, which
/// is what separates them from sibling config files (e.g.
/// `compaction-stats.json`).
pub(crate) fn session_stats() -> SessionStats {
    let mut stats = SessionStats::default();
    let Ok(entries) = fs::read_dir(sessions_dir()) else {
        return stats;
    };
    let mut newest_mtime: Option<SystemTime> = None;
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
        else {
            continue;
        };
        match path.extension().and_then(|extension| extension.to_str()) {
            Some("jsonl") => {
                stats.segments += 1;
                stats.segment_bytes += fs::metadata(&path).map_or(0, |meta| meta.len());
            }
            Some("json") if is_snapshot_stem(&name) => {
                stats.snapshots += 1;
                stats.snapshot_bytes += fs::metadata(&path).map_or(0, |meta| meta.len());
                let Ok(modified) = fs::metadata(&path).and_then(|meta| meta.modified()) else {
                    continue;
                };
                if newest_mtime.is_none_or(|seen| modified > seen) {
                    let id = path
                        .file_stem()
                        .map(|stem| stem.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    let session = Session::load_from_path(&path).ok();
                    stats.newest = Some((
                        id,
                        session.as_ref().map_or(0, |session| session.runtime_ms),
                        session.as_ref().map_or(0, |session| session.messages.len()),
                        SystemTime::now()
                            .duration_since(modified)
                            .map_or(0, |age| age.as_secs()),
                    ));
                    newest_mtime = Some(modified);
                }
            }
            _ => {}
        }
    }
    stats
}

fn is_snapshot_stem(name: &str) -> bool {
    let Some(stem) = name.strip_suffix(".json") else {
        return false;
    };
    is_session_id_stem(stem)
}

/// `<millis>-<pid>`, the conversation id a snapshot or journal is named after.
fn is_session_id_stem(stem: &str) -> bool {
    let Some((millis, pid)) = stem.split_once('-') else {
        return false;
    };
    millis.parse::<u64>().is_ok() && pid.parse::<u32>().is_ok()
}

/// Snapshots newest-first, with journal-only conversations (snapshot never
/// written, the segment beside nothing is all there is) listed in the same
/// ordering, so `/open N` and the resume selector reach them like any session.
pub(crate) fn list_sessions() -> Vec<PathBuf> {
    let entries: Vec<PathBuf> = fs::read_dir(sessions_dir())
        .into_iter()
        .flatten()
        .filter_map(std::result::Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            let Some(name) = path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
            else {
                return false;
            };
            match path.extension().and_then(|extension| extension.to_str()) {
                Some("json") => is_snapshot_stem(&name),
                // A segment whose snapshot exists is already listed as that
                // snapshot; listing it twice would double every row.
                Some("jsonl") => {
                    is_session_id_stem(name.strip_suffix(".jsonl").unwrap_or(&name))
                        && !path.with_extension("json").exists()
                }
                _ => false,
            }
        })
        .collect();
    let mut entries = entries;
    entries.sort_by_key(|path| {
        std::cmp::Reverse(
            fs::metadata(path)
                .and_then(|metadata| metadata.modified())
                .ok(),
        )
    });
    entries
}

#[cfg(test)]
mod tests {
    use super::{load_saved_session, lock_state, new_session_state, save_session_in};
    use runtime::{Session, TurnSummaryRecord};
    use std::fs;
    use std::sync::mpsc;
    use std::time::Duration;

    /// KI-014: the save once held a named state guard across a helper that
    /// locks the same (non-reentrant) mutex, so every turn-end save hung
    /// forever and nothing reached disk. The save runs on its own thread under
    /// a deadline, so a regression fails this test instead of hanging the suite.
    #[test]
    fn saving_a_session_completes_without_deadlocking() {
        let state = new_session_state();
        {
            // No history mirror here: mark the open as already attempted with
            // no handle, so the test never touches the real history database.
            // A summary record exercises the field the deadlocking guard read.
            let mut guard = lock_state(&state);
            guard.store_opened = true;
            guard.turn_summaries.push(TurnSummaryRecord {
                at: 1,
                goal: String::from("goal"),
                changed: Vec::new(),
                commands: Vec::new(),
                open: Vec::new(),
                next: String::from("next"),
            });
        }
        let dir =
            std::env::temp_dir().join(format!("hf-save-test-{}-{}", std::process::id(), line!()));
        let (tx, rx) = mpsc::channel();
        let worker = {
            let state = state.clone();
            let dir = dir.clone();
            std::thread::spawn(move || {
                let _ = tx.send(save_session_in(&state, &Session::new(), &dir));
            })
        };
        let path = rx
            .recv_timeout(Duration::from_secs(20))
            .expect("save_session_in must return: a hang here is the KI-014 deadlock")
            .expect("the save succeeds");
        assert!(
            path.is_file() && path.parent() == Some(dir.as_path()),
            "the snapshot lands in the given directory: {}",
            path.display()
        );
        let _ = std::fs::remove_dir_all(&dir);
        worker.join().expect("the saving thread ends");
    }

    /// The tripwire itself: a second lock on the state this thread already
    /// holds must fail at once and name the cause. A different state held at
    /// the same time, and a lock taken after the previous one is dropped, stay
    /// allowed, so the check has nothing to report on correct code.
    #[test]
    #[cfg(debug_assertions)]
    fn relocking_the_held_state_trips_instead_of_hanging() {
        let first = new_session_state();
        let second = new_session_state();
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let held = lock_state(&first);
            drop(lock_state(&second));
            let _other = lock_state(&second);
            let _again = lock_state(&first);
            drop(held);
        }));
        let payload = outcome.expect_err("the second lock on the held state must trip");
        // A literal assert message is a `&'static str` payload; one with
        // arguments is a `String`.
        let message = payload
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| payload.downcast_ref::<&str>().copied())
            .unwrap_or_default();
        assert!(
            message.contains("not reentrant"),
            "the panic names the cause, got: {message}"
        );
        // The unwind dropped the guards, so the bookkeeping is clean again.
        drop(lock_state(&first));
        drop(lock_state(&second));
    }

    /// A journal-only conversation (snapshot never written) rebuilds from its
    /// segment and materializes the snapshot in the same call — the segment is
    /// the only copy until then. Both the `.json` and the `.jsonl` spelling of
    /// the path reach it, and the second load goes through the snapshot.
    #[test]
    fn journal_only_session_recovers_and_materializes_the_snapshot() {
        let dir = std::env::temp_dir().join(format!(
            "hf-recover-test-{}-{}",
            std::process::id(),
            line!()
        ));
        fs::create_dir_all(&dir).expect("scratch directory");
        let snapshot = dir.join("1796435803014-6688.json");
        let segment = snapshot.with_extension("jsonl");
        let mut body = String::from("{\"base\": 0, \"version\": 2}\n");
        for text in ["first", "second"] {
            let message = runtime::ConversationMessage::user_text(text);
            body.push_str(&format!(
                "{{\"ts\": 1, \"message\": {}}}\n",
                serde_json::to_string(&message).expect("message serializes")
            ));
        }
        fs::write(&segment, &body).expect("segment should write");

        // The `.jsonl` spelling is what `list_sessions` hands out; the `.json`
        // spelling is what older callers and `--resume=` pass.
        for path in [segment.clone(), snapshot.clone()] {
            let session = load_saved_session(&path).expect("the journal rebuilds");
            assert_eq!(
                session.messages.len(),
                2,
                "both records came back via {path:?}"
            );
            assert!(
                snapshot.is_file(),
                "the snapshot is materialized after the load via {path:?}"
            );
        }
        // The materialized snapshot loads on its own, segment reset or not.
        let again = load_saved_session(&snapshot).expect("snapshot loads");
        assert_eq!(again.messages.len(), 2);
        let _ = fs::remove_dir_all(&dir);
    }

    /// A journal that cannot stand alone (it extends a snapshot nobody has)
    /// fails the load instead of silently recovering a wrong conversation.
    #[test]
    fn a_journal_that_extends_no_snapshot_is_reported_not_loaded() {
        let dir = std::env::temp_dir().join(format!(
            "hf-recover-test-{}-{}",
            std::process::id(),
            line!()
        ));
        fs::create_dir_all(&dir).expect("scratch directory");
        let snapshot = dir.join("1796435803015-6689.json");
        fs::write(
            snapshot.with_extension("jsonl"),
            "{\"base\": 5, \"version\": 2}\n",
        )
        .expect("segment should write");
        let error = load_saved_session(&snapshot).expect_err("base 5 cannot be placed");
        assert!(error.contains("cannot rebuild"), "{error}");
        assert!(
            !snapshot.exists(),
            "nothing was materialized from a bad journal"
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
