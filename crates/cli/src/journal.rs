//! Engineering journal (§41 skeleton): daily markdown files under the
//! workspace's journal directory — one `# YYYY-MM-DD` heading per UTC day,
//! `- HH:MM:SS text` bullets underneath, append-only. Written for the
//! operator (git-able, human-readable) and for later recall; entries never
//! enter the turn context unless `[journal] inject_today_head` opts in.
//!
//! Every write is best-effort: a failed journal write is silently dropped
//! and never touches the turn. The feature is opt-in — `[journal] enabled =
//! true` — so an untouched workspace journals nothing.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use runtime::TurnSummaryRecord;

/// Resolved journal settings for one workspace: the config table with
/// defaults applied, plus the directory as a real path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct JournalSettings {
    pub enabled: bool,
    pub dir: PathBuf,
    pub max_bytes_per_day: u64,
    pub inject_today_head: bool,
}

/// Resolve from the merged config layers for the workspace at `cwd`. The
/// journal directory is workspace-relative: the same `.heartflow/` root the
/// config project layer and the checkpoints live in.
pub(crate) fn settings_for(cwd: &Path) -> JournalSettings {
    let settings = provider::load_merged_settings(cwd, &crate::storage::home_dir());
    let journal = &settings.journal;
    JournalSettings {
        enabled: journal.enabled(),
        dir: cwd.join(journal.dir()),
        max_bytes_per_day: journal.max_bytes_per_day(),
        inject_today_head: journal.inject_today_head(),
    }
}

/// The last turn-summary timestamp this process journaled (ms epoch): a
/// second call with the same or older record is a replay (a save retried, a
/// hot-reload rebuild) and must not duplicate the bullet. In-process only —
/// a new process starts a new session anyway.
static LAST_TURN_AT: AtomicU64 = AtomicU64::new(0);

/// Append one bullet to today's file: `- HH:MM:SS {text}` under the day's
/// `# date` heading (created with the file). Returns false when the journal
/// is off, the day hit its byte ceiling, or the write failed — the caller
/// never treats a journal miss as an error.
fn append_line(settings: &JournalSettings, text: &str) -> bool {
    if !settings.enabled || text.trim().is_empty() {
        return false;
    }
    let (date, time) = now_date_time();
    let dir = &settings.dir;
    if std::fs::create_dir_all(dir).is_err() {
        return false;
    }
    let path = dir.join(format!("{date}.md"));
    let existing = std::fs::read_to_string(&path).unwrap_or_default();
    let new_bytes = text.len() + time.len() + 14;
    if existing.len() as u64 + new_bytes as u64 > settings.max_bytes_per_day {
        return false;
    }
    let mut out = existing;
    if out.is_empty() {
        out.push_str(&format!("# {date}\n"));
    } else if !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(&format!("- {time} {text}\n"));
    // Atomic temp+rename is for files a turn depends on; the journal is a
    // best-effort log, so a plain append matches its contract.
    std::fs::write(&path, out).is_ok()
}

/// Journal one finished turn from its summary record (§26 P2 brief): goal,
/// what changed, how it stopped. The record's `next` field already carries
/// the budget-stop marker (KI-015), so a cut turn reads as cut in the
/// journal too. Deduplicated by the record timestamp.
pub(crate) fn append_turn_summary(settings: &JournalSettings, record: &TurnSummaryRecord) -> bool {
    let last = LAST_TURN_AT.load(Ordering::Relaxed);
    if record.at <= last {
        return false;
    }
    let goal = truncate_journal(&record.goal, 80);
    let next = truncate_journal(&record.next, 160);
    let changed = if record.changed.is_empty() {
        String::new()
    } else {
        format!(" — changed {}", record.changed.join(", "))
    };
    let appended = append_line(settings, &format!("turn: {goal}{changed} → {next}"));
    if appended {
        LAST_TURN_AT.store(record.at, Ordering::Relaxed);
    }
    appended
}

/// Journal a session lifecycle event (start, exit) — a single line naming
/// where and on what transport, so a day file reads as a session timeline.
pub(crate) fn append_event(settings: &JournalSettings, text: &str) -> bool {
    append_line(settings, text)
}

/// Today's tail for turn-context injection (`inject_today_head = true`): at
/// most `max_bullets` last bullets, within `max_bytes` characters. `None`
/// when the journal is off, there is no file for today, or nothing to show.
pub(crate) fn today_tail(
    settings: &JournalSettings,
    max_bullets: usize,
    max_bytes: usize,
) -> Option<String> {
    if !settings.enabled || !settings.inject_today_head {
        return None;
    }
    let (date, _) = now_date_time();
    let content = std::fs::read_to_string(settings.dir.join(format!("{date}.md"))).ok()?;
    let bullets: Vec<&str> = content
        .lines()
        .filter(|line| line.starts_with("- "))
        .collect();
    let start = bullets.len().saturating_sub(max_bullets);
    let mut out = String::from("Engineering journal (today, latest last):");
    let mut used = out.len();
    let mut pushed = 0usize;
    for line in &bullets[start..] {
        used += line.len() + 1;
        if used > max_bytes {
            break;
        }
        out.push('\n');
        out.push_str(line);
        pushed += 1;
    }
    // Emptiness is "did anything actually get pushed" — `used` is a running
    // total of exactly what was pushed, so comparing it against `out.len()`
    // here would always be false and the tail would silently vanish.
    (pushed > 0).then_some(out)
}

/// UTC `YYYY-MM-DD` + `HH:MM:SS` from the wall clock — the date reuses
/// `crate::current_date` (main.rs owns the calendar math; a re-derived copy
/// here produced `2026-04-253.md` before this note existed). A local-time
/// zone knob is a later parameter (no local-time source in std).
fn now_date_time() -> (String, String) {
    let secs = i64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs(),
    )
    .unwrap_or(0);
    let time_of_day = secs.rem_euclid(86_400);
    let (hour, minute, second) = (
        time_of_day / 3600,
        (time_of_day % 3600) / 60,
        time_of_day % 60,
    );
    (
        crate::current_date(),
        format!("{hour:02}:{minute:02}:{second:02}"),
    )
}

fn truncate_journal(text: &str, cap: usize) -> String {
    if text.chars().count() <= cap {
        return text.to_string();
    }
    let cut: String = text.chars().take(cap).collect();
    format!("{cut}…")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(dir: &Path) -> JournalSettings {
        JournalSettings {
            enabled: true,
            dir: dir.to_path_buf(),
            max_bytes_per_day: 65_536,
            inject_today_head: false,
        }
    }

    fn write_two_days(dir: &Path) {
        let settings = settings(dir);
        // Two appends: the first creates the file with the day heading.
        assert!(append_line(
            &settings,
            "session started — deepseek-flash · cwd"
        ));
        assert!(append_line(&settings, "session saved -> /tmp/x.json"));
    }

    #[test]
    fn append_creates_the_day_file_with_heading_then_accumulates() {
        let dir =
            std::env::temp_dir().join(format!("hf-journal-{}-{}", std::process::id(), line!()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        write_two_days(&dir);
        let (date, _) = now_date_time();
        let content = std::fs::read_to_string(dir.join(format!("{date}.md"))).expect("file");
        assert!(content.starts_with(&format!("# {date}\n")), "{content}");
        assert!(content.contains("session started"), "{content}");
        assert!(content.contains("session saved"), "{content}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn disabled_or_empty_text_never_writes() {
        let dir =
            std::env::temp_dir().join(format!("hf-journal-{}-{}", std::process::id(), line!()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let mut off = settings(&dir);
        off.enabled = false;
        assert!(!append_line(&off, "nothing"));
        assert!(!append_line(&settings(&dir), "  "));
        assert_eq!(
            std::fs::read_dir(&dir).expect("dir").count(),
            0,
            "no file created"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_day_ceiling_skips_appends_without_truncating_the_file() {
        let dir =
            std::env::temp_dir().join(format!("hf-journal-{}-{}", std::process::id(), line!()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let mut tight = settings(&dir);
        tight.max_bytes_per_day = 60;
        assert!(append_line(&tight, "first entry that fits"));
        let before = std::fs::read_to_string(tight.dir.join(format!("{}.md", now_date_time().0)))
            .expect("file");
        assert!(!append_line(&tight, "this one crosses the ceiling"));
        let after = std::fs::read_to_string(tight.dir.join(format!("{}.md", now_date_time().0)))
            .expect("file");
        assert_eq!(before, after, "the file is untouched, never truncated");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn turn_summaries_dedupe_on_the_record_timestamp() {
        let dir =
            std::env::temp_dir().join(format!("hf-journal-{}-{}", std::process::id(), line!()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        LAST_TURN_AT.store(0, Ordering::Relaxed);
        let record = TurnSummaryRecord {
            at: 1_765_000_000_000,
            goal: "analyze the folder".to_string(),
            changed: vec!["a.rs".to_string()],
            open: Vec::new(),
            commands: Vec::new(),
            next: "next step".to_string(),
        };
        let settings = settings(&dir);
        assert!(append_turn_summary(&settings, &record));
        assert!(!append_turn_summary(&settings, &record), "replay skipped");
        assert!(
            !append_turn_summary(
                &settings,
                &TurnSummaryRecord {
                    at: 1_765_000_000_000 - 1,
                    ..record.clone()
                }
            ),
            "an older record is a replay too"
        );
        let (date, _) = now_date_time();
        let content = std::fs::read_to_string(dir.join(format!("{date}.md"))).expect("file");
        assert_eq!(
            content
                .lines()
                .filter(|line| line.contains("turn:"))
                .count(),
            1,
            "exactly one turn bullet: {content}"
        );
        assert!(content.contains("analyze the folder"));
        assert!(content.contains("changed a.rs"));
        LAST_TURN_AT.store(0, Ordering::Relaxed);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn long_fields_are_truncated_to_keep_the_day_readable() {
        let dir =
            std::env::temp_dir().join(format!("hf-journal-{}-{}", std::process::id(), line!()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        LAST_TURN_AT.store(0, Ordering::Relaxed);
        let record = TurnSummaryRecord {
            at: 42,
            goal: "g".repeat(200),
            changed: Vec::new(),
            open: Vec::new(),
            commands: Vec::new(),
            next: "n".repeat(400),
        };
        assert!(append_turn_summary(&settings(&dir), &record));
        let (date, _) = now_date_time();
        let content = std::fs::read_to_string(dir.join(format!("{date}.md"))).expect("file");
        assert!(
            content.contains('…'),
            "the truncation marker shows: {content}"
        );
        assert!(content.chars().count() < 600, "{content}");
        LAST_TURN_AT.store(0, Ordering::Relaxed);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn today_tail_reads_the_last_bullets_when_injection_is_on() {
        let dir =
            std::env::temp_dir().join(format!("hf-journal-{}-{}", std::process::id(), line!()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let mut settings = settings(&dir);
        settings.inject_today_head = true;
        write_two_days(&dir);
        let tail = today_tail(&settings, 1, 2_000);
        eprintln!("DEBUG tail: {tail:?} dir: {}", settings.dir.display());
        let tail = tail.expect("tail");
        assert!(tail.contains("Engineering journal"), "{tail}");
        assert!(tail.contains("session saved"), "{tail}");
        assert!(!tail.contains("session started"), "one bullet only: {tail}");
        // Injection off: no tail even with content.
        settings.inject_today_head = false;
        assert!(today_tail(&settings, 1, 2_000).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
