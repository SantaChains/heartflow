//! Reciprocal rank fusion of per-engine result lists.
//!
//! A page several engines agree on should outrank one that a single engine put
//! first, without comparing engines' native scores. RRF gives each engine's
//! rank one vote of `1 / (k + rank)` and sums the votes.

use std::collections::HashMap;

use super::normalize::{twins, url_key, UrlKey};
use crate::web::WebSearchHit;

/// RRF dampening constant from the original paper (Cormack et al., 2009). It
/// keeps one engine's top rank from outranking agreement further down.
const RRF_K: f64 = 60.0;

/// One page as every engine agreed on it.
struct Fused {
    key: UrlKey,
    /// `(engine index, 1-based rank)` in engine order, at most one per engine.
    engine_ranks: Vec<(usize, usize)>,
    title: String,
    snippet: String,
    /// Cleaned URL of the best-ranked occurrence.
    url: String,
    best_rank: usize,
}

impl Fused {
    fn new(key: UrlKey, engine: usize, rank: usize, hit: &WebSearchHit) -> Self {
        Self {
            engine_ranks: vec![(engine, rank)],
            title: hit.title.clone(),
            snippet: hit.snippet.clone(),
            url: key.display().to_string(),
            best_rank: rank,
            key,
        }
    }

    /// Fold a later occurrence of the same page into this one.
    fn absorb(&mut self, engine: usize, rank: usize, hit: &WebSearchHit, url: &str) {
        self.add_rank(engine, rank);
        self.keep_richer_text(&hit.title, &hit.snippet);
        if rank < self.best_rank {
            self.best_rank = rank;
            self.url = url.to_string();
        }
    }

    /// Fold a whole fused page into this one (a localized twin).
    fn merge(&mut self, other: Self) {
        for (engine, rank) in other.engine_ranks {
            self.add_rank(engine, rank);
        }
        self.keep_richer_text(&other.title, &other.snippet);
        if other.best_rank < self.best_rank {
            self.best_rank = other.best_rank;
            self.url = other.url;
        }
    }

    fn add_rank(&mut self, engine: usize, rank: usize) {
        match self
            .engine_ranks
            .iter_mut()
            .find(|(seen, _)| *seen == engine)
        {
            // One engine listing a page twice says nothing new: keep its
            // best rank instead of letting the repeat vote twice.
            Some(best) => best.1 = best.1.min(rank),
            None => self.engine_ranks.push((engine, rank)),
        }
    }

    /// The longer title and snippet win; on a tie the earlier engine's stay,
    /// so the outcome never depends on which request finished first.
    fn keep_richer_text(&mut self, title: &str, snippet: &str) {
        if title.chars().count() > self.title.chars().count() {
            self.title = title.to_string();
        }
        if snippet.chars().count() > self.snippet.chars().count() {
            self.snippet = snippet.to_string();
        }
    }

    fn score(&self) -> f64 {
        self.engine_ranks
            .iter()
            .map(|(_, rank)| 1.0 / (RRF_K + *rank as f64))
            .sum()
    }
}

/// Fuse per-engine result lists, given in engine order, into at most `limit`
/// hits. Each hit records the engines that returned it and its 1-based rank in
/// each. Ordering is a pure function of the input: score descending, then
/// title, then URL, so equal scores settle the same way on every call.
pub(crate) fn fuse(engines: &[(String, Vec<WebSearchHit>)], limit: usize) -> Vec<WebSearchHit> {
    let mut pages: Vec<Fused> = Vec::new();
    let mut by_key: HashMap<String, usize> = HashMap::new();

    for (engine, (_, hits)) in engines.iter().enumerate() {
        // Rank counts only URLs with a usable key: an unparseable entry must
        // not push the results behind it down the list.
        let mut rank = 0;
        for hit in hits {
            let Some(key) = url_key(&hit.url) else {
                continue;
            };
            rank += 1;
            match by_key.get(key.exact()).copied() {
                Some(index) => pages[index].absorb(engine, rank, hit, key.display()),
                None => {
                    by_key.insert(key.exact().to_string(), pages.len());
                    pages.push(Fused::new(key, engine, rank, hit));
                }
            }
        }
    }

    // A second pass joins localized twins. It cannot be folded into the first:
    // the page without a locale may turn up after its `/en/` variant.
    let mut merged: Vec<Fused> = Vec::new();
    for page in pages {
        let host = merged
            .iter_mut()
            .position(|candidate| twins(&candidate.key, &page.key));
        match host {
            Some(index) => merged[index].merge(page),
            None => merged.push(page),
        }
    }

    merged.sort_by(|a, b| {
        b.score()
            .total_cmp(&a.score())
            .then_with(|| a.title.cmp(&b.title))
            .then_with(|| a.url.cmp(&b.url))
    });
    merged.truncate(limit);

    merged
        .into_iter()
        .map(|page| WebSearchHit {
            title: page.title,
            url: page.url,
            snippet: page.snippet,
            engines: page
                .engine_ranks
                .iter()
                .map(|&(engine, _)| engines[engine].0.clone())
                .collect(),
            ranks: page.engine_ranks.iter().map(|&(_, rank)| rank).collect(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::fuse;
    use crate::web::WebSearchHit;

    fn hit(url: impl Into<String>, title: &str, snippet: &str) -> WebSearchHit {
        WebSearchHit {
            title: title.to_string(),
            url: url.into(),
            snippet: snippet.to_string(),
            engines: Vec::new(),
            ranks: Vec::new(),
        }
    }

    fn hits(urls: &[(&str, &str, &str)]) -> Vec<WebSearchHit> {
        urls.iter()
            .map(|(url, title, snippet)| hit(*url, title, snippet))
            .collect()
    }

    fn summary(hits: &[WebSearchHit]) -> Vec<(String, Vec<String>, Vec<usize>)> {
        hits.iter()
            .map(|hit| (hit.url.clone(), hit.engines.clone(), hit.ranks.clone()))
            .collect()
    }

    #[test]
    fn cross_engine_agreement_outranks_a_single_engine_top_hit() {
        let fused = fuse(
            &[
                (
                    "ddg".to_string(),
                    hits(&[
                        ("https://only-ddg.example/", "Only ddg", "s"),
                        ("https://shared.example/spec", "Shared spec", "s"),
                        ("https://filler.example/a", "Filler a", "s"),
                        ("https://filler.example/b", "Filler b", "s"),
                        ("https://shared.example/spec", "dup", "dup"),
                    ]),
                ),
                (
                    "bing".to_string(),
                    hits(&[
                        ("https://only-bing.example/", "Only bing", "s"),
                        ("https://filler.example/c", "Filler c", "s"),
                        ("https://shared.example/spec", "Shared spec", "s"),
                    ]),
                ),
            ],
            10,
        );
        // 1/62 + 1/63 beats a lone 1/61.
        assert_eq!(fused[0].url, "https://shared.example/spec");
        assert_eq!(fused[0].engines, ["ddg", "bing"]);
        assert_eq!(fused[0].ranks, [2, 3]);
    }

    #[test]
    fn invalid_url_does_not_consume_a_rank() {
        let fused = fuse(
            &[(
                "ddg".to_string(),
                hits(&[
                    ("javascript:void(0)", "Ad", "s"),
                    ("https://first.example/", "First", "s"),
                    ("not a url", "Broken", "s"),
                    ("https://second.example/", "Second", "s"),
                ]),
            )],
            10,
        );
        assert_eq!(
            summary(&fused),
            vec![
                (
                    "https://first.example/".to_string(),
                    vec!["ddg".to_string()],
                    vec![1]
                ),
                (
                    "https://second.example/".to_string(),
                    vec!["ddg".to_string()],
                    vec![2]
                ),
            ]
        );
    }

    #[test]
    fn url_variants_merge_into_one_hit() {
        let fused = fuse(
            &[
                (
                    "ddg".to_string(),
                    hits(&[(
                        "https://example.com/doc/?utm_source=ddg&id=7#top",
                        "Doc",
                        "short",
                    )]),
                ),
                (
                    "bing".to_string(),
                    hits(&[(
                        "https://example.com/doc?id=7&fbclid=zzz",
                        "Doc",
                        "a much longer snippet",
                    )]),
                ),
            ],
            10,
        );
        assert_eq!(
            fused.len(),
            1,
            "tracking, anchor and slash variants are one page"
        );
        assert_eq!(fused[0].engines, ["ddg", "bing"]);
        assert_eq!(fused[0].snippet, "a much longer snippet");
        // The display URL is the engine's own spelling minus tracking and anchor.
        assert_eq!(fused[0].url, "https://example.com/doc/?id=7");
    }

    #[test]
    fn same_engine_repeat_votes_once_at_its_best_rank() {
        let fused = fuse(
            &[(
                "ddg".to_string(),
                hits(&[
                    ("https://example.com/a", "A", "s"),
                    ("https://example.com/a/", "A again", "s"),
                    ("https://example.com/b", "B", "s"),
                ]),
            )],
            10,
        );
        assert_eq!(fused.len(), 2);
        assert_eq!(fused[0].url, "https://example.com/a");
        assert_eq!(
            fused[0].ranks,
            [1],
            "the repeat at rank 2 must not add a vote"
        );
        assert_eq!(
            fused[1].ranks,
            [3],
            "the repeat still occupies a SERP position"
        );
    }

    #[test]
    fn localized_twin_joins_its_unprefixed_page() {
        let fused = fuse(
            &[
                (
                    "ddg".to_string(),
                    hits(&[("https://docs.example/en-us/guide", "Guide", "s")]),
                ),
                (
                    "bing".to_string(),
                    hits(&[("https://docs.example/guide", "Guide", "s")]),
                ),
            ],
            10,
        );
        assert_eq!(fused.len(), 1, "/en-us/guide and /guide are one page");
        assert_eq!(fused[0].engines, ["ddg", "bing"]);
    }

    #[test]
    fn unprefixed_page_listed_first_still_joins_its_localized_twin() {
        // Order independence: the twin without a locale arrives before `/en/`.
        let fused = fuse(
            &[
                (
                    "ddg".to_string(),
                    hits(&[("https://docs.example/guide", "Guide", "s")]),
                ),
                (
                    "bing".to_string(),
                    hits(&[("https://docs.example/en/guide", "Guide", "s")]),
                ),
            ],
            10,
        );
        assert_eq!(fused.len(), 1);
        assert_eq!(fused[0].engines, ["ddg", "bing"]);
    }

    #[test]
    fn different_locales_stay_apart() {
        let fused = fuse(
            &[
                (
                    "ddg".to_string(),
                    hits(&[("https://docs.example/en/guide", "Guide", "s")]),
                ),
                (
                    "bing".to_string(),
                    hits(&[
                        ("https://docs.example/ja/guide", "Guide", "s"),
                        ("https://docs.example/de/ja/guide", "Nested", "s"),
                    ]),
                ),
            ],
            10,
        );
        assert_eq!(fused.len(), 3, "/ja/ is not the page /en/ localizes");
    }

    #[test]
    fn same_locale_in_two_spellings_is_one_page() {
        let fused = fuse(
            &[
                (
                    "ddg".to_string(),
                    hits(&[("https://docs.example/en-US/guide", "Guide", "s")]),
                ),
                (
                    "bing".to_string(),
                    hits(&[("https://docs.example/en_us/guide", "Guide", "s")]),
                ),
            ],
            10,
        );
        assert_eq!(fused.len(), 1);
        assert_eq!(fused[0].engines, ["ddg", "bing"]);
    }

    #[test]
    fn longer_snippet_wins_and_ties_keep_the_earlier_engine() {
        let fused = fuse(
            &[
                (
                    "ddg".to_string(),
                    hits(&[("https://a.example/", "A title", "equal")]),
                ),
                (
                    "bing".to_string(),
                    hits(&[
                        ("https://a.example/", "A longer title from bing", "equal"),
                        ("https://b.example/", "B", "bb"),
                    ]),
                ),
            ],
            10,
        );
        // 1/61 twice beats 1/62, so the shared page is first and "B" second.
        let a = &fused[0];
        assert_eq!(a.url, "https://a.example/");
        assert_eq!(a.title, "A longer title from bing");
        assert_eq!(a.snippet, "equal");
        assert_eq!(fused[1].url, "https://b.example/");
    }

    #[test]
    fn ties_break_stably_on_title_regardless_of_engine_order() {
        // Every page scores 1/61: two single-hit lists swap places.
        let lists = |first: &str, second: &str| {
            vec![
                (
                    first.to_string(),
                    hits(&[("https://beta.example/", "Beta", "s")]),
                ),
                (
                    second.to_string(),
                    hits(&[("https://alpha.example/", "Alpha", "s")]),
                ),
            ]
        };
        let forward = fuse(&lists("ddg", "bing"), 10);
        let backward = fuse(&lists("bing", "ddg"), 10);
        let order = |hits: &[WebSearchHit]| -> Vec<String> {
            hits.iter().map(|hit| hit.url.clone()).collect()
        };
        assert_eq!(order(&forward), order(&backward));
        assert_eq!(
            forward[0].url, "https://alpha.example/",
            "titles sort ascending"
        );
    }

    #[test]
    fn identical_titles_break_on_url() {
        let fused = fuse(
            &[(
                "ddg".to_string(),
                hits(&[
                    ("https://b.example/", "Home", "s"),
                    ("https://a.example/", "Home", "s"),
                ]),
            )],
            10,
        );
        // Different ranks, so score decides before the title tie.
        assert_eq!(fused[0].url, "https://b.example/");
        let tied = fuse(
            &[
                (
                    "ddg".to_string(),
                    hits(&[("https://b.example/", "Home", "s")]),
                ),
                (
                    "bing".to_string(),
                    hits(&[("https://a.example/", "Home", "s")]),
                ),
            ],
            10,
        );
        assert_eq!(tied[0].url, "https://a.example/");
    }

    #[test]
    fn limit_keeps_the_best_hits() {
        let listed: Vec<WebSearchHit> = (0..12)
            .map(|i| hit(format!("https://page{i}.example/"), "T", "s"))
            .collect();
        let fused = fuse(&[("ddg".to_string(), listed)], 5);
        let urls: Vec<&str> = fused.iter().map(|hit| hit.url.as_str()).collect();
        assert_eq!(
            urls,
            [
                "https://page0.example/",
                "https://page1.example/",
                "https://page2.example/",
                "https://page3.example/",
                "https://page4.example/"
            ]
        );
        assert_eq!(fused[0].ranks, [1]);
        assert_eq!(fused[4].ranks, [5]);
    }
}
