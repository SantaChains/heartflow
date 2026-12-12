//! Memory promotion pipeline skeleton (§40 P2 back half): recurring signals
//! from ledgers that already exist — turn summaries, the read ledger, plan
//! wrap-up pitfalls — are aggregated into a small number of *proposals* and
//! surfaced once at the turn boundary. The pipeline never writes MEMORY.md
//! itself: `notice` mode hands the candidate to the operator (`/remember`),
//! `agent` mode asks the model to persist it through the Prompt-gated
//! `memory_append` — both go through the existing approval paths, and every
//! approved write lands in the `memory_history` audit table (§33 P1).
//!
//! Everything is opt-in: `[memory.promotion] enabled` defaults to false, so
//! an untouched workspace proposes nothing and the plan wrap-up keeps its
//! legacy silent pitfall write. Settings are re-read from the merged config
//! layers on every call (the journal pattern), so two-layer overrides and
//! hot reload come for free.

use std::path::Path;

use runtime::{query_keywords, TurnSummaryRecord};
use store::memory_candidates;

/// Resolved promotion settings for one workspace: the config table with
/// defaults applied, plus the proposal mode as a flag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PromotionSettings {
    pub enabled: bool,
    pub min_repeats: usize,
    pub window_turns: usize,
    pub per_turn_proposals: usize,
    /// `mode = "agent"`: the reminder addresses the model (persist it via
    /// `memory_append`) instead of the operator (`/remember`).
    pub agent_mode: bool,
}

/// Resolve from the merged config layers for the workspace at `cwd`.
pub(crate) fn settings_for(cwd: &Path) -> PromotionSettings {
    let settings = provider::load_merged_settings(cwd, &crate::storage::home_dir());
    let promotion = &settings.memory;
    PromotionSettings {
        enabled: promotion.enabled(),
        min_repeats: promotion.min_repeats(),
        window_turns: promotion.window_turns(),
        per_turn_proposals: promotion.per_turn_proposals(),
        agent_mode: promotion.mode() == "agent",
    }
}

/// One aggregated promotion candidate. `text` is the proposed memory bullet,
/// kept factual so an approved write reads as knowledge rather than as
/// telemetry; `key` is the cooldown identity — deliberately independent of
/// volatile counts, so a recurring theme whose repeat total ticks from 3x to
/// 4x does not nag twice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PromotionCandidate {
    pub source: &'static str,
    pub text: String,
    pub key: String,
}

impl PromotionCandidate {
    fn new(source: &'static str, text: String, key: String) -> Self {
        Self { source, text, key }
    }
}

/// Plan wrap-up pitfalls (§40.4): task notes that failed every attempt and
/// were skipped. The same filter the legacy `record_pitfalls` applies — when
/// promotion is enabled those notes route here instead of silently landing
/// in MEMORY.md, and the write only happens after an approval.
#[must_use]
pub(crate) fn plan_pitfalls(notes: &[String]) -> Vec<PromotionCandidate> {
    notes
        .iter()
        .filter(|note| note.contains("SKIPPED"))
        .map(|note| PromotionCandidate::new("pitfall", note.clone(), note.clone()))
        .collect()
}

/// Hot files (§40.4 `read_ledger_hot`): paths whose re-read totals crossed
/// the repeat threshold — "this project's work keeps starting by reading X"
/// is typical promotable knowledge. `hot` comes from the read ledger's
/// per-path totals, hottest first; the input is data, not the ledger, so the
/// function stays pure.
#[must_use]
pub(crate) fn read_ledger_hot(hot: &[(String, u64)]) -> Vec<PromotionCandidate> {
    hot.iter()
        .map(|(path, times)| {
            PromotionCandidate::new(
                "hot file",
                format!("project work keeps re-reading {path} ({times}x per session)"),
                path.clone(),
            )
        })
        .collect()
}

/// Recurring requests (§40.4 `summary_repeats`): goals that keep coming back
/// within the newest `window_turns` summaries. Similarity reuses the FTS5
/// trigram ranking of [`memory_candidates`] (§33 P1); the query goes through
/// [`runtime::query_keywords`] so the §40 P0 stopword tables decide what
/// counts as a topic — without them every goal containing "the" would
/// cluster with every other. CJK-only goals rank weakly under trigram
/// matching (two-char bigrams sit below the trigram minimum); that is an
/// inherent limit of the index, noted here rather than papered over.
///
/// A cluster is anchored on its first occurrence and its members are
/// consumed, so one recurring theme yields exactly one candidate. Pure:
/// takes the records, returns the proposals.
#[must_use]
pub(crate) fn summary_repeats(
    records: &[TurnSummaryRecord],
    window_turns: usize,
    min_repeats: usize,
) -> Vec<PromotionCandidate> {
    // Below two repeats the signal is meaningless; the config parser also
    // treats zero as unset, but a direct caller gets the same protection.
    if min_repeats < 2 || window_turns == 0 {
        return Vec::new();
    }
    let start = records.len().saturating_sub(window_turns);
    let goals: Vec<String> = records[start..]
        .iter()
        .map(|record| record.goal.trim().to_string())
        .filter(|goal| !goal.is_empty())
        .collect();
    let mut claimed = vec![false; goals.len()];
    let mut out = Vec::new();
    for (index, goal) in goals.iter().enumerate() {
        if claimed[index] {
            continue;
        }
        let query = query_keywords(goal);
        if query.is_empty() {
            continue;
        }
        let others: Vec<String> = goals[index + 1..].to_vec();
        let hits = memory_candidates(&others, &query, others.len());
        let repeats = hits.len() + 1;
        if repeats < min_repeats {
            continue;
        }
        for hit in &hits {
            claimed[index + 1 + hit.index] = true;
        }
        claimed[index] = true;
        out.push(PromotionCandidate::new(
            "repeat",
            format!(
                "this request keeps recurring ({repeats}x in the last {window_turns} turns): {goal}"
            ),
            goal.to_lowercase(),
        ));
    }
    out
}

/// Where an approved candidate should land (§40 P2: the layer rule is a
/// single pure function — a disputed default is a one-function fix, and the
/// write is approved either way, so the operator can always correct it).
/// Text naming repo paths, source trees or build/tool commands reads as
/// project knowledge; everything else defaults to the user layer.
#[must_use]
pub(crate) fn decide_layer(text: &str) -> &'static str {
    const COMMANDS: [&str; 12] = [
        "cargo ", "rustc ", "npm ", "pnpm ", "yarn ", "python ", "pip ", "pytest", "make ",
        "gradle", "dotnet ", "go build",
    ];
    const EXTENSIONS: [&str; 12] = [
        ".rs", ".ts", ".tsx", ".js", ".py", ".toml", ".json", ".md", ".yaml", ".yml", ".lock",
        ".sql",
    ];
    let lower = text.to_lowercase();
    let pathy = lower.contains('/') || lower.contains('\\');
    let command = COMMANDS.iter().any(|marker| lower.contains(marker));
    let extension = EXTENSIONS.iter().any(|marker| lower.contains(marker));
    if pathy || command || extension {
        "project"
    } else {
        "user"
    }
}

/// Aggregate the three signal sources into at most `cap` candidates, dropping
/// anything already proposed this session (`proposed_keys`, the cooldown
/// ledger keyed by [`PromotionCandidate::key`]) and duplicates within the
/// batch. Order is by source weight: a failed-and-skipped task is the
/// loudest signal, then hot files, then recurring requests.
#[must_use]
pub(crate) fn collect_candidates(
    pending_pitfalls: &[String],
    hot_files: &[(String, u64)],
    summaries: &[TurnSummaryRecord],
    proposed_keys: &[String],
    settings: &PromotionSettings,
) -> Vec<PromotionCandidate> {
    let mut candidates = plan_pitfalls(pending_pitfalls);
    candidates.extend(read_ledger_hot(hot_files));
    candidates.extend(summary_repeats(
        summaries,
        settings.window_turns,
        settings.min_repeats,
    ));
    let mut seen: Vec<String> = proposed_keys
        .iter()
        .map(|key| key.trim().to_lowercase())
        .collect();
    candidates.retain(|candidate| {
        let key = candidate.key.trim().to_lowercase();
        if seen.contains(&key) {
            return false;
        }
        seen.push(key);
        true
    });
    candidates.truncate(settings.per_turn_proposals);
    candidates
}

/// Render the proposal face. `notice` mode speaks to the operator and names
/// the layer [`decide_layer`] picked; `agent` mode addresses the model and
/// asks for a `memory_append` — the Prompt gate still stands between the
/// model and the file, so the write stays approved either way.
#[must_use]
pub(crate) fn render_proposals(
    candidates: &[PromotionCandidate],
    agent_mode: bool,
) -> Option<String> {
    candidates.first()?;
    let mut out = if agent_mode {
        String::from(
            "Memory promotion candidates — if one is durable knowledge worth keeping, \
             persist it now with the memory_append tool into the layer named per line:",
        )
    } else {
        String::from("Memory promotion candidates (nothing is written until confirmed):")
    };
    for candidate in candidates {
        let layer = decide_layer(&candidate.text);
        if agent_mode {
            out.push_str(&format!(
                "\n- [{}] {} ({layer})",
                candidate.source, candidate.text
            ));
        } else {
            out.push_str(&format!(
                "\n- [{}] {} ({layer} memory — keep it with /remember, or ask for memory_append)",
                candidate.source, candidate.text
            ));
        }
    }
    Some(out)
}

/// The turn-boundary reminder (§27 P3 source): build this turn's candidates
/// from the session ledgers, mark them proposed so the same theme never
/// nags twice in one session, and hand the section to the reminder
/// controller — which still caps the whole optional group at two.
pub(crate) fn promotion_reminder(state: &crate::storage::SessionShared) -> Option<String> {
    let cwd = std::env::current_dir().ok()?;
    let settings = settings_for(&cwd);
    reminder_with_settings(state, &settings)
}

/// The reminder body with settings injected — the testable core; the shell
/// above only resolves the workspace config.
fn reminder_with_settings(
    state: &crate::storage::SessionShared,
    settings: &PromotionSettings,
) -> Option<String> {
    if !settings.enabled {
        return None;
    }
    let (summaries, pending, hot_files, proposed_keys) = {
        let mut guard = crate::storage::lock_state(state);
        let summaries = guard.turn_summaries.clone();
        let pending = std::mem::take(&mut guard.promotion_pending);
        let hot_files = guard.read_ledger.hot_entries(settings.min_repeats as u64);
        let proposed_keys = guard.promotion_proposed.clone();
        (summaries, pending, hot_files, proposed_keys)
    };
    let candidates = collect_candidates(&pending, &hot_files, &summaries, &proposed_keys, settings);
    if candidates.is_empty() {
        return None;
    }
    let rendered = render_proposals(&candidates, settings.agent_mode)?;
    {
        let mut guard = crate::storage::lock_state(state);
        for candidate in &candidates {
            let key = candidate.key.trim().to_lowercase();
            if !guard.promotion_proposed.contains(&key) {
                guard.promotion_proposed.push(key);
            }
        }
    }
    Some(rendered)
}

/// Plan/spec wrap-up routing (§40: fold the silent `record_pitfalls` special
/// case into the pipeline). Returns false when promotion is off — the caller
/// then keeps the legacy silent write, so the default behaviour is
/// byte-identical to before this module existed.
pub(crate) fn route_pitfalls(
    state: &crate::storage::SessionShared,
    cwd: &Path,
    notes: &[String],
) -> bool {
    let enabled = settings_for(cwd).enabled;
    route_pitfalls_with(state, enabled, notes)
}

/// The routing body with the switch injected — the testable core.
fn route_pitfalls_with(
    state: &crate::storage::SessionShared,
    enabled: bool,
    notes: &[String],
) -> bool {
    if !enabled {
        return false;
    }
    let mut guard = crate::storage::lock_state(state);
    guard.promotion_pending.extend(
        plan_pitfalls(notes)
            .into_iter()
            .map(|candidate| candidate.text),
    );
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    fn summary(goal: &str) -> TurnSummaryRecord {
        TurnSummaryRecord {
            at: 0,
            goal: goal.to_string(),
            changed: Vec::new(),
            commands: Vec::new(),
            open: Vec::new(),
            next: String::new(),
        }
    }

    fn settings() -> PromotionSettings {
        PromotionSettings {
            enabled: true,
            min_repeats: 3,
            window_turns: 20,
            per_turn_proposals: 5,
            agent_mode: false,
        }
    }

    #[test]
    fn plan_pitfalls_keep_only_skipped_notes() {
        let notes = vec![
            "[T1] write docs -> done".to_string(),
            "[T2] run e2e suite -> SKIPPED after 3 failed attempts".to_string(),
        ];
        let pitfalls = plan_pitfalls(&notes);
        assert_eq!(pitfalls.len(), 1);
        assert!(pitfalls[0].text.contains("SKIPPED"));
    }

    #[test]
    fn recurring_goals_cluster_once_and_off_topic_goals_stay_silent() {
        let records: Vec<TurnSummaryRecord> = [
            "why does the streaming test flake on windows",
            "explain the retry backoff design",
            "why does the streaming test flake on windows",
            "fix the dock rendering order",
            "streaming test flake on windows again",
        ]
        .iter()
        .map(|goal| summary(goal))
        .collect();
        let repeats = summary_repeats(&records, 20, 3);
        assert_eq!(repeats.len(), 1, "{repeats:?}");
        assert!(
            repeats[0].text.contains("streaming test flake"),
            "{repeats:?}"
        );
        assert!(repeats[0].text.contains("3x"), "{repeats:?}");
        // The key is the goal itself, not the volatile repeat count.
        assert_eq!(
            repeats[0].key,
            "why does the streaming test flake on windows"
        );
        // A single occurrence of another goal never reaches the bar.
        let single = [summary("explain the retry backoff design")];
        assert!(summary_repeats(&single, 20, 3).is_empty());
    }

    #[test]
    fn degenerate_thresholds_and_windows_propose_nothing() {
        let records = vec![summary("recurring theme about compaction"); 3];
        assert!(
            summary_repeats(&records, 20, 1).is_empty(),
            "min_repeats < 2 is meaningless"
        );
        assert!(
            summary_repeats(&records, 0, 3).is_empty(),
            "empty window scans nothing"
        );
        assert!(summary_repeats(&[], 20, 3).is_empty());
    }

    #[test]
    fn the_window_limits_how_far_back_repeats_are_scanned() {
        // A triple that meets the bar sits at the very start; fresh noise
        // pushes it out of a 20-turn window.
        let mut records = vec![summary("old recurring theme about compaction"); 3];
        records.extend(vec![summary("brand new unrelated task appears"); 19]);
        let in_window = summary_repeats(&records, 20, 3);
        assert!(
            in_window.iter().all(|c| !c.key.contains("compaction")),
            "the old cluster is outside the window: {in_window:?}"
        );
        // Widening the window to cover the whole session brings it back —
        // exactly one candidate for the old theme, whatever else clusters.
        let widened = summary_repeats(&records, records.len(), 3);
        assert_eq!(
            widened
                .iter()
                .filter(|c| c.key.contains("compaction"))
                .count(),
            1
        );
    }

    #[test]
    fn hot_files_render_a_factual_bullet_keyed_by_path() {
        let hot = vec![("crates/api/src/retry.rs".to_string(), 4u64)];
        let candidates = read_ledger_hot(&hot);
        assert_eq!(candidates.len(), 1);
        assert!(candidates[0].text.contains("retry.rs"), "{candidates:?}");
        assert!(candidates[0].text.contains("4x"), "{candidates:?}");
        assert_eq!(candidates[0].key, "crates/api/src/retry.rs");
    }

    #[test]
    fn layer_rule_sends_repo_and_tooling_to_project_and_taste_to_user() {
        assert_eq!(
            decide_layer("project work keeps re-reading src/lib.rs (4x)"),
            "project"
        );
        assert_eq!(
            decide_layer("always run cargo test before committing"),
            "project"
        );
        assert_eq!(
            decide_layer("the operator prefers concise answers without emoji"),
            "user"
        );
    }

    #[test]
    fn collect_caps_dedups_and_respects_the_cooldown_ledger() {
        let pending = vec!["[T2] run e2e suite -> SKIPPED after 3 failed attempts".to_string()];
        let hot = vec![("src/lib.rs".to_string(), 5u64)];
        let summaries = vec![summary("why does the streaming test flake"); 3];
        let all = collect_candidates(&pending, &hot, &summaries, &[], &settings());
        assert_eq!(all.len(), 3);
        assert_eq!(all[0].source, "pitfall", "pitfalls rank first");
        // Already-proposed keys drop out on the next round.
        let keys: Vec<String> = all.iter().map(|c| c.key.clone()).collect();
        let again = collect_candidates(&pending, &hot, &summaries, &keys, &settings());
        assert!(again.is_empty(), "{again:?}");
        // The per-turn cap wins over the source list.
        let mut tight = settings();
        tight.per_turn_proposals = 1;
        assert_eq!(
            collect_candidates(&pending, &hot, &summaries, &[], &tight).len(),
            1
        );
    }

    #[test]
    fn notice_and_agent_faces_differ_and_name_the_layer() {
        let candidates = vec![PromotionCandidate::new(
            "pitfall",
            "[T2] run e2e suite -> SKIPPED after 3 failed attempts".to_string(),
            "key".to_string(),
        )];
        let notice = render_proposals(&candidates, false).expect("notice");
        assert!(
            notice.contains("nothing is written until confirmed"),
            "{notice}"
        );
        assert!(notice.contains("/remember"), "{notice}");
        assert!(
            notice.contains("user memory"),
            "a SKIPPED note has no repo marker: {notice}"
        );
        let agent = render_proposals(&candidates, true).expect("agent");
        assert!(agent.contains("memory_append"), "{agent}");
        assert!(!agent.contains("/remember"), "{agent}");
        assert!(render_proposals(&[], false).is_none());
    }

    #[test]
    fn reminder_is_silent_when_disabled_and_proposes_once_when_enabled() {
        let state = Arc::new(Mutex::new(crate::storage::SessionState::default()));
        let mut off = settings();
        off.enabled = false;
        {
            let mut guard = crate::storage::lock_state(&state);
            guard.turn_summaries = vec![summary("why does the streaming test flake"); 3];
        }
        assert!(
            reminder_with_settings(&state, &off).is_none(),
            "off proposes nothing"
        );
        let first = reminder_with_settings(&state, &settings()).expect("enabled proposes");
        assert!(first.contains("recurring"), "{first}");
        assert!(
            reminder_with_settings(&state, &settings()).is_none(),
            "the same theme never nags twice"
        );
    }

    #[test]
    fn route_pitfalls_arms_the_next_turn_and_off_keeps_the_legacy_path() {
        let state = Arc::new(Mutex::new(crate::storage::SessionState::default()));
        let notes = vec!["[T1] ship it -> SKIPPED after 3 failed attempts".to_string()];
        // Off: the caller keeps the legacy silent write, nothing is armed.
        assert!(!route_pitfalls_with(&state, false, &notes));
        assert!(crate::storage::lock_state(&state)
            .promotion_pending
            .is_empty());
        assert!(route_pitfalls_with(&state, true, &notes));
        let first = reminder_with_settings(&state, &settings()).expect("armed pitfall surfaces");
        assert!(first.contains("SKIPPED"), "{first}");
        assert!(
            reminder_with_settings(&state, &settings()).is_none(),
            "pending is consumed with the first proposal"
        );
    }
}
