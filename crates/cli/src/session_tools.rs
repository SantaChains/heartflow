//! Session-recall tools (roadmap §18 S1): the agent's read-only window onto
//! the user's saved conversation history. `session_search` finds a phrase
//! across every saved conversation; `session_read` pages through one.
//!
//! Two sources stand behind them, and both are needed for the §19 promise that
//! a context compaction never destroys the record:
//!
//! * the history store mirrors each conversation's *current* transcript — and
//!   only that, because a compaction shortens the transcript and the mirror is
//!   then rewritten to match;
//! * the compaction archive keeps every message a compaction removed.
//!
//! "live" pages and hits are therefore numbered by the transcript's own message
//! sequence, "archive" ones by position in the archived history, oldest first.
//! The storage layout itself is never exposed: results carry conversation ids
//! and positions only.
//!
//! Everything here reads. The store is opened on a read-only handle per call
//! (as `hf search` does), so the tool path can never mutate the history, and
//! every output is bounded by a character budget so one broad query cannot
//! flood the context window.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use runtime::{ContentBlock, ConversationMessage, MessageRole, Session, ToolError};
use serde::Deserialize;
use serde_json::Value;
use store::{flatten_search_text, role_str, SearchHit, Store};

use crate::storage::{archive_dir, lock_state, sessions_dir, store_path, SessionShared};

/// Hits `session_search` returns when `limit` is omitted.
const SEARCH_DEFAULT_LIMIT: usize = 10;
/// Upper bound on `limit`, matched by the tool's input schema.
const SEARCH_MAX_LIMIT: usize = 50;
/// Messages one `session_read` page holds when `limit` is omitted.
const READ_DEFAULT_LIMIT: usize = 20;
/// Upper bound on a read page, matched by the tool's input schema.
const READ_MAX_LIMIT: usize = 100;
/// Characters of context a search hit shows on either side of the match.
const SNIPPET_BEFORE: usize = 120;
const SNIPPET_AFTER: usize = 180;
/// Total output one search may return. Further hits are dropped and the
/// footer says so.
const SEARCH_BUDGET: usize = 6_000;
/// Total output one read page may carry.
const READ_BUDGET: usize = 12_000;
/// Longest message body a read page shows; the rest is elided with a count.
const MESSAGE_CAP: usize = 1_200;
/// Per-message cap with `compact = true` (one line per message).
const COMPACT_CAP: usize = 200;
/// Live hits fetched before paging. The store has no hit count, so a full
/// fetch is reported as a floor ("200+").
const LIVE_FETCH: i64 = 200;
/// Archived hits collected before the scan stops collecting.
const ARCHIVE_HIT_CAP: usize = 500;
/// Archive bytes one call may parse. Beyond it the remaining (older)
/// conversations are skipped and the result says so.
const ARCHIVE_SCAN_BUDGET: u64 = 32 * 1024 * 1024;

/// What the tools need to know about the conversation this process drives:
/// its id (the default for `session_read`) and, when a snapshot was resumed
/// from outside the sessions tree, where its compaction archive lives.
#[derive(Debug, Clone, Default)]
pub(crate) struct HistoryScope {
    current_id: Option<String>,
    archive_root: Option<PathBuf>,
}

impl HistoryScope {
    /// Copy the two fields off the shared session state. Only read while a
    /// tool call runs; nothing is minted, so a conversation that has not been
    /// saved yet stays id-less.
    pub(crate) fn of(state: &SessionShared) -> Self {
        let guard = lock_state(state);
        Self {
            current_id: guard.session_id.clone(),
            archive_root: guard.archive_root.clone(),
        }
    }
}

/// Run one of the two session tools. `tool` is any other name only when the
/// executor was wired wrong, which surfaces as an ordinary tool error.
pub(crate) fn run(tool: &str, input: &str, scope: &HistoryScope) -> Result<String, ToolError> {
    let value: Value = serde_json::from_str(input).map_err(|error| {
        ToolError::with_hint(
            format!("invalid tool input JSON: {error}"),
            "arguments must be one JSON object matching the tool's input_schema; check quote escaping and trailing commas",
        )
    })?;
    let history = History::open();
    match tool {
        "session_search" => history.search(scope, &value),
        "session_read" => history.read(scope, &value),
        other => Err(ToolError::new(format!("unsupported session tool: {other}"))),
    }
}

/// Which of the two records a message lives in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Source {
    /// The conversation's current transcript.
    Live,
    /// The history a compaction removed from it.
    Archive,
}

impl Source {
    fn label(self) -> &'static str {
        match self {
            Self::Live => "live",
            Self::Archive => "archive",
        }
    }
}

/// One search hit, positioned inside its source.
#[derive(Clone)]
struct Hit {
    session: String,
    source: Source,
    position: usize,
    role: MessageRole,
    snippet: String,
}

/// One conversation's hits from both of its records.
struct SessionHits {
    session: String,
    archived: Vec<Hit>,
    live: Vec<SearchHit>,
}

/// Where saved conversations live. The defaults are the user's own tree;
/// tests point every field at a temporary directory so they never read (or
/// depend on) the real history of the machine running them.
#[derive(Debug, Clone, PartialEq, Eq)]
struct HistoryRoots {
    /// Directory of the authoritative `<id>.json` snapshots.
    sessions: PathBuf,
    /// Default compaction archive root, `sessions/archive`.
    archive: PathBuf,
}

impl Default for HistoryRoots {
    fn default() -> Self {
        Self {
            sessions: sessions_dir(),
            archive: archive_dir(),
        }
    }
}

/// Read-only view of everything ever saved: the searchable history store
/// (when this machine has one) and the compaction archive.
struct History {
    store: Option<Store>,
    /// Set when the store file exists but could not be opened: the search
    /// then covers the archive only and must say so, or "no matches" would be
    /// a silent lie.
    store_problem: Option<String>,
    roots: HistoryRoots,
}

impl History {
    fn open() -> Self {
        let path = store_path();
        let (store, store_problem) = if path.exists() {
            match Store::open_read_only(&path) {
                Ok(store) => (Some(store), None),
                Err(error) => (None, Some(error.to_string())),
            }
        } else {
            (None, None)
        };
        Self {
            store,
            store_problem,
            roots: HistoryRoots::default(),
        }
    }

    fn search(&self, scope: &HistoryScope, input: &Value) -> Result<String, ToolError> {
        let query = optional_text(input, "query").unwrap_or("").trim();
        if query.is_empty() {
            return Err(ToolError::new(
                "session_search needs a non-empty query".to_string(),
            ));
        }
        let limit = clamp(
            optional_usize(input, "limit").unwrap_or(SEARCH_DEFAULT_LIMIT),
            1,
            SEARCH_MAX_LIMIT,
        );
        let only = optional_text(input, "session_id").map(str::to_string);
        let needle: Vec<char> = query.chars().flat_map(char::to_lowercase).collect();

        let (live, live_capped) = match &self.store {
            Some(store) => {
                let hits = store
                    .search(query, only.as_deref(), LIVE_FETCH)
                    .map_err(|error| ToolError::new(format!("history search failed: {error}")))?;
                let capped = i64::try_from(hits.len()).unwrap_or(i64::MAX) >= LIVE_FETCH;
                (hits, capped)
            }
            None => (Vec::new(), false),
        };
        let scan = archive_hits(
            &self.roots.archive,
            scope,
            &needle,
            only.as_deref(),
            ARCHIVE_SCAN_BUDGET,
        );

        // Conversations in recency order: the store lists live hits newest
        // conversation first, archive-only conversations follow, also newest
        // first. Inside one conversation the archived history precedes the
        // live transcript, each oldest first.
        let mut merged: Vec<SessionHits> = Vec::new();
        let mut index_of: HashMap<String, usize> = HashMap::new();
        for hit in &live {
            let slot = slot_for(&mut index_of, &mut merged, &hit.session_id);
            merged[slot].live.push(hit.clone());
        }
        for (session, hits) in scan.groups {
            let slot = slot_for(&mut index_of, &mut merged, &session);
            merged[slot].archived = hits;
        }
        let found: usize = merged
            .iter()
            .map(|hits| hits.archived.len() + hits.live.len())
            .sum();
        let archive_sessions = merged
            .iter()
            .filter(|hits| !hits.archived.is_empty())
            .count();

        let mut candidates: Vec<Hit> = merged
            .iter()
            .flat_map(|hits| {
                hits.archived
                    .iter()
                    .cloned()
                    .chain(hits.live.iter().map(|hit| Hit {
                        session: hits.session.clone(),
                        source: Source::Live,
                        position: usize::try_from(hit.seq).unwrap_or(0),
                        role: hit.role,
                        snippet: one_line(&hit.snippet),
                    }))
            })
            .collect();
        let page_len = limit.min(candidates.len());
        // The store's snippet is the opening of the message; a match deep
        // inside a long tool result would not be in it. Re-centre every live
        // hit that made the page on its actual match.
        let transcripts = self.transcripts_for(&candidates[..page_len]);
        for hit in &mut candidates[..page_len] {
            if hit.source != Source::Live {
                continue;
            }
            let centred = transcripts
                .get(&hit.session)
                .and_then(|messages| messages.get(hit.position))
                .map(|message| snippet_for(&flatten_search_text(&message.blocks), &needle));
            if let Some(snippet) = centred {
                hit.snippet = snippet;
            }
        }
        let page = &candidates[..page_len];

        let mut out = String::new();
        let plus = if live_capped || scan.capped { "+" } else { "" };
        let _ = write!(
            out,
            "{}{plus} for {query:?} in {}",
            plural(found, "match", "matches"),
            plural(merged.len(), "conversation", "conversations")
        );
        if archive_sessions > 0 {
            let _ = write!(
                out,
                " ({archive_sessions} of them in compacted-out history)"
            );
        }
        if page.is_empty() {
            out = format!("No saved conversation mentions {query:?}.");
        } else {
            let mut shown = 0;
            for (number, hit) in page.iter().enumerate() {
                let entry = format!(
                    "\n\n[{}] {} · {} #{} · {}\n    {}",
                    number + 1,
                    hit.session,
                    hit.source.label(),
                    hit.position,
                    role_str(hit.role),
                    hit.snippet
                );
                if shown > 0 && out.chars().count() + entry.chars().count() > SEARCH_BUDGET {
                    break;
                }
                out.push_str(&entry);
                shown = number + 1;
            }
            let _ = writeln!(
                out,
                "\n\nRead the exchange around a hit with session_read: the same session_id and \
                 offset = position - 2 (archive hits also need source = \"archive\")."
            );
            if shown < found {
                let _ = write!(
                    out,
                    "Showing {shown} of {found}{plus}. Narrow the query, raise limit (max \
                     {SEARCH_MAX_LIMIT}) or pass session_id to see the rest."
                );
            }
        }
        if self.store.is_none() {
            out.push_str(&match &self.store_problem {
                Some(problem) => format!(
                    "\nnote: the conversation history store could not be read ({problem}); only \
                     compacted-out history was searched."
                ),
                None => String::from(
                    "\nnote: no conversation history has been saved on this machine yet; only \
                     compacted-out history was searched.",
                ),
            });
        }
        if scan.truncated {
            out.push_str(
                "\nnote: the compacted-out history is large; its older conversations were not \
                 searched.",
            );
        }
        Ok(out)
    }

    fn read(&self, scope: &HistoryScope, input: &Value) -> Result<String, ToolError> {
        let Some(id) = optional_text(input, "session_id")
            .map(str::to_string)
            .or_else(|| scope.current_id.clone())
        else {
            return Err(ToolError::new(
                "no conversation to read: this one has nothing saved yet, so pass the session_id \
                 of one (session_search results carry it)"
                    .to_string(),
            ));
        };
        // The id becomes a directory name below, so it must name exactly one
        // path component: a traversal spelled as an id never leaves the
        // archive. (`.`/`..` and anything with a separator parse as other
        // component kinds and are refused here too.)
        if !is_single_component(&id) {
            return Err(ToolError::new(format!(
                "invalid session_id {id:?}: it must be a conversation id, not a path"
            )));
        }
        let source = match optional_text(input, "source") {
            None | Some("live") => Source::Live,
            Some("archive") => Source::Archive,
            Some(other) => {
                return Err(ToolError::new(format!(
                    "unknown source {other:?}: use \"live\" or \"archive\""
                )));
            }
        };
        let offset = optional_usize(input, "offset").unwrap_or(0);
        let limit = clamp(
            optional_usize(input, "limit").unwrap_or(READ_DEFAULT_LIMIT),
            1,
            READ_MAX_LIMIT,
        );
        let compact = input
            .get("compact")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        let live = self.live(&id)?;
        let archive = archived_messages(
            &archive_dir_for(&self.roots.archive, scope, &id),
            ARCHIVE_SCAN_BUDGET,
        );
        if live.is_none() && !archive.found {
            return Err(ToolError::new(format!(
                "no saved conversation with id {id:?}: ids come from session_search results, or \
                 omit session_id for the current conversation"
            )));
        }
        let (messages, other) = match source {
            Source::Live => (live.as_deref().unwrap_or(&[]), Some(archive.messages.len())),
            // `None` when there is no current transcript at all, so the page
            // does not point at history that does not exist.
            Source::Archive => (archive.messages.as_slice(), live.as_ref().map(Vec::len)),
        };
        let mut out = render_page(&id, source, messages, offset, limit, compact, other);
        if archive.unreadable > 0 {
            let _ = write!(
                out,
                "\nnote: {} compaction record(s) of this conversation could not be read.",
                archive.unreadable
            );
        }
        if archive.truncated {
            out.push_str(
                "\nnote: this conversation's compacted-out history is larger than one call reads; \
                 the later part was not loaded.",
            );
        }
        Ok(out)
    }

    /// The conversation's current transcript: the store's mirror when it has
    /// one, else the authoritative snapshot file with its append-only segment
    /// (the store is disposable cache and may have been rebuilt).
    fn live(&self, id: &str) -> Result<Option<Vec<ConversationMessage>>, ToolError> {
        if let Some(store) = &self.store {
            match store.load_session(id) {
                Ok(Some(session)) => return Ok(Some(session.messages)),
                Ok(None) => {}
                Err(error) => {
                    return Err(ToolError::new(format!(
                        "could not read conversation {id:?} from the history store: {error}"
                    )));
                }
            }
        }
        let path = self.roots.sessions.join(format!("{id}.json"));
        Ok(Session::load_with_segment(path)
            .ok()
            .map(|(session, _)| session.messages))
    }

    /// Transcripts of the live sessions a search page touches, for
    /// re-centring snippets on the match. Empty without a history store.
    fn transcripts_for(&self, page: &[Hit]) -> HashMap<String, Vec<ConversationMessage>> {
        let mut transcripts = HashMap::new();
        let Some(store) = &self.store else {
            return transcripts;
        };
        for hit in page {
            if hit.source != Source::Live || transcripts.contains_key(&hit.session) {
                continue;
            }
            if let Ok(Some(loaded)) = store.load_session(&hit.session) {
                transcripts.insert(hit.session.clone(), loaded.messages);
            }
        }
        transcripts
    }
}

/// Index of `session`'s entry in `merged`, appending an empty entry on first
/// sight so the two hit sources can be merged in encounter order.
fn slot_for(
    index_of: &mut HashMap<String, usize>,
    merged: &mut Vec<SessionHits>,
    session: &str,
) -> usize {
    if let Some(&slot) = index_of.get(session) {
        return slot;
    }
    merged.push(SessionHits {
        session: session.to_string(),
        archived: Vec::new(),
        live: Vec::new(),
    });
    index_of.insert(session.to_string(), merged.len() - 1);
    merged.len() - 1
}

/// Append to the page header where the rest of the conversation lives: the
/// compacted-out history behind a live page, the current transcript after an
/// archive page. Nothing when the other record is empty or unknown.
fn point_at_other(out: &mut String, source: Source, other: Option<usize>) {
    match (source, other) {
        (Source::Live, Some(earlier)) if earlier > 0 => {
            let _ = write!(
                out,
                " · earlier compacted-out messages: {earlier} (read with source = \"archive\")"
            );
        }
        (Source::Archive, Some(current)) => {
            let _ = write!(
                out,
                " · the current transcript ({current} messages) continues after this history: \
                 source = \"live\""
            );
        }
        _ => {}
    }
}

/// One page of a conversation, oldest first.
fn render_page(
    id: &str,
    source: Source,
    messages: &[ConversationMessage],
    offset: usize,
    limit: usize,
    compact: bool,
    // Size of the other record of the same conversation, so the page can
    // point at where the rest of the history lives.
    other: Option<usize>,
) -> String {
    let label = match source {
        Source::Live => "live transcript",
        Source::Archive => "compacted-out history",
    };
    let total = messages.len();
    let mut out = format!("session {id} · {label} · ");
    if total == 0 {
        out.push_str("0 messages");
        if source == Source::Archive {
            out.push_str(
                ": nothing was compacted out of this conversation, its whole history is the live \
                 transcript",
            );
            return out;
        }
        // A live transcript can be empty while its archive is not (the last
        // save wrote no messages), so the pointer must still be given.
        point_at_other(&mut out, source, other);
        return out;
    }
    if offset >= total {
        let _ = write!(
            out,
            "{total} messages; offset {offset} is past the end, the last one is at offset {}",
            total - 1
        );
        point_at_other(&mut out, source, other);
        return out;
    }
    let end = (offset + limit).min(total);
    let _ = write!(out, "messages {offset}-{} of {total}", end - 1);
    point_at_other(&mut out, source, other);
    let cap = if compact { COMPACT_CAP } else { MESSAGE_CAP };
    let mut next = offset;
    let mut budget = READ_BUDGET;
    for (step, message) in messages[offset..end].iter().enumerate() {
        let rendered = render_message(offset + step, message, cap, compact);
        let size = rendered.chars().count() + 1;
        // Always return at least one message, however large, so a page is
        // never empty while messages remain.
        if size > budget && next > offset {
            break;
        }
        budget = budget.saturating_sub(size);
        out.push('\n');
        out.push_str(&rendered);
        next = offset + step + 1;
    }
    // The budget note precedes the offset so the offset ends the page and
    // stays trivially readable by the model.
    if next < end {
        out.push_str("\nthe page stopped early to stay within the output budget");
    }
    if next < total {
        let _ = write!(out, "\nnext: offset={next}");
    }
    out
}

/// One message as readable text: a position-and-role header, then the blocks
/// in order — text verbatim, a tool call as `→ name input`, its result as
/// `← name: output`. `compact` flattens the body to a single short line.
fn render_message(
    index: usize,
    message: &ConversationMessage,
    cap: usize,
    compact: bool,
) -> String {
    let body = message_body(message);
    let body = if compact {
        one_line(&body)
    } else {
        body.trim_end().to_string()
    };
    let mut out = format!("[{index}] {}", role_str(message.role));
    if compact {
        out.push_str(": ");
    } else {
        out.push('\n');
    }
    out.push_str(&clip(&body, cap));
    out
}

fn message_body(message: &ConversationMessage) -> String {
    let mut out = String::new();
    for block in &message.blocks {
        match block {
            ContentBlock::Text { text } => out.push_str(text),
            ContentBlock::ToolUse { name, input, .. } => {
                let _ = write!(out, "→ {name} {input}");
            }
            ContentBlock::ToolResult {
                tool_name,
                output,
                is_error,
                ..
            } => {
                let _ = write!(
                    out,
                    "← {tool_name}{}: {output}",
                    if *is_error { " (error)" } else { "" }
                );
            }
            ContentBlock::Image { media_type, .. } => {
                let _ = write!(out, "[image attachment: {media_type}]");
            }
        }
        out.push('\n');
    }
    out
}

/// `text` cut to `cap` characters, with a count of what was left out. An
/// empty body is named rather than rendered as a bare header.
fn clip(text: &str, cap: usize) -> String {
    if text.is_empty() {
        return String::from("(empty)");
    }
    let mut out = String::new();
    for (count, ch) in text.chars().enumerate() {
        if count == cap {
            let _ = write!(out, " …(+{} chars)", text.chars().count() - cap);
            return out;
        }
        out.push(ch);
    }
    out
}

/// All whitespace runs collapsed to single spaces, ends trimmed.
fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Case-folded text, keeping for every folded char the index of the source
/// char it came from, so a match found in folded coordinates maps back onto
/// the original text for its snippet window.
struct Folded {
    source: Vec<char>,
    chars: Vec<char>,
    origin: Vec<usize>,
}

impl Folded {
    fn new(text: &str) -> Self {
        let mut chars = Vec::with_capacity(text.len());
        let mut origin = Vec::with_capacity(text.len());
        for (index, ch) in text.chars().enumerate() {
            for folded in ch.to_lowercase() {
                chars.push(folded);
                origin.push(index);
            }
        }
        Self {
            source: text.chars().collect(),
            chars,
            origin,
        }
    }

    /// First position of `needle`, in folded coordinates.
    fn find(&self, needle: &[char]) -> Option<usize> {
        if needle.is_empty() || needle.len() > self.chars.len() {
            return None;
        }
        (0..=self.chars.len() - needle.len())
            .find(|&at| self.chars[at..at + needle.len()] == *needle)
    }

    /// A single-line window of the source text around the folded range
    /// `at..at + len`, widened by up to `before`/`after` characters and
    /// marked with an ellipsis wherever it cuts into the text.
    fn window(&self, at: usize, len: usize, before: usize, after: usize) -> String {
        let total = self.source.len();
        let start = self.origin[at].saturating_sub(before);
        let last = self
            .origin
            .get(at + len - 1)
            .map_or(total, |&index| (index + 1 + after).min(total));
        let mut out = String::new();
        if start > 0 {
            out.push('…');
        }
        out.extend(self.source[start..last].iter());
        if last < total {
            out.push('…');
        }
        one_line(&out)
    }
}

/// A short snippet of `text` around the first occurrence of `needle`, or the
/// opening of the text when it no longer contains one.
fn snippet_for(text: &str, needle: &[char]) -> String {
    let folded = Folded::new(text);
    match folded.find(needle) {
        Some(at) => folded.window(at, needle.len(), SNIPPET_BEFORE, SNIPPET_AFTER),
        None => clip(
            &one_line(text),
            SNIPPET_BEFORE + SNIPPET_AFTER + needle.len(),
        ),
    }
}

/// Result of scanning the compaction archive for a phrase.
struct ArchiveScan {
    /// Hits per conversation that has any, newest conversation first.
    groups: Vec<(String, Vec<Hit>)>,
    /// The collect cap was reached, so more archived hits exist.
    capped: bool,
    /// The byte budget ran out, so older conversations were not searched.
    truncated: bool,
}

/// Every archived message containing `needle`, grouped by conversation in
/// recency order and, inside one, oldest first. `position` is the message's
/// index in that conversation's archived history — the numbering
/// `session_read` with `source = "archive"` pages through.
fn archive_hits(
    default_root: &Path,
    scope: &HistoryScope,
    needle: &[char],
    only: Option<&str>,
    byte_budget: u64,
) -> ArchiveScan {
    let mut scan = ArchiveScan {
        groups: Vec::new(),
        capped: false,
        truncated: false,
    };
    if needle.is_empty() {
        return scan;
    }
    let mut budget = byte_budget;
    let mut collected = 0usize;
    for (session, dir) in archive_dirs(default_root, scope) {
        if only.is_some_and(|only| only != session) {
            continue;
        }
        if budget == 0 {
            scan.truncated = true;
            break;
        }
        let load = archived_messages(&dir, budget);
        budget -= load.bytes;
        let mut hits = Vec::new();
        for (position, message) in load.messages.iter().enumerate() {
            let folded = Folded::new(&flatten_search_text(&message.blocks));
            let Some(at) = folded.find(needle) else {
                continue;
            };
            if collected >= ARCHIVE_HIT_CAP {
                scan.capped = true;
                break;
            }
            hits.push(Hit {
                session: session.clone(),
                source: Source::Archive,
                position,
                role: message.role,
                snippet: folded.window(at, needle.len(), SNIPPET_BEFORE, SNIPPET_AFTER),
            });
            collected += 1;
        }
        if !hits.is_empty() {
            scan.groups.push((session, hits));
        }
        if load.truncated {
            scan.truncated = true;
            break;
        }
        if scan.capped {
            break;
        }
    }
    scan
}

/// Compaction archive directories worth scanning, most recently written
/// first. A resumed snapshot outside the sessions tree keeps its archive
/// beside it, so that root comes first and the current conversation is
/// skipped under the default root it no longer uses.
fn archive_dirs(default_root: &Path, scope: &HistoryScope) -> Vec<(String, PathBuf)> {
    let mut dirs = Vec::new();
    if let Some(root) = scope
        .archive_root
        .clone()
        .filter(|root| root.as_path() != default_root)
    {
        dirs.extend(archive_sessions(&root));
    }
    let relocated = scope.archive_root.as_ref().and(scope.current_id.as_deref());
    dirs.extend(
        archive_sessions(default_root)
            .into_iter()
            .filter(|(session, _)| Some(session.as_str()) != relocated),
    );
    dirs
}

/// Conversations with a compaction archive under `root`, most recently
/// written first. Symlinked entries are not followed: the archive is written
/// by heartflow itself as plain directories and files.
fn archive_sessions(root: &Path) -> Vec<(String, PathBuf)> {
    let Ok(entries) = fs::read_dir(root) else {
        return Vec::new();
    };
    let mut out: Vec<(String, PathBuf, SystemTime)> = entries
        .flatten()
        .filter_map(|entry| {
            if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                return None;
            }
            // A name that is not valid UTF-8 cannot be spelled as a tool
            // argument, so it is not addressable.
            let session = entry.file_name().to_str()?.to_string();
            let written = fs::metadata(entry.path())
                .and_then(|meta| meta.modified())
                .unwrap_or(UNIX_EPOCH);
            Some((session, entry.path(), written))
        })
        .collect();
    out.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(&b.0)));
    out.into_iter()
        .map(|(session, path, _)| (session, path))
        .collect()
}

/// On-disk shape of one compaction record. The header fields belong to the
/// writer (`storage.rs`); only the messages are read back.
#[derive(Deserialize)]
struct ArchiveRecord {
    messages: Vec<ConversationMessage>,
}

/// One conversation's compaction archive, loaded in writing order.
struct ArchiveLoad {
    /// Every readable archived message, oldest first.
    messages: Vec<ConversationMessage>,
    /// Bytes parsed, charged against the caller's budget.
    bytes: u64,
    /// An archive directory exists for this conversation.
    found: bool,
    /// Records present on disk but unreadable or malformed; their messages
    /// are missing from `messages`, here and in every later call alike.
    unreadable: usize,
    /// The byte budget ran out, so later records of this conversation were
    /// not loaded.
    truncated: bool,
}

/// Where conversation `id` keeps its compaction archive: beside a snapshot
/// resumed from outside the sessions tree, else under the default root.
fn archive_dir_for(default_root: &Path, scope: &HistoryScope, id: &str) -> PathBuf {
    match (&scope.archive_root, &scope.current_id) {
        (Some(root), Some(current)) if current == id => root.join(id),
        _ => default_root.join(id),
    }
}

fn archived_messages(dir: &Path, byte_budget: u64) -> ArchiveLoad {
    let mut load = ArchiveLoad {
        messages: Vec::new(),
        bytes: 0,
        found: false,
        unreadable: 0,
        truncated: false,
    };
    let Ok(entries) = fs::read_dir(dir) else {
        return load;
    };
    load.found = true;
    let mut records: Vec<(u64, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            if !entry.file_type().is_ok_and(|kind| kind.is_file()) {
                return None;
            }
            let path = entry.path();
            if !path
                .extension()
                .is_some_and(|extension| extension == "json")
            {
                return None;
            }
            let epoch = path.file_stem()?.to_str()?.parse::<u64>().ok()?;
            Some((epoch, path))
        })
        .collect();
    records.sort_by_key(|(epoch, _)| *epoch);

    let mut budget = byte_budget;
    for (_, path) in records {
        let Ok(text) = fs::read_to_string(&path) else {
            load.unreadable += 1;
            continue;
        };
        let bytes = text.len() as u64;
        if bytes > budget {
            load.truncated = true;
            break;
        }
        budget -= bytes;
        load.bytes += bytes;
        match serde_json::from_str::<ArchiveRecord>(&text) {
            Ok(record) => load.messages.extend(record.messages),
            Err(_) => load.unreadable += 1,
        }
    }
    load
}

/// Whether `id` names exactly one ordinary path component. Both separators
/// are refused outright so the rule means the same on every platform.
fn is_single_component(id: &str) -> bool {
    if id.is_empty() || id.contains(['/', '\\']) {
        return false;
    }
    let mut components = Path::new(id).components();
    matches!(components.next(), Some(Component::Normal(_))) && components.next().is_none()
}

fn optional_text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn optional_usize(value: &Value, key: &str) -> Option<usize> {
    value
        .get(key)
        .and_then(Value::as_u64)
        .and_then(|number| usize::try_from(number).ok())
}

fn clamp(value: usize, low: usize, high: usize) -> usize {
    value.clamp(low, high)
}

/// `count` with the matching singular/plural noun.
fn plural(count: usize, one: &str, many: &str) -> String {
    if count == 1 {
        format!("{count} {one}")
    } else {
        format!("{count} {many}")
    }
}

#[cfg(test)]
mod tests {
    use super::{
        archive_hits, archived_messages, is_single_component, History, HistoryRoots, HistoryScope,
        READ_BUDGET, SEARCH_BUDGET,
    };
    use runtime::{ContentBlock, ConversationMessage, Session};
    use serde_json::{json, Value};
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::time::{SystemTime, UNIX_EPOCH};
    use store::{SessionMeta, Store};

    /// A throwaway tree holding the history store, the sessions directory and
    /// the compaction archive, so no test touches the real one.
    struct Fixture {
        root: PathBuf,
    }

    impl Fixture {
        fn new(tag: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |elapsed| elapsed.as_nanos());
            let root = std::env::temp_dir().join(format!(
                "hf-session-tools-{tag}-{}-{nanos}",
                std::process::id()
            ));
            fs::create_dir_all(&root).expect("fixture root");
            Self { root }
        }

        fn archive_root(&self) -> PathBuf {
            self.root.join("sessions").join("archive")
        }

        fn scope(&self, current: Option<&str>) -> HistoryScope {
            HistoryScope {
                current_id: current.map(str::to_string),
                archive_root: None,
            }
        }

        /// A read-only view over the fixture, on its own connection.
        fn history(&self) -> History {
            History {
                store: Some(Store::open(self.root.join("history.db")).expect("history store")),
                store_problem: None,
                roots: HistoryRoots {
                    sessions: self.root.join("sessions"),
                    archive: self.archive_root(),
                },
            }
        }

        /// The same view without a usable history store, as on a machine that
        /// has none yet (no file) or whose file will not open (`problem`).
        fn history_without_store(&self, problem: Option<&str>) -> History {
            History {
                store: None,
                store_problem: problem.map(str::to_string),
                roots: HistoryRoots {
                    sessions: self.root.join("sessions"),
                    archive: self.archive_root(),
                },
            }
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            // A failing test may leave its tree behind rather than have a
            // cleanup error hide the real failure.
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn user(text: &str) -> ConversationMessage {
        ConversationMessage::user_text(text)
    }

    fn assistant(text: &str) -> ConversationMessage {
        ConversationMessage::assistant(vec![ContentBlock::Text {
            text: text.to_string(),
        }])
    }

    fn save(fixture: &Fixture, id: &str, messages: &[ConversationMessage]) {
        let store = Store::open(fixture.root.join("history.db")).expect("history store");
        store
            .save_session(id, &SessionMeta::default(), messages)
            .expect("save session");
    }

    /// Write one compaction record the way `storage.rs` does, under
    /// `root/<id>/`; returns the record's path.
    fn write_record(
        root: &Path,
        id: &str,
        epoch: u64,
        messages: &[ConversationMessage],
    ) -> PathBuf {
        let dir = root.join(id);
        fs::create_dir_all(&dir).expect("archive directory");
        let record = json!({
            "version": 1,
            "ts": 0_u64,
            "session": id,
            "epoch": epoch,
            "reason": "soft",
            "removed": messages.len(),
            "messages": messages,
        });
        let path = dir.join(format!("{epoch:04}.json"));
        fs::write(
            &path,
            serde_json::to_string_pretty(&record).expect("record"),
        )
        .expect("write record");
        path
    }

    fn archive(
        fixture: &Fixture,
        id: &str,
        epoch: u64,
        messages: &[ConversationMessage],
    ) -> PathBuf {
        write_record(&fixture.archive_root(), id, epoch, messages)
    }

    fn search(history: &History, scope: &HistoryScope, input: Value) -> String {
        history.search(scope, &input).expect("session_search")
    }

    fn read(history: &History, scope: &HistoryScope, input: Value) -> String {
        history.read(scope, &input).expect("session_read")
    }

    fn fold(query: &str) -> Vec<char> {
        query.chars().flat_map(char::to_lowercase).collect()
    }

    /// `needles` all occur in `out`, in this order.
    fn assert_in_order(out: &str, needles: &[&str]) {
        let mut from = 0;
        for needle in needles {
            let at = out[from..]
                .find(needle)
                .unwrap_or_else(|| panic!("{needle:?} not found in order in:\n{out}"));
            from += at + needle.len();
        }
    }

    #[test]
    fn search_orders_hits_by_conversation_then_age_across_both_records() {
        let fixture = Fixture::new("order");
        save(
            &fixture,
            "current",
            &[
                user("how do we fix the login bug?"),
                assistant("The login bug came from the stale cache."),
            ],
        );
        archive(
            &fixture,
            "current",
            1,
            &[user("we first saw the login bug yesterday")],
        );
        archive(&fixture, "older", 1, &[user("the login bug came back")]);
        archive(
            &fixture,
            "older",
            2,
            &[assistant("the login bug is gone for good")],
        );
        let found = search(
            &fixture.history(),
            &fixture.scope(Some("current")),
            json!({"query": "login bug"}),
        );
        assert!(
            found.starts_with(
                "5 matches for \"login bug\" in 2 conversations (2 of them in compacted-out history)"
            ),
            "{found}"
        );
        // Newest conversation first; inside one, the archived history (its
        // own writing order) precedes the live transcript.
        assert_in_order(
            &found,
            &[
                "[1] current · archive #0 · user",
                "we first saw the login bug yesterday",
                "[2] current · live #0 · user",
                "how do we fix the login bug?",
                "[3] current · live #1 · assistant",
                "[4] older · archive #0 · user",
                "[5] older · archive #1 · assistant",
            ],
        );
        assert!(found.contains("offset = position - 2"), "{found}");
    }

    #[test]
    fn search_centres_a_live_snippet_on_a_match_deep_inside_a_long_message() {
        let fixture = Fixture::new("centred");
        let long = format!(
            "{} the login bug appears here {}",
            "x".repeat(400),
            "y".repeat(400)
        );
        save(&fixture, "s", &[user(&long)]);
        let found = search(
            &fixture.history(),
            &fixture.scope(None),
            json!({"query": "login bug"}),
        );
        // The store's own snippet is the opening 300 characters (all filler);
        // the hit must show the match itself, with only a little context in
        // front of it.
        assert!(found.contains(" the login bug appears here y"), "{found}");
        assert!(!found.contains(&"x".repeat(200)), "{found}");
    }

    #[test]
    fn search_can_be_limited_to_one_conversation() {
        let fixture = Fixture::new("scoped");
        archive(&fixture, "current", 1, &[user("the login bug here")]);
        archive(
            &fixture,
            "older",
            1,
            &[user("the login bug there"), assistant("login bug: fixed")],
        );
        let found = search(
            &fixture.history(),
            &fixture.scope(None),
            json!({"query": "login bug", "session_id": "older"}),
        );
        assert!(
            found.starts_with(
                "2 matches for \"login bug\" in 1 conversation (1 of them in compacted-out history)"
            ),
            "{found}"
        );
        assert!(!found.contains("current ·"), "{found}");
    }

    #[test]
    fn search_reports_no_match_and_rejects_an_empty_query() {
        let fixture = Fixture::new("no-match");
        save(&fixture, "s", &[user("unrelated")]);
        let history = fixture.history();
        let found = search(&history, &fixture.scope(None), json!({"query": "zebra"}));
        assert_eq!(found, "No saved conversation mentions \"zebra\".");
        let error = history
            .search(&fixture.scope(None), &json!({"query": "   "}))
            .expect_err("blank query");
        assert!(error.to_string().contains("non-empty query"), "{error}");
    }

    #[test]
    fn search_keeps_its_output_within_budget_and_says_how_much_it_cut() {
        let fixture = Fixture::new("search-budget");
        let filler = "z".repeat(400);
        let messages: Vec<ConversationMessage> = (0..60)
            .map(|index| user(&format!("{index} the login bug {filler}")))
            .collect();
        archive(&fixture, "s", 1, &messages);
        let found = search(
            &fixture.history(),
            &fixture.scope(None),
            json!({"query": "login bug", "limit": 50}),
        );
        assert!(
            found.chars().count() <= SEARCH_BUDGET + 600,
            "{} chars:\n{found}",
            found.chars().count()
        );
        assert!(found.contains("Showing "), "{found}");
        assert!(found.contains(" of 60."), "{found}");
    }

    #[test]
    fn search_says_so_when_the_history_store_is_missing_or_unreadable() {
        let fixture = Fixture::new("no-store");
        archive(&fixture, "s", 1, &[user("the login bug again")]);
        let mut history = fixture.history_without_store(None);
        let found = search(
            &history,
            &fixture.scope(None),
            json!({"query": "login bug"}),
        );
        assert!(
            found.starts_with("1 match for \"login bug\" in 1 conversation"),
            "{found}"
        );
        assert!(
            found.contains(
                "note: no conversation history has been saved on this machine yet; only \
                 compacted-out history was searched."
            ),
            "{found}"
        );
        history.store_problem = Some("database is locked".to_string());
        let found = search(
            &history,
            &fixture.scope(None),
            json!({"query": "login bug"}),
        );
        assert!(
            found.contains("could not be read (database is locked)"),
            "{found}"
        );
    }

    #[test]
    fn read_pages_the_live_transcript_and_points_at_the_compacted_history() {
        let fixture = Fixture::new("page-live");
        save(
            &fixture,
            "s",
            &[
                user("one"),
                assistant("two"),
                user("three"),
                assistant("four"),
                user("five"),
            ],
        );
        archive(&fixture, "s", 1, &[user("early"), assistant("earlier")]);
        let history = fixture.history();
        let scope = fixture.scope(None);
        let page = read(
            &history,
            &scope,
            json!({"session_id": "s", "offset": 1, "limit": 2}),
        );
        assert!(
            page.starts_with(
                "session s · live transcript · messages 1-2 of 5 · earlier compacted-out messages: \
                 2 (read with source = \"archive\")"
            ),
            "{page}"
        );
        assert!(
            page.contains("\n[1] assistant\ntwo\n[2] user\nthree"),
            "{page}"
        );
        assert!(page.ends_with("next: offset=3"), "{page}");
        // A page that reaches the end has nothing left to point at.
        let page = read(&history, &scope, json!({"session_id": "s", "limit": 10}));
        assert!(page.contains("messages 0-4 of 5"), "{page}");
        assert!(!page.contains("next:"), "{page}");
    }

    #[test]
    fn read_walks_the_compacted_history_in_writing_order() {
        let fixture = Fixture::new("page-archive");
        save(&fixture, "s", &[user("live zero"), user("live one")]);
        archive(&fixture, "s", 1, &[user("first"), assistant("second")]);
        archive(&fixture, "s", 2, &[user("third")]);
        let history = fixture.history();
        let scope = fixture.scope(None);
        let page = read(
            &history,
            &scope,
            json!({"session_id": "s", "source": "archive", "limit": 2}),
        );
        assert!(
            page.starts_with(
                "session s · compacted-out history · messages 0-1 of 3 · the current transcript \
                 (2 messages) continues after this history: source = \"live\""
            ),
            "{page}"
        );
        assert!(
            page.contains("\n[0] user\nfirst\n[1] assistant\nsecond"),
            "{page}"
        );
        assert!(page.ends_with("next: offset=2"), "{page}");
        let page = read(
            &history,
            &scope,
            json!({"session_id": "s", "source": "archive", "offset": 2}),
        );
        assert!(page.contains("\n[2] user\nthird"), "{page}");
        assert!(!page.contains("next:"), "{page}");
    }

    #[test]
    fn read_defaults_to_the_current_conversation() {
        let fixture = Fixture::new("default-current");
        save(&fixture, "s", &[user("hello")]);
        let history = fixture.history();
        let page = read(&history, &fixture.scope(Some("s")), json!({"limit": 1}));
        assert!(
            page.starts_with("session s · live transcript · messages 0-0 of 1"),
            "{page}"
        );
        let error = history
            .read(&fixture.scope(None), &json!({}))
            .expect_err("nothing to default to");
        assert!(
            error.to_string().contains("no conversation to read"),
            "{error}"
        );
    }

    #[test]
    fn read_refuses_ids_that_could_leave_the_archive() {
        let fixture = Fixture::new("traversal");
        archive(&fixture, "outside", 1, &[user("secret")]);
        let history = fixture.history();
        for id in [
            "../../outside",
            "..",
            ".",
            "s/../../outside",
            "s\\..\\..\\outside",
            "C:\\Windows",
            "",
        ] {
            let error = history
                .read(&fixture.scope(None), &json!({"session_id": id}))
                .expect_err("traversal id must be refused");
            assert!(
                error.to_string().contains("invalid session_id"),
                "{id}: {error}"
            );
        }
        assert!(is_single_component("1795784782269-17808"));
    }

    #[test]
    fn read_of_an_unknown_conversation_is_an_error() {
        let fixture = Fixture::new("unknown");
        save(&fixture, "s", &[user("hello")]);
        let error = fixture
            .history()
            .read(&fixture.scope(None), &json!({"session_id": "nope"}))
            .expect_err("unknown conversation");
        assert!(
            error
                .to_string()
                .contains("no saved conversation with id \"nope\""),
            "{error}"
        );
    }

    #[test]
    fn read_stops_at_the_output_budget_and_resumes_without_a_gap() {
        let fixture = Fixture::new("read-budget");
        let messages: Vec<ConversationMessage> = (0..30)
            .map(|index| user(&format!("message {index} {}", "w".repeat(1_000))))
            .collect();
        save(&fixture, "s", &messages);
        let history = fixture.history();
        let scope = fixture.scope(None);
        let page = read(&history, &scope, json!({"session_id": "s", "limit": 100}));
        assert!(
            page.chars().count() <= READ_BUDGET + 300,
            "{} chars",
            page.chars().count()
        );
        assert!(
            page.contains("\nthe page stopped early to stay within the output budget"),
            "{page}"
        );
        let next: usize = page
            .rsplit("next: offset=")
            .next()
            .and_then(|tail| tail.trim().parse().ok())
            .expect("a resume offset that ends the page");
        assert!(next > 0 && next < 30, "resume offset {next}");
        // Continuing from the reported offset picks up exactly where the
        // page stopped.
        let rest = read(
            &history,
            &scope,
            json!({"session_id": "s", "offset": next, "limit": 100}),
        );
        assert!(
            rest.contains(&format!("\n[{next}] user\nmessage {next} ")),
            "{rest}"
        );
    }

    #[test]
    fn compact_pages_skim_many_messages_as_one_short_line_each() {
        let fixture = Fixture::new("compact");
        save(
            &fixture,
            "s",
            &[
                user("first line\n\n   second line "),
                assistant("an answer"),
            ],
        );
        let page = read(
            &fixture.history(),
            &fixture.scope(None),
            json!({"session_id": "s", "compact": true}),
        );
        assert!(
            page.contains("\n[0] user: first line second line\n[1] assistant: an answer"),
            "{page}"
        );
        save(&fixture, "t", &[user(&"w".repeat(1_000))]);
        let page = read(
            &fixture.history(),
            &fixture.scope(None),
            json!({"session_id": "t", "compact": true}),
        );
        assert!(page.contains("…(+800 chars)"), "{page}");
    }

    #[test]
    fn tool_calls_and_results_read_as_the_exchange_they_were() {
        let fixture = Fixture::new("tool-exchange");
        let call = ConversationMessage::assistant(vec![
            ContentBlock::Text {
                text: "Let me reproduce it.".to_string(),
            },
            ContentBlock::ToolUse {
                id: "t1".to_string(),
                name: "bash".to_string(),
                input: r#"{"command":"cargo test"}"#.to_string(),
            },
        ]);
        let result =
            ConversationMessage::tool_result("t1", "bash", "error: could not compile", true);
        save(&fixture, "s", &[call, result]);
        let page = read(
            &fixture.history(),
            &fixture.scope(None),
            json!({"session_id": "s"}),
        );
        assert!(
            page.contains(
                "\n[0] assistant\nLet me reproduce it.\n→ bash {\"command\":\"cargo test\"}\n\
                 [1] tool\n← bash (error): error: could not compile"
            ),
            "{page}"
        );
    }

    #[test]
    fn unreadable_archive_records_are_skipped_and_reported() {
        let fixture = Fixture::new("unreadable");
        archive(&fixture, "s", 1, &[user("kept")]);
        fs::write(
            fixture.archive_root().join("s").join("0002.json"),
            "{ not json",
        )
        .expect("garbage record");
        let page = read(
            &fixture.history(),
            &fixture.scope(None),
            json!({"session_id": "s", "source": "archive"}),
        );
        assert!(page.contains("messages 0-0 of 1"), "{page}");
        assert!(
            page.contains("note: 1 compaction record(s) of this conversation could not be read."),
            "{page}"
        );
    }

    #[test]
    fn an_empty_live_transcript_still_points_at_its_compacted_history() {
        // Seen on a real machine: the newest conversation's last save wrote
        // no messages while its archive held earlier ones.
        let fixture = Fixture::new("empty-live");
        save(&fixture, "s", &[]);
        archive(&fixture, "s", 1, &[user("only archived")]);
        let page = read(
            &fixture.history(),
            &fixture.scope(None),
            json!({"session_id": "s"}),
        );
        assert_eq!(
            page,
            "session s · live transcript · 0 messages · earlier compacted-out messages: 1 (read \
             with source = \"archive\")"
        );
    }

    #[test]
    fn a_conversation_without_compacted_history_says_so() {
        let fixture = Fixture::new("no-archive");
        save(&fixture, "s", &[user("hi")]);
        let page = read(
            &fixture.history(),
            &fixture.scope(None),
            json!({"session_id": "s", "source": "archive"}),
        );
        assert!(
            page.starts_with(
                "session s · compacted-out history · 0 messages: nothing was compacted out of \
                 this conversation"
            ),
            "{page}"
        );
    }

    #[test]
    fn an_offset_past_the_end_is_reported_rather_than_failed() {
        let fixture = Fixture::new("past-end");
        save(&fixture, "s", &[user("only")]);
        let page = read(
            &fixture.history(),
            &fixture.scope(None),
            json!({"session_id": "s", "offset": 5}),
        );
        assert!(
            page.starts_with(
                "session s · live transcript · 1 messages; offset 5 is past the end, the last one \
                 is at offset 0"
            ),
            "{page}"
        );
    }

    #[test]
    fn bad_arguments_are_tool_errors() {
        let fixture = Fixture::new("bad-args");
        save(&fixture, "s", &[user("hello")]);
        let history = fixture.history();
        let scope = fixture.scope(None);
        let error = history
            .read(&scope, &json!({"session_id": "s", "source": "draft"}))
            .expect_err("unknown source");
        assert!(
            error.to_string().contains("unknown source \"draft\""),
            "{error}"
        );
        let error = history
            .search(&scope, &json!({"query": 42}))
            .expect_err("query must be text");
        assert!(error.to_string().contains("non-empty query"), "{error}");
        // Limits outside the advertised range are pulled to its edge instead
        // of being trusted.
        let page = read(&history, &scope, json!({"session_id": "s", "limit": 0}));
        assert!(
            page.starts_with("session s · live transcript · messages 0-0 of 1"),
            "{page}"
        );
    }

    #[test]
    fn a_relocated_conversation_is_found_where_its_snapshot_lives() {
        let fixture = Fixture::new("relocated");
        // A stale copy stayed under the default root when the snapshot moved.
        archive(&fixture, "s", 1, &[user("the stale login bug")]);
        let relocated_root = fixture.root.join("elsewhere").join("archive");
        write_record(&relocated_root, "s", 1, &[user("the relocated login bug")]);
        let relocated = HistoryScope {
            current_id: Some("s".to_string()),
            archive_root: Some(relocated_root.clone()),
        };
        let history = fixture.history();
        let found = search(&history, &relocated, json!({"query": "login bug"}));
        assert!(
            found.starts_with(
                "1 match for \"login bug\" in 1 conversation (1 of them in compacted-out history)"
            ),
            "{found}"
        );
        assert!(found.contains("the relocated login bug"), "{found}");
        assert!(!found.contains("stale"), "{found}");
        // Reading defaults to that conversation and follows it to its archive.
        let page = read(&history, &relocated, json!({"source": "archive"}));
        assert!(page.contains("the relocated login bug"), "{page}");
        // No live transcript exists, so the page points at none.
        assert!(!page.contains("continues after this history"), "{page}");
    }

    #[test]
    fn live_transcript_falls_back_to_the_snapshot_when_the_store_has_no_row() {
        // The store is disposable cache; the snapshot file stays authoritative.
        let fixture = Fixture::new("snapshot-fallback");
        let mut session = Session::new();
        session.messages = vec![user("only in the snapshot")];
        let sessions = fixture.root.join("sessions");
        fs::create_dir_all(&sessions).expect("sessions directory");
        session
            .save_to_path(sessions.join("s.json"))
            .expect("save snapshot");
        let page = read(
            &fixture.history(),
            &fixture.scope(None),
            json!({"session_id": "s"}),
        );
        assert!(page.contains("\n[0] user\nonly in the snapshot"), "{page}");
    }

    #[test]
    fn short_cjk_queries_reach_the_live_transcript() {
        let fixture = Fixture::new("cjk");
        save(
            &fixture,
            "s",
            &[user("登录偶发失败，先清缓存再重试"), assistant("好的")],
        );
        let history = fixture.history();
        let scope = fixture.scope(None);
        // Two code points take the store's substring path, four its trigram
        // index; both must come back as usable hits.
        for query in ["缓存", "登录偶发"] {
            let found = search(&history, &scope, json!({"query": query}));
            assert!(
                found.starts_with(&format!("1 match for {query:?} in 1 conversation")),
                "{query}: {found}"
            );
            assert!(found.contains("先清缓存再重试"), "{query}: {found}");
        }
    }

    #[test]
    fn archive_loading_respects_its_byte_budget() {
        let fixture = Fixture::new("archive-budget");
        archive(&fixture, "s", 1, &[user("small")]);
        write_record(&fixture.archive_root(), "s", 2, &[user(&"w".repeat(5_000))]);
        let dir = fixture.archive_root().join("s");
        let small = fs::metadata(dir.join("0001.json")).expect("record").len();
        let load = archived_messages(&dir, small);
        assert!(load.found);
        assert_eq!(load.messages.len(), 1, "the oversized record is not loaded");
        assert_eq!(load.unreadable, 0);
        assert!(load.truncated);
        assert_eq!(load.bytes, small);
        let load = archived_messages(&dir, u64::MAX);
        assert_eq!(load.messages.len(), 2);
        assert!(!load.truncated);
        let missing = archived_messages(&fixture.root.join("nowhere"), u64::MAX);
        assert!(!missing.found && missing.messages.is_empty());
    }

    #[test]
    fn an_archive_scan_stops_at_its_byte_budget_and_says_so() {
        let fixture = Fixture::new("scan-budget");
        // Directories are visited most recently written first; the names also
        // break a timestamp tie the same way round.
        archive(
            &fixture,
            "zz-older",
            1,
            &[user("the login bug, first time")],
        );
        let recent = write_record(
            &fixture.archive_root(),
            "aa-recent",
            1,
            &[user("the login bug, again")],
        );
        let bytes = fs::metadata(recent).expect("record").len();
        let scope = fixture.scope(None);
        let needle = fold("login bug");
        let scan = archive_hits(&fixture.archive_root(), &scope, &needle, None, bytes);
        assert_eq!(scan.groups.len(), 1, "only the newest conversation fits");
        assert_eq!(scan.groups[0].0, "aa-recent");
        assert_eq!(scan.groups[0].1.len(), 1);
        assert!(scan.truncated);
        assert!(!scan.capped);
        let scan = archive_hits(&fixture.archive_root(), &scope, &needle, None, u64::MAX);
        assert_eq!(scan.groups.len(), 2);
        assert!(!scan.truncated);
        // A scoped search skips the other conversation before spending budget.
        let scan = archive_hits(
            &fixture.archive_root(),
            &scope,
            &needle,
            Some("zz-older"),
            u64::MAX,
        );
        assert_eq!(scan.groups.len(), 1);
        assert_eq!(scan.groups[0].0, "zz-older");
    }

    /// Real-machine smoke, opt-in like the tools crate's `live_search`: reads
    /// this machine's actual history (read-only), so the store and archive
    /// shapes are exercised against real data instead of fixtures. It prints
    /// what it found and asserts nothing about content a machine may not have.
    /// `HF_LIVE_QUERY` overrides the search phrase (default "the").
    ///
    /// `cargo test -p heartflow live_history -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn live_history_smoke() {
        let history = History::open();
        let scope = HistoryScope::default();
        let query = std::env::var("HF_LIVE_QUERY").unwrap_or_else(|_| "the".to_string());
        let found = history
            .search(&scope, &json!({"query": query, "limit": 3}))
            .expect("session_search over the real history");
        println!("== session_search {query:?} ==\n{found}");
        let newest = history
            .store
            .as_ref()
            .and_then(|store| store.list_sessions(1).ok())
            .and_then(|sessions| sessions.first().map(|summary| summary.session_id.clone()));
        if let Some(id) = newest {
            let page = history
                .read(
                    &scope,
                    &json!({"session_id": id, "limit": 3, "compact": true}),
                )
                .expect("session_read over the real history");
            println!("== session_read live ==\n{page}");
            let page = history
                .read(
                    &scope,
                    &json!({"session_id": id, "source": "archive", "limit": 3, "compact": true}),
                )
                .expect("session_read archive over the real history");
            println!("== session_read archive ==\n{page}");
        }
    }
}
