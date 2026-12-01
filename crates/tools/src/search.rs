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

use std::collections::BTreeMap;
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

    /// Ask for about `count` results.
    fn search(
        &self,
        client: &reqwest::blocking::Client,
        query: &str,
        count: usize,
    ) -> Result<Vec<WebSearchHit>, EngineFailure>;
}

/// Search with the engines named by `HEARTFLOW_SEARCH_ENGINES`.
pub(crate) fn search(
    query: &str,
    limit: usize,
    char_budget: usize,
) -> Result<WebSearchReport, WebError> {
    let (engines, problems) = engines::configured();
    search_with(&engines, problems, query, limit, char_budget)
}

fn search_with(
    engines: &[Box<dyn SearchEngine>],
    mut notes: Vec<String>,
    query: &str,
    limit: usize,
    char_budget: usize,
) -> Result<WebSearchReport, WebError> {
    let client = crate::web::search_client()?;
    let outcomes = fan_out(engines, &client, query, limit);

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

    Ok(WebSearchReport {
        query: query.to_string(),
        provider,
        hits,
        note: (!notes.is_empty()).then(|| notes.join("; ")),
        failed,
        char_budget,
        truncated,
    })
}

/// Ask every engine at once. Each engine is a different host, so this keeps
/// the one-request-per-host rule while sparing the answer the sum of the
/// slowest requests. Results come back in engine order.
fn fan_out(
    engines: &[Box<dyn SearchEngine>],
    client: &reqwest::blocking::Client,
    query: &str,
    count: usize,
) -> Vec<Result<Vec<WebSearchHit>, Gated>> {
    thread::scope(|scope| {
        let pending: Vec<_> = engines
            .iter()
            .map(|engine| {
                scope.spawn(move || {
                    health::run_gated(&engine.id(), || engine.search(client, query, count))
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
        search_with(engines, Vec::new(), "query", 25, budget)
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
    fn config_problems_reach_the_note() {
        let report = search_with(
            &[listing("ok", &["https://one.example/"])],
            vec!["HEARTFLOW_SEARCH_ENGINES: unknown engine 'google'".to_string()],
            "query",
            25,
            ROOMY,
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
                "query": "query",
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
        let report = crate::web::web_search(&crate::web::WebSearchInput { query, max_results })
            .expect("at least one engine answers");
        eprintln!("{report:#?}");
        assert!(!report.hits.is_empty());
    }
}
