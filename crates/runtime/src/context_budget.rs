//! Tiered context injection (roadmap §27 P1): section-index projection with
//! request-driven on-demand loading.
//!
//! The problem this solves is measured, not hypothetical: a repo's
//! `AGENTS.md` is injected verbatim on every request and dwarfs every other
//! source (36,930 of 42,439 bytes in this repo). Skills already use the right
//! shape — name/description/path always, full text only when matched — but
//! instruction files and rules did not.
//!
//! Design constraints that shape this module:
//! - **Stable prefix**: T0/T1 sections live before `SYSTEM_PROMPT_DYNAMIC_BOUNDARY`.
//!   Whatever we inject there must be stable across requests for provider
//!   prompt caching, so selection by the *current request* happens in T3
//!   (`build_turn_context`), never here. This module therefore only produces
//!   an index for T1 and an on-demand section for T3.
//! - **No hidden prose**: a section never silently disappears. When budgeted
//!   out it is replaced by an index entry carrying its path, line span and a
//!   short gist, plus an explicit instruction to read the file with a tool.
//! - **Deterministic**: no embeddings, no model call, no new dependency.
//!   Matching is case-insensitive token overlap over identifiers and paths,
//!   guarded by a minimum token length, stopword tables, word boundaries on
//!   ASCII, and per-KB score normalization (§40 P0) so a generic two-character
//!   suffix cannot drag a whole contract section into the context.

use std::fmt::Write as _;

/// A markdown section cut from one instruction file. Line numbers are 1-based
/// so the index can point the model straight at the region to read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextSection {
    pub path: String,
    pub title: String,
    pub start_line: usize,
    pub end_line: usize,
    pub body: String,
}

/// One line of the always-visible index. Deliberately compact: path + line
/// span + title + gist. Full text is fetched only on a match.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextIndexEntry {
    pub path: String,
    pub title: String,
    pub start_line: usize,
    pub end_line: usize,
    pub gist: String,
    pub bytes: usize,
}

/// Result of projecting one or more documents: a compact index for T1 plus
/// the full sections retained for T3 matching.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ContextIndex {
    pub entries: Vec<ContextIndexEntry>,
    pub sections: Vec<ContextSection>,
    /// Bytes of the original documents that the index replaces.
    pub saved_bytes: usize,
}

/// Split one markdown document into top-level (`## `) sections. Text before
/// the first heading is dropped from the index: it is title/front-matter that
/// carries no per-section instruction, and stays in the on-disk file.
///
/// A file with no `##` headings yields no sections — callers must keep the
/// original full-injection fallback for such files so nothing is lost.
#[must_use]
pub fn split_sections(path: &str, content: &str) -> Vec<ContextSection> {
    let lines: Vec<&str> = content.lines().collect();
    let mut heads: Vec<(usize, String)> = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        if let Some(rest) = line.strip_prefix("## ") {
            let title = rest.trim().to_string();
            if !title.is_empty() {
                heads.push((index, title));
            }
        }
    }
    if heads.is_empty() {
        return Vec::new();
    }
    heads
        .iter()
        .enumerate()
        .map(|(position, (start, title))| {
            let end = heads
                .get(position + 1)
                .map_or(lines.len(), |(next, _)| *next);
            let body = lines[*start..end].join("\n");
            ContextSection {
                path: path.to_string(),
                title: title.clone(),
                start_line: start + 1,
                end_line: end,
                body,
            }
        })
        .collect()
}

/// First non-empty, non-heading line of a section, truncated on a character
/// boundary. Used as the index gist so the model can judge relevance without
/// the full body.
fn section_gist(section: &ContextSection, limit: usize) -> String {
    for line in section.body.lines().skip(1) {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        return truncate_utf8(trimmed, limit);
    }
    String::new()
}

/// Build an index from already-split sections. `original_bytes` is the total
/// size of the source documents — `saved_bytes` reports the projection gain.
#[must_use]
pub fn build_index(
    sections: Vec<ContextSection>,
    original_bytes: usize,
    gist_limit: usize,
) -> ContextIndex {
    let entries = sections
        .iter()
        .map(|section| ContextIndexEntry {
            path: section.path.clone(),
            title: section.title.clone(),
            start_line: section.start_line,
            end_line: section.end_line,
            gist: section_gist(section, gist_limit),
            bytes: section.body.len(),
        })
        .collect();
    let indexed_bytes: usize = sections.iter().map(|section| section.body.len()).sum();
    let saved_bytes = original_bytes.saturating_sub(indexed_bytes);
    ContextIndex {
        entries,
        sections,
        saved_bytes,
    }
}

/// Render the always-visible index for the T1 section. One line per section:
/// `path:LINE-LINE — title — gist`. The trailing instruction is the explicit
/// contract that makes this progressive disclosure instead of silent loss.
#[must_use]
pub fn render_index(index: &ContextIndex) -> String {
    let mut out = String::from(
        "Workspace constraint index (operator-provided; read the relevant \
         section with read_file before relying on it). Workspace rules only \
         narrow permissions — they never grant them.",
    );
    // Group by path: repeating a long absolute path on every line is itself a
    // budget leak (a 15-section file paid that 15 times).
    let mut by_path: Vec<(&str, Vec<&ContextIndexEntry>)> = Vec::new();
    for entry in &index.entries {
        match by_path.iter_mut().find(|(path, _)| *path == entry.path) {
            Some((_, group)) => group.push(entry),
            None => by_path.push((&entry.path, vec![entry])),
        }
    }
    for (path, group) in by_path {
        let _ = write!(out, "\n\n{path}:");
        for entry in group {
            let _ = write!(
                out,
                "\n  - {}-{} — {} — {}",
                entry.start_line, entry.end_line, entry.title, entry.gist
            );
        }
    }
    out
}

/// Case-insensitive tokens: ASCII runs of length ≥ [`MIN_ASCII_TOKEN`] and
/// CJK runs split per character pair, minus the stopword tables. Used only
/// for relevance ranking — no persistence, no embedding. Kept small so a long
/// request cannot blow up the scan.
fn request_tokens(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut ascii = String::new();
    let mut cjk: Vec<char> = Vec::new();
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.' | '/') {
            ascii.push(ch.to_ascii_lowercase());
        } else {
            if ascii.len() >= MIN_ASCII_TOKEN {
                push_kept(&mut tokens, std::mem::take(&mut ascii));
            } else {
                ascii.clear();
            }
        }
        if is_cjk(ch) {
            cjk.push(ch);
        } else if cjk.len() >= 2 {
            for pair in cjk.windows(2) {
                push_kept(&mut tokens, pair.iter().collect());
            }
            cjk.clear();
        } else {
            cjk.clear();
        }
    }
    if ascii.len() >= MIN_ASCII_TOKEN {
        push_kept(&mut tokens, ascii);
    }
    if cjk.len() >= 2 {
        for pair in cjk.windows(2) {
            push_kept(&mut tokens, pair.iter().collect());
        }
    }
    tokens
}

/// The topic-bearing keywords of a request, whitespace-joined: the same
/// token filter the relevance scorer uses (stopword tables included),
/// packaged as a ready query for store's FTS5 trigram ranking. Public so the
/// §40 promotion pipeline reuses the noise tables instead of re-deriving a
/// second copy that would drift.
#[must_use]
pub fn query_keywords(text: &str) -> String {
    request_tokens(text).join(" ")
}

/// ASCII tokens shorter than this never become a request token (§40 D40.1):
/// two-character identifiers like `md`, `go`, `ai`, `ui`, `db`, `sh` are
/// generic suffixes that collide with every contract document — the §40.1
/// repro pulled a 200-line section in on the strength of `md` alone.
const MIN_ASCII_TOKEN: usize = 3;

/// Universal function words: they carry no topic and appear in any prose.
/// Kept small and conservative — a token on this list can never match again,
/// so anything plausibly meaningful stays off it.
const ASCII_STOPWORDS: [&str; 12] = [
    "the", "and", "for", "with", "this", "that", "you", "your", "are", "was", "not", "but",
];

/// CJK bigrams that appear in any request and any prose alike; they dilute
/// scores without naming a topic (§40 D40.1).
const CJK_STOP_BIGRAMS: [&str; 18] = [
    "怎么", "什么", "这个", "那个", "一下", "可以", "如何", "还是", "就是", "但是", "如果", "所以",
    "我们", "自己", "时候", "现在", "这样", "那样",
];

fn push_kept(tokens: &mut Vec<String>, token: String) {
    let noise = if token.is_ascii() {
        ASCII_STOPWORDS.contains(&token.as_str())
    } else {
        CJK_STOP_BIGRAMS.contains(&token.as_str())
    };
    if !noise {
        tokens.push(token);
    }
}

fn is_cjk(ch: char) -> bool {
    matches!(ch, '\u{4e00}'..='\u{9fff}' | '\u{3400}'..='\u{4dbf}')
}

/// Count a token's occurrences in `body`, case-insensitively, capped to avoid
/// a pathological repeated token dominating the score. ASCII tokens must land
/// on a word boundary (§40 D40.2): `mod` inside `mode` or `md5` is not a
/// mention. `_ - . /` count as boundaries, so `step-budget` legitimately
/// contains `budget` and `.md` contains nothing tokenizable anyway.
fn occurrences(body: &str, token: &str) -> usize {
    if token.is_empty() {
        return 0;
    }
    if token.is_ascii() {
        let lower = body.to_ascii_lowercase();
        let bytes = lower.as_bytes();
        let mut count = 0;
        let mut offset = 0;
        while let Some(found) = lower[offset..].find(token) {
            let at = offset + found;
            let end = at + token.len();
            let before = at == 0 || !bytes[at - 1].is_ascii_alphanumeric();
            let after = end >= bytes.len() || !bytes[end].is_ascii_alphanumeric();
            if before && after {
                count += 1;
                if count >= 4 {
                    return count;
                }
                offset = end;
            } else {
                offset = at + 1;
            }
        }
        count
    } else {
        body.matches(token).take(4).count()
    }
}

/// A ranked section hit for the T3 on-demand section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextHit {
    pub section: ContextSection,
    /// Size-normalized relevance weight: hits per KB of section body (§40
    /// D40.4), title matches weighted triple. Zero never reaches a hit.
    pub score: usize,
    /// §40 D40.3: the score came from the title alone — no request token hit
    /// the body. Such a hit loads the index line plus the read_file contract
    /// instead of the body: a title collision is a pointer, not evidence the
    /// section's contents are on topic.
    pub title_only: bool,
}

/// The score is size-normalized (§40 D40.4): hits per [`DENSITY_SCALE`] bytes
/// of section body, not an absolute count. A single stray mention in a
/// multi-KB section used to score the same as a tight section's direct hit;
/// density starves the former (it rounds to zero). The scale pins the
/// survival line at roughly one direct hit per 4 KB — calibrated on this
/// repo's real AGENTS.md, whose ~12 KB 配置键 section carries ~10 on-topic
/// hits and must survive while an 8 KB section with one stray mention must
/// not.
const DENSITY_SCALE: usize = 4_096;

/// §45 P0 (B4): session-scoped hit ledger for T3 selection, keyed by
/// `{path}#{title}`. A section that matched an earlier request in this
/// session is evidence of active relevance — the counter-signal to context
/// rot (Chroma: recall degrades long before the window fills). The ledger
/// never *creates* relevance: it only strengthens sections that already
/// scored positive, breaking ties toward repeatedly-on-topic material.
pub type SectionHits = std::collections::BTreeMap<String, u32>;

/// Stable key for one section in the hit ledger.
#[must_use]
pub fn section_hit_key(path: &str, title: &str) -> String {
    format!("{path}#{title}")
}

/// Each recorded prior hit contributes a quarter of a "raw hit per 4 KB"
/// unit, capped at four hits: a mild prior, never dominant over a direct
/// on-topic hit in the current request.
const HIT_BONUS_UNIT: usize = DENSITY_SCALE / 4;
const HIT_BONUS_CAP: u32 = 4;

/// [`match_sections`] with the session hit ledger applied (§45 P0, B4).
#[must_use]
pub fn match_sections_with_hits(
    index: &ContextIndex,
    request: &str,
    limit: usize,
    hits: &SectionHits,
) -> Vec<ContextHit> {
    if hits.is_empty() {
        return match_sections(index, request, limit);
    }
    if limit == 0 {
        return Vec::new();
    }
    let tokens = request_tokens(request);
    if tokens.is_empty() {
        return Vec::new();
    }
    let mut scored: Vec<(usize, usize, bool, ContextSection)> = index
        .sections
        .iter()
        .enumerate()
        .filter_map(|(position, section)| {
            let title_score: usize = tokens
                .iter()
                .map(|token| occurrences(&section.title, token))
                .sum();
            let content = section.body.split_once('\n').map_or("", |(_, rest)| rest);
            let body_score: usize = tokens.iter().map(|token| occurrences(content, token)).sum();
            let raw = title_score.saturating_mul(3).saturating_add(body_score);
            let density = raw.saturating_mul(DENSITY_SCALE) / section.body.len().max(1);
            (density > 0).then_some((position, density, body_score == 0, section.clone()))
        })
        .collect();
    for (_, density, _, section) in &mut scored {
        let bonus = hits
            .get(&section_hit_key(&section.path, &section.title))
            .copied()
            .unwrap_or(0)
            .min(HIT_BONUS_CAP) as usize;
        *density += bonus * HIT_BONUS_UNIT;
    }
    scored.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    scored
        .into_iter()
        .take(limit)
        .map(|(_, score, title_only, section)| ContextHit {
            section,
            score,
            title_only,
        })
        .collect()
}

/// Pick the `limit` most relevant sections for a request. Title matches are
/// weighted triple (a heading is a strong relevance signal), body matches
/// once. Only positive scores are returned: a request with no overlap loads
/// nothing. Ties break by document order for deterministic output. Scores are
/// size-normalized — see [`DENSITY_SCALE`].
#[must_use]
pub fn match_sections(index: &ContextIndex, request: &str, limit: usize) -> Vec<ContextHit> {
    if limit == 0 {
        return Vec::new();
    }
    let tokens = request_tokens(request);
    if tokens.is_empty() {
        return Vec::new();
    }
    let mut scored: Vec<(usize, usize, bool, ContextSection)> = index
        .sections
        .iter()
        .enumerate()
        .filter_map(|(position, section)| {
            let title_score: usize = tokens
                .iter()
                .map(|token| occurrences(&section.title, token))
                .sum();
            // Content = body minus its heading line. The heading IS the title,
            // so scoring it as body too double-counted every title match —
            // the ×3 title weight was really ×4, and a "title matched, body
            // never mentions it" section could not exist (§40 D40.3).
            let content = section.body.split_once('\n').map_or("", |(_, rest)| rest);
            let body_score: usize = tokens.iter().map(|token| occurrences(content, token)).sum();
            let raw = title_score.saturating_mul(3).saturating_add(body_score);
            let density = raw.saturating_mul(DENSITY_SCALE) / section.body.len().max(1);
            (density > 0).then_some((position, density, body_score == 0, section.clone()))
        })
        .collect();
    scored.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    scored
        .into_iter()
        .take(limit)
        .map(|(_, score, title_only, section)| ContextHit {
            section,
            score,
            title_only,
        })
        .collect()
}

/// Render matched sections for the T3 turn context. Bounded by `max_bytes`:
/// sections are appended whole while they fit, then truncated on a character
/// boundary so a single huge section cannot eat the whole budget. A
/// title-only hit (§40 D40.3) never carries its body: it renders as the
/// index line — path, span, gist — plus the explicit read_file contract, the
/// same progressive-disclosure shape the T1 index uses.
#[must_use]
pub fn render_hits(hits: &[ContextHit], max_bytes: usize) -> Option<String> {
    if hits.is_empty() || max_bytes == 0 {
        return None;
    }
    let mut out = String::from("Matched workspace constraints (loaded for this request):");
    let mut placed = false;
    for hit in hits {
        let header = format!(
            "\n\nFrom {}:{}-{} ({}):",
            hit.section.path, hit.section.start_line, hit.section.end_line, hit.section.title
        );
        if out.len() + header.len() >= max_bytes {
            break;
        }
        out.push_str(&header);
        placed = true;
        if hit.title_only {
            let gist = section_gist(&hit.section, MAX_GIST_CHARS);
            let _ = write!(
                out,
                "\ntitle match only, body not loaded — {gist}\n  read {} lines {}-{} with \
                 read_file if it is relevant.",
                hit.section.path, hit.section.start_line, hit.section.end_line
            );
            continue;
        }
        let room = max_bytes.saturating_sub(out.len());
        if hit.section.body.len() > room {
            out.push('\n');
            out.push_str(&truncate_utf8(&hit.section.body, room.saturating_sub(1)));
            out.push_str(" …[truncated]");
            break;
        }
        out.push('\n');
        out.push_str(&hit.section.body);
    }
    // A prefix with no section behind it is worse than no section at all: the
    // model would chase a promise nothing fulfils.
    placed.then_some(out)
}

fn truncate_utf8(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_string();
    }
    let mut end = limit.min(text.len());
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_string()
}

/// Aggregate several files into one index, preserving file order. Files with
/// no `##` headings are reported separately so callers can full-inject them.
#[must_use]
pub fn index_documents(
    documents: &[(String, String)],
    gist_limit: usize,
) -> (ContextIndex, Vec<(String, String)>) {
    let mut sections = Vec::new();
    let mut flat = Vec::new();
    let mut original_bytes = 0;
    for (path, content) in documents {
        original_bytes += content.len();
        let split = split_sections(path, content);
        if split.is_empty() {
            flat.push((path.clone(), content.clone()));
        } else {
            sections.extend(split);
        }
    }
    (build_index(sections, original_bytes, gist_limit), flat)
}

/// Per-file cap for the on-demand section. Keeps the T3 projection bounded
/// regardless of how large the indexed documents are.
pub const MAX_ON_DEMAND_BYTES: usize = 6_144;
/// Number of sections a single request may load.
pub const MAX_ON_DEMAND_SECTIONS: usize = 3;
/// Maximum characters of a section's gist in the T1 index.
pub const MAX_GIST_CHARS: usize = 96;

#[cfg(test)]
mod tests {
    use super::*;

    fn doc() -> &'static str {
        "## 定位与硬约束\ncrate 名 heartflow, MSRV 1.95, 身份不变量 FRONTIER_MODEL_NAME.\n\n\
         ## 构建与质量门\nclippy 用 -D warnings. cargo test 全绿.\n\n\
         ## 上下文注入纪律\n未经指令禁止 push, 推送会触发 release.yml 发版.\n"
    }

    #[test]
    fn splits_top_level_sections_with_one_based_lines() {
        let sections = split_sections("AGENTS.md", doc());
        assert_eq!(sections.len(), 3);
        assert_eq!(sections[0].title, "定位与硬约束");
        assert_eq!(sections[0].start_line, 1);
        assert!(sections[2].body.contains("release.yml"));
    }

    #[test]
    fn index_records_savings_and_gist() {
        let sections = split_sections("AGENTS.md", doc());
        let index = build_index(sections, doc().len(), 32);
        assert!(index.saved_bytes > 0);
        assert_eq!(index.entries.len(), 3);
        assert!(index.entries[0].gist.contains("heartflow"));
        assert!(render_index(&index).contains("read_file"));
    }

    #[test]
    fn request_matches_only_relevant_sections() {
        let sections = split_sections("AGENTS.md", doc());
        let index = build_index(sections, doc().len(), 32);
        let hits = match_sections(&index, "cargo clippy warnings 质量门", 3);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].section.title, "构建与质量门");
    }

    #[test]
    fn unrelated_request_loads_nothing() {
        let sections = split_sections("AGENTS.md", doc());
        let index = build_index(sections, doc().len(), 32);
        assert!(match_sections(&index, "zzz qqq", 3).is_empty());
    }

    #[test]
    fn title_match_outweighs_body_mention() {
        let sections = split_sections("AGENTS.md", doc());
        let index = build_index(sections, doc().len(), 32);
        let hits = match_sections(&index, "上下文注入纪律", 3);
        assert_eq!(hits[0].section.title, "上下文注入纪律");
    }

    #[test]
    fn files_without_headings_are_reported_for_fallback() {
        let (_, flat) =
            index_documents(&[("plain.md".to_string(), "just one rule".to_string())], 32);
        assert_eq!(flat.len(), 1);
    }

    #[test]
    fn render_hits_respects_byte_budget_and_char_boundaries() {
        let sections = split_sections("AGENTS.md", doc());
        let hits = match_sections(&index_for(sections), "clippy", 3);
        // The "+ …[truncated]" suffix is 15 bytes; the budget covers everything
        // before it. Assert the body was actually cut, not that it fit.
        let rendered = render_hits(&hits, 130).expect("one hit");
        assert!(rendered.ends_with("…[truncated]"));
        assert!(rendered.len() <= 130 + 15);
        assert!(rendered.is_char_boundary(rendered.len()));
    }

    #[test]
    fn render_hits_includes_small_sections_whole() {
        let sections = split_sections("AGENTS.md", doc());
        let hits = match_sections(&index_for(sections), "push release.yml", 3);
        let rendered = render_hits(&hits, MAX_ON_DEMAND_BYTES).expect("one hit");
        assert!(rendered.contains("未经指令禁止 push"));
        assert!(!rendered.contains("truncated"));
    }

    fn index_for(sections: Vec<ContextSection>) -> ContextIndex {
        build_index(sections, 1024, 32)
    }

    /// §40.1 repro: "来个md示范" once pulled a whole contract section in on
    /// the strength of the two-character suffix `md` scoring against its
    /// `.md` references. Under the length floor the token no longer exists.
    #[test]
    fn a_generic_two_char_token_no_longer_matches_anything() {
        let contract = "## 接口面\nCLI 契约如下：AGENTS.md、README.md、llms-full.txt 与 docs/src/*.md 逐项覆盖，改任一公共契约须同步 README 与 bucket notes。\n";
        let sections = split_sections("AGENTS.md", contract);
        let index = build_index(sections, contract.len(), 32);
        assert!(
            request_tokens("来个md示范")
                .iter()
                .all(|token| token != "md"),
            "{:?}",
            request_tokens("来个md示范")
        );
        assert!(match_sections(&index, "来个md示范", 3).is_empty());
    }

    /// `md` is under the length floor; 这个/怎么 are stop bigrams. Straddle
    /// bigrams across dropped words (个怎/么弄) survive tokenization — bigram
    /// noise is the density guard's job, not the stopword list's.
    #[test]
    fn short_ascii_and_stopwords_never_become_tokens() {
        assert_eq!(
            request_tokens("md 这个怎么弄"),
            vec![String::from("个怎"), String::from("么弄")]
        );
    }

    /// §40 D40.2: `ide` inside `provider`/`identity` is not a mention; the
    /// same run of characters standing alone is.
    #[test]
    fn ascii_tokens_need_word_boundaries() {
        let doc = "## 工具\nprovider 与 identity 都是完整词。\n\n## 编辑器\nide 指编辑器类工具。\n";
        let sections = split_sections("AGENTS.md", doc);
        let index = build_index(sections, doc.len(), 32);
        let hits = match_sections(&index, "ide", 3);
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert_eq!(hits[0].section.title, "编辑器");
    }

    /// §40 D40.4: one stray mention inside a multi-KB section used to
    /// qualify; per-KB density rounds it to zero, while the same mention in
    /// a tight section still hits.
    #[test]
    fn one_stray_mention_in_a_huge_section_loads_nothing() {
        let filler = "背景行。".repeat(700);
        let huge = format!("## 接口面\n{filler}\n提到一次 clippy 但整节与它无关。\n");
        let tight = "## 质量门\nclippy 是本仓的硬门。\n";
        let (index, _) =
            index_documents(&[("AGENTS.md".to_string(), format!("{huge}\n{tight}"))], 32);
        let titles: Vec<String> = match_sections(&index, "clippy 怎么配", 3)
            .into_iter()
            .map(|hit| hit.section.title)
            .collect();
        assert_eq!(titles, [String::from("质量门")]);
    }

    /// Same token count, very different sizes: the tight section outranks the
    /// diffuse one. (They used to tie on the absolute hit count.)
    #[test]
    fn density_ranks_the_tight_section_first() {
        let big = format!("## 大节\n{}\nclippy 规则在这里。\n", "填充。".repeat(100));
        let small = "## 质量门\nclippy 是硬门。\n";
        let (index, _) =
            index_documents(&[("AGENTS.md".to_string(), format!("{big}\n{small}"))], 32);
        let hits = match_sections(&index, "clippy", 3);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].section.title, "质量门");
        assert!(hits[0].score > hits[1].score);
    }

    /// §40 D40.3: a title collision loads the pointer, not the body. The
    /// body's opening line still appears — as the gist — but the section
    /// heading and the rest do not.
    #[test]
    fn title_only_hits_load_the_index_line_not_the_body() {
        let doc =
            "## 界面折叠\n留给后续批次的渲染投影设计位。\n\n## 质量门\nclippy 是本仓的硬门。\n";
        let sections = split_sections("AGENTS.md", doc);
        let hits = match_sections(&index_for(sections), "折叠", 3);
        assert_eq!(hits.len(), 1);
        assert!(hits[0].title_only, "折叠 hits the title, not the body");
        let rendered = render_hits(&hits, MAX_ON_DEMAND_BYTES).expect("one hit");
        assert!(rendered.contains("title match only"), "{rendered}");
        assert!(rendered.contains("read_file"), "{rendered}");
        // The full body (its heading line) is not injected — the gist line is.
        assert!(!rendered.contains("## 界面折叠"), "{rendered}");
        assert!(
            rendered.contains("渲染投影"),
            "the gist points at the content: {rendered}"
        );
    }

    /// A body match keeps the full-section path (§40 D40.3 applies only to
    /// hits whose score came from the title alone).
    #[test]
    fn a_body_match_still_loads_the_full_section() {
        let doc = "## 界面折叠\n折叠设计位留给后续批次。\n\n## 质量门\nclippy 是本仓的硬门。\n";
        let sections = split_sections("AGENTS.md", doc);
        let hits = match_sections(&index_for(sections), "折叠", 3);
        assert!(!hits[0].title_only);
        let rendered = render_hits(&hits, MAX_ON_DEMAND_BYTES).expect("one hit");
        assert!(rendered.contains("## 界面折叠"), "{rendered}");
        assert!(!rendered.contains("title match only"), "{rendered}");
    }
}
