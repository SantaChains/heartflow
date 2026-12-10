//! Multi-engine web search: fan out, fuse, and report what each engine did.
//!
//! Engines are asked in parallel (each is its own host), each under the gate
//! in [`health`]. Their lists are then fused by [`fuse`] in a fixed engine
//! order, so the result never depends on which request finished first, and cut
//! to an explicit character budget. An engine that fails is named in the
//! report; it is never quietly replaced.

mod engines;
mod fuse;
mod health;
mod normalize;
mod sites;

use std::collections::{BTreeMap, BTreeSet};
use std::thread;
use std::time::Duration;

use health::Gated;

use crate::web::{WebError, WebSearchHit, WebSearchReport};

/// Default and cap for the number of results returned.
pub(crate) const DEFAULT_RESULTS: usize = 8;
pub(crate) const MAX_RESULTS: usize = 25;
/// Characters of title + URL + snippet that one call may put into context.
pub(crate) const DEFAULT_CHAR_BUDGET: usize = 12_000;
/// Per-field ceilings, so one bloated hit cannot spend the whole budget.
const TITLE_MAX_CHARS: usize = 200;
pub(crate) const SNIPPET_MAX_CHARS: usize = 500;

/// Why an engine produced no results. The cooldown keys off [`Self::Throttled`].
#[derive(Debug, Clone)]
pub(crate) enum EngineFailure {
    /// 403 or 429: the upstream is actively refusing this client.
    Throttled(u16),
    /// Any other non-success status.
    Status(u16),
    /// The request did not complete: DNS, connect, TLS, timeout, body read.
    Transport(String),
    /// A successful response whose body is not a results page. A bot
    /// challenge must not read as "no results".
    NotResultsPage(&'static str),
}

impl EngineFailure {
    fn is_throttled(&self) -> bool {
        matches!(self, Self::Throttled(_))
    }

    /// The short reason a report carries.
    fn reason(&self) -> String {
        match self {
            Self::Throttled(403) => "403 forbidden".to_string(),
            Self::Throttled(429) => "429 rate limited".to_string(),
            Self::Throttled(status) => format!("status {status}"),
            Self::Status(status) => format!("status {status}"),
            Self::Transport(message) => message.clone(),
            Self::NotResultsPage(message) => (*message).to_string(),
        }
    }
}

/// One search backend. [`SearchEngine::search`] returns hits in the engine's
/// rank order with `engines` and `ranks` left empty: fusion is what fills them
/// in, because only it sees every engine.
pub(crate) trait SearchEngine: Send + Sync {
    /// Marker written into `engines` arrays and failure notes.
    fn id(&self) -> String;

    /// Ask for about `count` results. `freshness` is the caller's recency
    /// bound (`"day" | "week" | "month" | "year"`, §48): engines with a
    /// server-side time filter apply it (searxng `time_range`, hn numeric
    /// window), the rest ignore it — an HTML-only engine must not pretend.
    fn search(
        &self,
        client: &reqwest::blocking::Client,
        query: &str,
        count: usize,
        freshness: Option<&str>,
    ) -> Result<Vec<WebSearchHit>, EngineFailure>;
}

/// Search with the engines named by `HEARTFLOW_SEARCH_ENGINES`.
pub(crate) fn search(
    query: &str,
    limit: usize,
    char_budget: usize,
    freshness: Option<&str>,
) -> Result<WebSearchReport, WebError> {
    let (engines, problems) = engines::configured();
    search_with(&engines, problems, query, limit, char_budget, freshness)
}

fn search_with(
    engines: &[Box<dyn SearchEngine>],
    mut notes: Vec<String>,
    query: &str,
    limit: usize,
    char_budget: usize,
    freshness: Option<&str>,
) -> Result<WebSearchReport, WebError> {
    let client = crate::web::search_client()?;
    let outcomes = fan_out(engines, &client, query, limit, freshness);

    let mut answered: Vec<(String, Vec<WebSearchHit>)> = Vec::new();
    let mut failed: BTreeMap<String, String> = BTreeMap::new();
    // Engine order, never completion order: which engine is listed first and
    // how its rank counts must not depend on which thread returned first.
    for (engine, outcome) in engines.iter().zip(outcomes) {
        let id = engine.id();
        match outcome {
            Ok(hits) => answered.push((id, hits)),
            Err(Gated::Cooling(left)) => {
                failed.insert(
                    id,
                    format!(
                        "cooling down after an earlier failure; retry in {}",
                        round_up(left)
                    ),
                );
            }
            Err(Gated::Failed { failure, cooldown }) => {
                failed.insert(
                    id,
                    format!(
                        "{}; cooling down for {}",
                        failure.reason(),
                        round_up(cooldown)
                    ),
                );
            }
        }
    }

    if answered.is_empty() {
        let detail: Vec<String> = failed
            .iter()
            .map(|(id, reason)| format!("{id}: {reason}"))
            .collect();
        return Err(WebError::Search(format!(
            "every engine is unavailable ({})",
            detail.join("; ")
        )));
    }

    // KI-009: drop links the fetch side refuses, before fusion. Ranks then
    // count only surviving URLs — the same discipline as an unparseable URL
    // not occupying a rank slot — and each removed link is accounted in
    // `excluded` instead of vanishing.
    let mut excluded_urls: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (_, hits) in answered.iter_mut() {
        hits.retain(|hit| {
            let host = reqwest::Url::parse(&hit.url)
                .ok()
                .and_then(|url| url.host_str().map(str::to_string));
            let blocked = host.and_then(|host| {
                crate::site_policy::blocked(&host).map(|(entry, _)| (entry, hit.url.clone()))
            });
            match blocked {
                Some((entry, url)) => {
                    excluded_urls.entry(entry).or_default().insert(url);
                    false
                }
                None => true,
            }
        });
    }

    // KI-011 relevance guard: an engine whose result set carries at most half
    // of the query's terms is answering something else. With an on-topic
    // engine available it does not get to vote at all — its hits stay out of
    // the fusion and the reason lands in `failed` (no cooldown: this is
    // off-topic, not a refusal, and cooling it would punish the next query).
    // When every answering engine looks off-topic the results go out
    // unfiltered, with the caveat up front in the note.
    let terms = relevance_terms(query);
    if !terms.is_empty() {
        let rates: Vec<(usize, usize)> = answered
            .iter()
            .map(|(_, hits)| engine_hit_rate(&terms, hits))
            .collect();
        // An engine with no results says "no results", not "off-topic": an
        // empty set carries no evidence either way.
        let verdicts: Vec<bool> = rates
            .iter()
            .zip(answered.iter())
            .map(|((found, total), (_, hits))| hits.is_empty() || found * 2 > *total)
            .collect();
        let any_on_topic = verdicts.iter().any(|on_topic| *on_topic);
        if any_on_topic {
            let mut kept = Vec::new();
            for (index, (id, hits)) in answered.drain(..).enumerate() {
                if verdicts[index] {
                    kept.push((id, hits));
                } else {
                    let (found, total) = rates[index];
                    failed.insert(
                        id,
                        format!(
                            "answered off-topic: {found} of {total} query terms found in its {} results",
                            hits.len()
                        ),
                    );
                }
            }
            answered = kept;
        } else {
            notes.insert(
                0,
                format!(
                    "every answering engine looks off-topic (at most half of {} query terms in \
                     each result set); results are shown unfiltered",
                    terms.len()
                ),
            );
        }
    }

    let provider = answered
        .iter()
        .map(|(id, _)| id.as_str())
        .collect::<Vec<_>>()
        .join("+");
    let (hits, truncated) = fit_budget(fuse::fuse(&answered, limit), char_budget);
    if hits.is_empty() {
        notes.push(if failed.is_empty() {
            "no results from the engines that answered; refine the query or web_fetch a known URL"
                .to_string()
        } else {
            format!(
                "no results from the engines that answered ({} failed); refine the query or \
                 web_fetch a known URL",
                failed.len()
            )
        });
    }
    // KI-009 accounting and operator-entry hygiene: what the list removed,
    // and which env entries could not even be parsed.
    if !excluded_urls.is_empty() {
        let summary: Vec<String> = excluded_urls
            .iter()
            .map(|(entry, urls)| format!("{entry} ({})", urls.len()))
            .collect();
        notes.push(format!(
            "excluded by the blocked-site list: {} — those pages cannot be read, look for the \
             same content elsewhere",
            summary.join(", ")
        ));
    }
    let (_, invalid_env_entries) = crate::site_policy::env_entries();
    if !invalid_env_entries.is_empty() {
        notes.push(format!(
            "ignored invalid {} entries: {}",
            crate::site_policy::ENV,
            invalid_env_entries.join(", ")
        ));
    }

    let excluded: BTreeMap<String, usize> = excluded_urls
        .into_iter()
        .map(|(entry, urls)| (entry, urls.len()))
        .collect();
    Ok(WebSearchReport {
        query: query.to_string(),
        provider,
        hits,
        note: (!notes.is_empty()).then(|| notes.join("; ")),
        failed,
        excluded,
        char_budget,
        truncated,
    })
}

/// The query's terms for the relevance guard, lowercased.
fn relevance_terms(query: &str) -> Vec<String> {
    query
        .split_whitespace()
        .map(|term| term.to_lowercase())
        .filter(|term| !term.is_empty())
        .collect()
}

/// How many of `terms` appear in at least one hit's title, snippet, or URL
/// (§38 定案五). A latin term matches by its first five letters, tolerating
/// word forms and spelling fixes; anything else matches as a whole substring.
fn engine_hit_rate(terms: &[String], hits: &[WebSearchHit]) -> (usize, usize) {
    let haystacks: Vec<String> = hits
        .iter()
        .map(|hit| format!("{} {} {}", hit.title, hit.snippet, hit.url).to_lowercase())
        .collect();
    let found = terms
        .iter()
        .filter(|term| {
            let needle: String = if term.is_ascii() && term.chars().count() > 5 {
                term.chars().take(5).collect()
            } else {
                (*term).clone()
            };
            haystacks.iter().any(|haystack| haystack.contains(&needle))
        })
        .count();
    (found, terms.len())
}

/// Ask every engine at once. Each engine is a different host, so this keeps
/// the one-request-per-host rule while sparing the answer the sum of the
/// slowest requests. Results come back in engine order.
fn fan_out(
    engines: &[Box<dyn SearchEngine>],
    client: &reqwest::blocking::Client,
    query: &str,
    count: usize,
    freshness: Option<&str>,
) -> Vec<Result<Vec<WebSearchHit>, Gated>> {
    thread::scope(|scope| {
        let pending: Vec<_> = engines
            .iter()
            .map(|engine| {
                scope.spawn(move || {
                    health::run_gated(&engine.id(), || {
                        engine.search(client, query, count, freshness)
                    })
                })
            })
            .collect();
        pending
            .into_iter()
            .map(|handle| handle.join().unwrap_or_else(|_| Err(Gated::panicked())))
            .collect()
    })
}

/// Keep hits in rank order while they fit `char_budget`. The best hit is kept
/// even when it cannot: a budget that hides the top result is not a budget.
/// Fields are clamped first. Returns the kept hits and whether any were cut.
fn fit_budget(mut hits: Vec<WebSearchHit>, char_budget: usize) -> (Vec<WebSearchHit>, bool) {
    let mut used = 0;
    let mut keep = 0;
    for hit in &mut hits {
        hit.title = clamp_chars(&hit.title, TITLE_MAX_CHARS);
        hit.snippet = clamp_chars(&hit.snippet, SNIPPET_MAX_CHARS);
        let size =
            hit.title.chars().count() + hit.url.chars().count() + hit.snippet.chars().count();
        if keep > 0 && used + size > char_budget {
            break;
        }
        used += size;
        keep += 1;
    }
    let truncated = keep < hits.len();
    hits.truncate(keep);
    (hits, truncated)
}

pub(crate) fn clamp_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut clamped: String = text.chars().take(max).collect();
    clamped.push('…');
    clamped
}

/// A pause in whole seconds, rounded up so it is never reported as "0s".
fn round_up(duration: Duration) -> String {
    let seconds = duration.as_secs_f64().ceil() as u64;
    if seconds < 60 {
        return format!("{seconds}s");
    }
    format!("{}m", seconds.div_ceil(60))
}

impl Gated {
    fn panicked() -> Self {
        Self::Failed {
            failure: EngineFailure::Transport("engine request panicked".to_string()),
            cooldown: Duration::ZERO,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use serde_json::json;

    use super::{fit_budget, round_up, search_with, EngineFailure, SearchEngine};
    use crate::web::{WebError, WebSearchHit, WebSearchReport};

    /// A budget no test here can hit by accident.
    const ROOMY: usize = super::DEFAULT_CHAR_BUDGET;

    /// An engine with a canned answer and no network. Engine health is
    /// process-wide, so a test that makes an engine fail gives it a name no
    /// other test uses.
    struct Scripted {
        id: &'static str,
        answer: Result<Vec<(&'static str, &'static str)>, EngineFailure>,
    }

    impl SearchEngine for Scripted {
        fn id(&self) -> String {
            self.id.to_string()
        }

        fn search(
            &self,
            _client: &reqwest::blocking::Client,
            _query: &str,
            _count: usize,
            _freshness: Option<&str>,
        ) -> Result<Vec<WebSearchHit>, EngineFailure> {
            self.answer.clone().map(|hits| {
                hits.iter()
                    .map(|(url, title)| WebSearchHit {
                        title: (*title).to_string(),
                        url: (*url).to_string(),
                        snippet: String::new(),
                        engines: Vec::new(),
                        ranks: Vec::new(),
                    })
                    .collect()
            })
        }
    }

    const TITLES: [&str; 8] = ["t0", "t1", "t2", "t3", "t4", "t5", "t6", "t7"];

    fn listing(id: &'static str, urls: &[&'static str]) -> Box<dyn SearchEngine> {
        let answer = Ok(urls
            .iter()
            .enumerate()
            .map(|(index, url)| (*url, TITLES[index]))
            .collect());
        Box::new(Scripted { id, answer })
    }

    fn failing(id: &'static str, failure: EngineFailure) -> Box<dyn SearchEngine> {
        Box::new(Scripted {
            id,
            answer: Err(failure),
        })
    }

    fn run(engines: &[Box<dyn SearchEngine>], budget: usize) -> Result<WebSearchReport, WebError> {
        // "example" matches the scripted URLs, so the KI-011 relevance guard
        // reads the fixtures as on-topic and stays out of the way here.
        search_with(engines, Vec::new(), "example", 25, budget, None)
    }

    #[test]
    fn engines_that_answer_are_marked_on_each_hit() {
        let report = run(
            &[
                listing("alpha", &["https://one.example/", "https://two.example/"]),
                listing("beta", &["https://one.example/"]),
            ],
            ROOMY,
        )
        .expect("answers");
        assert_eq!(report.provider, "alpha+beta");
        assert_eq!(report.hits.len(), 2);
        let top = &report.hits[0];
        assert_eq!(top.url, "https://one.example/");
        assert_eq!(top.engines, ["alpha", "beta"], "both engines found it");
        assert_eq!(top.ranks, [1, 1]);
        assert_eq!(report.hits[1].engines, ["alpha"]);
        assert!(report.failed.is_empty());
        assert_eq!(report.note, None);
        assert!(!report.truncated);
    }

    #[test]
    fn a_failed_engine_is_reported_next_to_the_results() {
        let report = run(
            &[
                listing("ok", &["https://one.example/"]),
                failing("limited:beside", EngineFailure::Throttled(429)),
            ],
            ROOMY,
        )
        .expect("one engine answered");
        assert_eq!(report.provider, "ok");
        assert_eq!(report.hits.len(), 1);
        assert_eq!(
            report.failed.get("limited:beside").map(String::as_str),
            Some("429 rate limited; cooling down for 5m")
        );
    }

    #[test]
    fn every_engine_failing_is_an_error_that_names_each() {
        let error = run(
            &[
                failing("limited:all", EngineFailure::Throttled(429)),
                failing("broken:all", EngineFailure::Status(503)),
            ],
            ROOMY,
        )
        .expect_err("nothing answered");
        let message = error.to_string();
        assert!(message.starts_with("search failed:"), "{message}");
        assert!(
            message.contains("limited:all: 429 rate limited; cooling down for 5m"),
            "{message}"
        );
        assert!(
            message.contains("broken:all: status 503; cooling down for 30s"),
            "{message}"
        );
    }

    #[test]
    fn a_cooling_engine_is_skipped_and_said_so() {
        let first = run(
            &[failing(
                "slow:cooling",
                EngineFailure::Transport("timed out".to_string()),
            )],
            ROOMY,
        )
        .expect_err("the only engine failed");
        assert!(
            first.to_string().contains("slow:cooling: timed out"),
            "{first}"
        );

        // Its cooldown is still running: it is not contacted again.
        let report = run(
            &[
                listing("slow:cooling", &["https://would-answer.example/"]),
                listing("ok", &["https://one.example/"]),
            ],
            ROOMY,
        )
        .expect("the other engine answered");
        assert_eq!(report.provider, "ok");
        assert_eq!(report.hits.len(), 1, "nothing from the cooling engine");
        let reason = report
            .failed
            .get("slow:cooling")
            .map(String::as_str)
            .expect("named");
        assert!(
            reason.starts_with("cooling down after an earlier failure; retry in ")
                && reason.ends_with('s'),
            "{reason}"
        );
    }

    #[test]
    fn empty_answers_say_so() {
        let report = run(&[listing("ok", &[])], ROOMY).expect("an empty answer is not an error");
        assert!(report.hits.is_empty());
        assert_eq!(report.provider, "ok");
        assert!(
            report
                .note
                .as_deref()
                .is_some_and(|note| note.starts_with("no results")),
            "{:?}",
            report.note
        );
    }

    /// KI-009: seed-listed links are dropped before fusion, counted per entry
    /// in `excluded`, and named in the note — the model learns in one read
    /// that those pages cannot be fetched either.
    #[test]
    fn blocked_site_links_leave_before_the_fusion() {
        let report = run(
            &[
                listing(
                    "ok",
                    &[
                        "https://www.zhihu.com/question/1",
                        "https://one.example/",
                        "https://zhuanlan.zhihu.com/p/2",
                    ],
                ),
                listing("beta", &["https://www.zhihu.com/question/1"]),
            ],
            ROOMY,
        )
        .expect("answers");
        // Only the readable link survives. Beta answered, but its only link
        // was removed before fusion, so nothing carries its mark.
        assert_eq!(report.hits.len(), 1);
        assert_eq!(report.hits[0].url, "https://one.example/");
        assert_eq!(report.hits[0].engines, ["ok"]);
        assert_eq!(
            report.provider, "ok+beta",
            "an excluded link is not a failure"
        );
        assert!(report.failed.is_empty());
        assert_eq!(report.excluded.get("zhihu.com"), Some(&2), "unique URLs");
        assert!(
            report
                .note
                .as_deref()
                .is_some_and(|note| note.contains("blocked-site list: zhihu.com (2)")),
            "{:?}",
            report.note
        );
    }

    /// KI-011: an off-topic engine stands down when an on-topic one spoke.
    /// No cooldown: it answers again on the next query.
    #[test]
    fn an_offtopic_engine_stands_aside_but_keeps_its_cool() {
        let report = run(
            &[
                listing("ok", &["https://learn.example.com/ownership"]),
                listing(
                    "junk",
                    &["https://shop.test/item/1", "https://shop.test/item/2"],
                ),
            ],
            ROOMY,
        )
        .expect("answers");
        assert_eq!(report.provider, "ok", "the off-topic engine does not join");
        assert!(report.hits.iter().all(|hit| hit.engines == ["ok"]));
        assert_eq!(
            report.failed.get("junk").map(String::as_str),
            Some("answered off-topic: 0 of 1 query terms found in its 2 results")
        );
        // Not the all-off-topic note.
        assert!(
            report
                .note
                .as_ref()
                .is_none_or(|note| !note.contains("off-topic")),
            "{:?}",
            report.note
        );
    }

    /// KI-011: with no on-topic engine, results go out unfiltered, saying so
    /// up front.
    #[test]
    fn every_engine_offtopic_keeps_the_results_with_a_note() {
        let report = run(
            &[listing(
                "a",
                &["https://shop.test/item/1", "https://shop.test/item/2"],
            )],
            ROOMY,
        )
        .expect("answers");
        assert_eq!(report.hits.len(), 2, "unfiltered");
        assert!(
            report
                .note
                .as_deref()
                .is_some_and(|note| note.starts_with("every answering engine looks off-topic")),
            "{:?}",
            report.note
        );
    }

    #[test]
    fn char_budget_cuts_the_worst_hits_first() {
        let engines = [listing(
            "ok",
            &[
                "https://h0.example/",
                "https://h1.example/",
                "https://h2.example/",
                "https://h3.example/",
                "https://h4.example/",
                "https://h5.example/",
            ],
        )];
        let whole = run(&engines, ROOMY).expect("fits");
        assert!(!whole.truncated);
        let per_hit = whole.hits[0].url.chars().count() + 2;
        let cut = run(&engines, per_hit * 3).expect("still answers");
        assert!(cut.truncated, "six hits do not fit a three-hit budget");
        assert_eq!(cut.hits.len(), 3);
        assert_eq!(cut.char_budget, per_hit * 3);
        assert_eq!(cut.hits[0].url, "https://h0.example/", "rank order is kept");
        assert_eq!(cut.hits[2].url, "https://h2.example/");
    }

    #[test]
    fn char_budget_never_hides_the_best_hit() {
        let (hits, truncated) = fit_budget(
            vec![WebSearchHit {
                title: "t".repeat(500),
                url: "https://one.example/".to_string(),
                snippet: "s".repeat(2_000),
                engines: vec!["ok".to_string()],
                ranks: vec![1],
            }],
            0,
        );
        assert_eq!(hits.len(), 1, "the top hit is kept even when it cannot fit");
        assert!(
            !truncated,
            "no hit was dropped, so nothing is reported as cut"
        );
        assert_eq!(hits[0].title.chars().count(), 201, "200 plus the ellipsis");
        assert_eq!(hits[0].snippet.chars().count(), 501);
    }

    #[test]
    fn freshness_reaches_every_engine() {
        // §48: the bound rides the trait signature so each engine decides
        // what to do with it; the aggregate never rewrites the query.
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        struct Probe(std::sync::Arc<std::sync::Mutex<Vec<Option<String>>>>);
        impl SearchEngine for Probe {
            fn id(&self) -> String {
                "probe".to_string()
            }
            fn search(
                &self,
                _client: &reqwest::blocking::Client,
                _query: &str,
                _count: usize,
                freshness: Option<&str>,
            ) -> Result<Vec<WebSearchHit>, EngineFailure> {
                self.0
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(freshness.map(str::to_string));
                Ok(Vec::new())
            }
        }
        let engines: Vec<Box<dyn SearchEngine>> =
            vec![Box::new(Probe(std::clone::Clone::clone(&seen)))];
        let _ = search_with(&engines, Vec::new(), "q", 5, 12000, Some("week"));
        let _ = search_with(&engines, Vec::new(), "q", 5, 12000, None);
        assert_eq!(
            seen.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_slice(),
            &[Some("week".to_string()), None]
        );
    }

    #[test]
    fn config_problems_reach_the_note() {
        let report = search_with(
            &[listing("ok", &["https://one.example/"])],
            vec!["HEARTFLOW_SEARCH_ENGINES: unknown engine 'google'".to_string()],
            "example",
            25,
            ROOMY,
            None,
        )
        .expect("answers");
        assert_eq!(
            report.note.as_deref(),
            Some("HEARTFLOW_SEARCH_ENGINES: unknown engine 'google'")
        );
    }

    #[test]
    fn report_serializes_its_provenance() {
        let report = run(
            &[
                listing("ok", &["https://one.example/"]),
                failing("limited:shape", EngineFailure::Status(500)),
            ],
            ROOMY,
        )
        .expect("answers");
        let value = serde_json::to_value(&report).expect("serializes");
        assert_eq!(
            value,
            json!({
                "query": "example",
                "provider": "ok",
                "hits": [{
                    "title": "t0",
                    "url": "https://one.example/",
                    "snippet": "",
                    "engines": ["ok"],
                    "ranks": [1],
                }],
                "note": null,
                "failed": {"limited:shape": "status 500; cooling down for 30s"},
                "char_budget": 12000,
                "truncated": false,
            })
        );
    }

    #[test]
    fn pauses_are_reported_rounded_up() {
        assert_eq!(round_up(Duration::from_millis(400)), "1s");
        assert_eq!(round_up(Duration::from_secs(42)), "42s");
        assert_eq!(round_up(Duration::from_secs(300)), "5m");
        assert_eq!(round_up(Duration::from_secs(90)), "2m");
    }

    /// Reaches the network. `HF_LIVE_QUERY` and `HF_LIVE_MAX` vary the request;
    /// `HEARTFLOW_SEARCH_ENGINES` picks the engines as in production.
    #[test]
    #[ignore = "reaches the network: cargo test -p heartflow-tools live_search -- --ignored --nocapture"]
    fn live_search_answers_from_real_engines() {
        let query = std::env::var("HF_LIVE_QUERY")
            .unwrap_or_else(|_| "rust programming language".to_string());
        let max_results = std::env::var("HF_LIVE_MAX")
            .ok()
            .and_then(|max| max.parse().ok());
        let report = crate::web::web_search(&crate::web::WebSearchInput {
            query,
            max_results,
            freshness: None,
        })
        .expect("at least one engine answers");
        eprintln!("{report:#?}");
        assert!(!report.hits.is_empty());
    }
}
