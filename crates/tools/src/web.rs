use std::collections::{BTreeMap, HashMap};
use std::env;
use std::fs;
use std::io::Read;
use std::net::{IpAddr, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use proxy as hfproxy;
use serde::{Deserialize, Serialize};

use crate::search;

/// Maximum response bytes pulled off the wire; bounds memory and tokens.
pub(crate) const MAX_RESPONSE_BYTES: u64 = 1_048_576; // 1 MiB
/// Characters of extracted text handed back to the model.
const MAX_TEXT_CHARS: usize = 20_000;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// Redirect hops `web_fetch` follows by hand (KI-012), matching the old
/// auto-follow's `Policy::limited(5)`.
const MAX_REDIRECT_HOPS: usize = 5;
/// Wall-clock ceiling for one search engine request. Shorter than a page
/// fetch's: engines answer in about a second, and a hung one must not hold
/// back the fused result.
const SEARCH_REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
const SEARCH_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// A current Chrome/Windows x64 UA: many sites 403 bare or custom agents, so
/// `web_fetch` impersonates a mainstream browser to get the real page.
const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0.0.0 Safari/537.36";

/// Route a blocking client through the process-global proxy decision.
///
/// `.no_proxy()` runs first so reqwest's implicit environment read cannot
/// re-add a proxy the resolver already rejected (e.g. a dead one); the
/// per-URL closure then applies rules, `no_proxy`, and LAN bypass.
pub(crate) fn apply_proxy(
    builder: reqwest::blocking::ClientBuilder,
) -> reqwest::blocking::ClientBuilder {
    // Own the decision before attaching anything: reqwest would otherwise read
    // HTTP(S)_PROXY/ALL_PROXY itself and resurrect a route this crate rejected.
    let builder = builder.no_proxy();
    let resolution = hfproxy::resolution();
    if resolution.address().is_none() || resolution.is_dead() {
        return builder;
    }
    builder.proxy(reqwest::Proxy::custom(move |url| {
        resolution.proxy_url_for(url)
    }))
}

/// Every web client starts here: shared UA, redirect policy and the explicit
/// proxy decision. Callers add only their timeout.
fn client_builder() -> reqwest::blocking::ClientBuilder {
    apply_proxy(
        reqwest::blocking::Client::builder()
            .user_agent(USER_AGENT)
            .redirect(reqwest::redirect::Policy::limited(5)),
    )
}

/// Build a blocking client for `web_fetch`. Redirects are NOT auto-followed:
/// `web_fetch` walks hops by hand so each one can be pre-checked (KI-012) —
/// the reqwest redirect callback runs on the runtime thread and cannot do the
/// blocking robots fetch a hop needs.
fn blocking_client() -> Result<reqwest::blocking::Client, WebError> {
    client_builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(REQUEST_TIMEOUT)
        .build()
        .map_err(|error| WebError::Http(error.to_string()))
}

/// The site-policy refusal for `url` (KI-009): `zhihu.com is on the
/// blocked-site list (anti-bot wall); web_fetch cannot read it - look for the
/// same content on another site or pass the link to the user`.
fn policy_rejection(url: &reqwest::Url) -> Option<WebError> {
    let host = url.host_str()?;
    let (entry, reason) = crate::site_policy::blocked(host)?;
    Some(WebError::BlockedHost(format!(
        "{entry} is on the blocked-site list ({}); web_fetch cannot read it - look for the same \
         content on another site or pass the link to the user",
        reason.label()
    )))
}

/// Build a blocking client for the search engines: the same proxy decision as
/// `web_fetch` through the same builder, on a tighter clock.
pub(crate) fn search_client() -> Result<reqwest::blocking::Client, WebError> {
    client_builder()
        .timeout(SEARCH_REQUEST_TIMEOUT)
        .connect_timeout(SEARCH_CONNECT_TIMEOUT)
        .build()
        .map_err(|error| WebError::Http(error.to_string()))
}

// §28 P1: politeness guards on the fetch path — per-host pacing, robots.txt
// compliance, exponential backoff honoring Retry-After, and a TTL disk
// cache. Design: docs/history/roadmap-designs-pending.md §28.

const ROBOTS_REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// Cap on a fetched robots.txt body; the parser only needs its first rules.
const MAX_ROBOTS_BYTES: u64 = 256 * 1024;
/// Statuses that earn an automatic retry: rate limiting (429) and transient
/// upstream failures (502/503/504). 403 stays single-shot — retrying a
/// refusal only hammers a host that already said no.
const RETRYABLE_STATUSES: [u16; 4] = [429, 502, 503, 504];
/// Automatic backoff retries per fetch (at most three sends total).
const FETCH_MAX_RETRIES: u32 = 2;
const BACKOFF_BASE_MS: u64 = 500;
const BACKOFF_CAP_MS: u64 = 8_000;
/// A `Retry-After` beyond this many seconds is not slept: the response is
/// reported honestly instead of pinning the turn on a long server nap.
const RETRY_AFTER_CAP_SECS: u64 = 10;
/// Floor on the interval between two requests to the same host (§28: ≥120ms).
const MIN_HOST_INTERVAL: Duration = Duration::from_millis(120);
/// `Crawl-delay` values beyond this cap are clipped: a host demanding a
/// minute of silence per request is effectively refusing crawlers, and the
/// politeness gate must not pin the turn either.
const CRAWL_DELAY_CAP: Duration = Duration::from_secs(30);
/// TTL tiers for the fetch cache (§28): SERP pages 30 min, machine-readable
/// docs and API payloads 7 days, everything else 6 hours.
const CACHE_TTL_SERP: i64 = 30 * 60;
const CACHE_TTL_DOCS: i64 = 7 * 24 * 60 * 60;
const CACHE_TTL_DEFAULT: i64 = 6 * 60 * 60;

/// Per-host politeness state, process-wide: the last request instant and the
/// minimum spacing between requests (the 120 ms floor, raised when the
/// host's robots.txt declares a `Crawl-delay`).
struct HostState {
    last_request: Instant,
    min_interval: Duration,
}

static HOST_STATE: OnceLock<Mutex<HashMap<String, HostState>>> = OnceLock::new();
static ROBOTS_CACHE: OnceLock<Mutex<HashMap<String, RobotsRules>>> = OnceLock::new();

fn shared_map<T>(cell: &OnceLock<Mutex<HashMap<String, T>>>) -> MutexGuard<'_, HashMap<String, T>> {
    cell.get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

/// Serialize requests to one host: sleep until the minimum spacing (the
/// 120 ms floor, raised by `Crawl-delay`) has passed since the last request,
/// then record now. First contact never waits.
fn wait_turn_for_host(host: &str, crawl_delay: Option<Duration>) {
    let mut map = shared_map(&HOST_STATE);
    let interval = crawl_delay
        .unwrap_or(MIN_HOST_INTERVAL)
        .max(MIN_HOST_INTERVAL);
    let state = map.entry(host.to_string()).or_insert_with(|| HostState {
        last_request: Instant::now() - interval,
        min_interval: interval,
    });
    state.min_interval = state.min_interval.max(interval);
    let elapsed = state.last_request.elapsed();
    if elapsed < state.min_interval {
        std::thread::sleep(state.min_interval - elapsed);
    }
    state.last_request = Instant::now();
}

/// Parsed robots.txt rules for one host: path rules of the UA group that
/// governs us plus the group's `Crawl-delay`. An empty rule set allows all.
#[derive(Debug, Clone, Default)]
struct RobotsRules {
    allow: Vec<String>,
    disallow: Vec<String>,
    crawl_delay: Option<Duration>,
}

/// Parse the robots.txt group that applies to `web_fetch`'s Chrome UA
/// (falling back to `*` when no group names it). Consecutive `User-agent`
/// lines share one group until the first rule line; unknown lines and
/// comments are ignored. Multiple matching groups merge — the over-
/// restrictive direction is the safe one.
fn parse_robots(text: &str) -> RobotsRules {
    struct Group {
        agents: Vec<String>,
        rules: RobotsRules,
    }
    let mut groups: Vec<Group> = Vec::new();
    let mut current = Group {
        agents: Vec::new(),
        rules: RobotsRules::default(),
    };
    let mut saw_rule = false;
    for raw in text.lines() {
        let line = raw.split('#').next().unwrap_or("").trim();
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim().to_ascii_lowercase();
        let value = value.trim().to_string();
        match key.as_str() {
            "user-agent" => {
                if saw_rule {
                    groups.push(std::mem::replace(
                        &mut current,
                        Group {
                            agents: Vec::new(),
                            rules: RobotsRules::default(),
                        },
                    ));
                    saw_rule = false;
                }
                current.agents.push(value.to_ascii_lowercase());
            }
            "disallow" => {
                saw_rule = true;
                // An empty `Disallow:` means "allow all", i.e. no rule.
                if !value.is_empty() {
                    current.rules.disallow.push(value);
                }
            }
            "allow" => {
                saw_rule = true;
                if !value.is_empty() {
                    current.rules.allow.push(value);
                }
            }
            "crawl-delay" => {
                saw_rule = true;
                if let Ok(secs) = value.parse::<u64>() {
                    let delay = Duration::from_secs(secs).min(CRAWL_DELAY_CAP);
                    current.rules.crawl_delay =
                        Some(current.rules.crawl_delay.unwrap_or_default().max(delay));
                }
            }
            _ => {}
        }
    }
    groups.push(current);
    let ours: Vec<&Group> = groups
        .iter()
        .filter(|g| g.agents.iter().any(|a| a.contains("chrome")))
        .collect();
    let selected = if ours.is_empty() {
        groups
            .iter()
            .filter(|g| g.agents.iter().any(|a| a == "*"))
            .collect::<Vec<_>>()
    } else {
        ours
    };
    let mut rules = RobotsRules::default();
    for group in selected {
        rules.allow.extend(group.rules.allow.iter().cloned());
        rules.disallow.extend(group.rules.disallow.iter().cloned());
        rules.crawl_delay = rules.crawl_delay.max(group.rules.crawl_delay);
    }
    rules
}

/// robots.txt path-pattern matching: `*` is an in-order wildcard and a
/// trailing `$` anchors the end. Advances only through `starts_with`/`find`
/// hits, so UTF-8 stays on char boundaries.
fn robots_pattern_matches(pattern: &str, target: &str) -> bool {
    let (pattern, anchored) = match pattern.strip_suffix('$') {
        Some(head) => (head, true),
        None => (pattern, false),
    };
    let mut cursor = 0usize;
    for (index, part) in pattern.split('*').enumerate() {
        if part.is_empty() {
            continue;
        }
        if index == 0 {
            if !target[cursor..].starts_with(part) {
                return false;
            }
            cursor += part.len();
        } else {
            let Some(at) = target[cursor..].find(part) else {
                return false;
            };
            cursor += at + part.len();
        }
    }
    !anchored || cursor == target.len()
}

/// The longest matching rule wins; on a tie `Allow` wins (Google's robots
/// spec, the de-facto standard every major crawler follows).
fn robots_path_allowed(rules: &RobotsRules, path: &str) -> bool {
    let best = |patterns: &[String]| {
        patterns
            .iter()
            .filter(|p| robots_pattern_matches(p, path))
            .map(String::len)
            .max()
    };
    match (best(&rules.allow), best(&rules.disallow)) {
        (Some(allow), Some(disallow)) => allow >= disallow,
        (Some(_), None) => true,
        (None, Some(_)) => false,
        (None, None) => true,
    }
}

/// Fetch (or reuse) a host's robots.txt. Fail-open everywhere: a missing,
/// erroring, or unparseable file means "no extra rules", the universal
/// convention. Outcomes (including the no-rules one) are cached
/// process-wide, so one session never re-asks the same host.
fn robots_rules_for(url: &reqwest::Url) -> RobotsRules {
    let host = url.host_str().unwrap_or_default().to_ascii_lowercase();
    if host.is_empty() {
        return RobotsRules::default();
    }
    let cached = shared_map(&ROBOTS_CACHE).get(&host).cloned();
    if let Some(rules) = cached {
        return rules;
    }
    let robots_url = format!("{}://{host}/robots.txt", url.scheme());
    let rules = fetch_robots(&robots_url).unwrap_or_default();
    shared_map(&ROBOTS_CACHE).insert(host, rules.clone());
    rules
}

fn fetch_robots(url: &str) -> Option<RobotsRules> {
    let client = blocking_client().ok()?;
    let response = client
        .get(url)
        .timeout(ROBOTS_REQUEST_TIMEOUT)
        .send()
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let mut buf = Vec::new();
    response
        .take(MAX_ROBOTS_BYTES + 1)
        .read_to_end(&mut buf)
        .ok()?;
    Some(parse_robots(&String::from_utf8_lossy(&buf)))
}

/// Milliseconds of time-based jitter (0..=250): std has no RNG, and the wall
/// clock's sub-second field is enough to de-synchronize retry bursts.
fn jitter_ms() -> u64 {
    u64::from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .subsec_millis(),
    ) % 251
}

/// Whether and how long to wait before the next send: retryable statuses get
/// `FETCH_MAX_RETRIES` attempts, honoring a seconds-based `Retry-After` when
/// the server sent one (HTTP-dates are not parsed, matching the cookie
/// jar's refusal to hand-roll date math). A `Retry-After` beyond the cap
/// means "do not retry now": the response is reported instead of blocking.
fn retry_plan(status: u16, attempt: u32, retry_after: Option<u64>) -> Option<Duration> {
    if attempt >= FETCH_MAX_RETRIES || !RETRYABLE_STATUSES.contains(&status) {
        return None;
    }
    match retry_after {
        Some(secs) if secs > RETRY_AFTER_CAP_SECS => None,
        Some(secs) => Some(Duration::from_secs(secs)),
        None => {
            let ms = BACKOFF_BASE_MS.saturating_mul(1_u64 << attempt.min(6));
            Some(Duration::from_millis(ms.min(BACKOFF_CAP_MS) + jitter_ms()))
        }
    }
}

/// Cache directory: `HEARTFLOW_WEB_CACHE` override, else
/// `<home>/.heartflow/web-cache`. `None` (no override, no home) disables
/// caching silently — a fetch must not fail because a cache dir cannot be
/// resolved.
fn web_cache_dir() -> Option<PathBuf> {
    if let Some(dir) = env::var_os("HEARTFLOW_WEB_CACHE") {
        return Some(PathBuf::from(dir));
    }
    let home = env::var_os("USERPROFILE").or_else(|| env::var_os("HOME"))?;
    Some(PathBuf::from(home).join(".heartflow").join("web-cache"))
}

/// fnv1a64 over the URL plus the raw flag: a stable, dependency-free key
/// (same construction as the memory audit's entry ids).
fn cache_key(url: &str, raw: bool) -> String {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in format!("{url}\u{1f}{raw}").as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// TTL tier for a fetched URL (§28). The design's news tier needs a
/// maintained news-host list and is deferred; three tiers ship.
fn cache_ttl_secs(url: &reqwest::Url, content_type: &str) -> i64 {
    let host = url.host_str().unwrap_or_default().to_ascii_lowercase();
    let path = url.path().to_ascii_lowercase();
    let serp = (host.ends_with("duckduckgo.com") && path.starts_with("/html"))
        || ((host == "bing.com" || host.ends_with(".bing.com")) && path.starts_with("/search"));
    if serp {
        return CACHE_TTL_SERP;
    }
    let ct = content_type.to_ascii_lowercase();
    let machine = ct.contains("json")
        || ct.contains("xml")
        || ct.contains("atom")
        || ct.contains("rss")
        || path.ends_with(".json")
        || path.ends_with(".xml")
        || path.ends_with(".atom")
        || path.ends_with(".rss")
        || host.starts_with("api.")
        || host.starts_with("docs.")
        || path.contains("/docs/");
    if machine {
        CACHE_TTL_DOCS
    } else {
        CACHE_TTL_DEFAULT
    }
}

/// One cached fetch: everything needed to rebuild a report except the
/// per-request selection — the query-biased block selection reruns on hits,
/// so a cached page still serves different queries differently.
#[derive(Clone, Serialize, Deserialize)]
struct CachedFetch {
    url: String,
    raw: bool,
    fetched_at: i64,
    status: u16,
    content_type: String,
    title: Option<String>,
    /// Over-cap flag from the original response; selection reruns on hits.
    over_cap: bool,
    text: String,
}

fn load_cached_fetch(dir: &Path, key: &str) -> Option<CachedFetch> {
    let text = fs::read_to_string(dir.join(format!("{key}.json"))).ok()?;
    serde_json::from_str(&text).ok()
}

/// Best-effort write: a cache that cannot persist must never fail a fetch
/// that already succeeded (§28: empty extracts are not cached).
fn store_cached_fetch(dir: &Path, key: &str, entry: &CachedFetch) {
    if entry.text.trim().is_empty() {
        return;
    }
    if fs::create_dir_all(dir).is_err() {
        return;
    }
    if let Ok(text) = serde_json::to_string(entry) {
        let _ = fs::write(dir.join(format!("{key}.json")), text);
    }
}

/// Apply the §34 P0 block selection to a fetched (or cached) text and build
/// the report. One place, so cache hits and wire hits render identically.
fn finalize_report(
    entry: CachedFetch,
    cached: bool,
    retries: u8,
    query: Option<&str>,
    offset: usize,
) -> WebFetchReport {
    let mut text = entry.text;
    let mut truncated = entry.over_cap;
    let mut next_offset = None;
    if text.chars().count() > MAX_TEXT_CHARS {
        let picked = select_blocks_by_budget(&text, MAX_TEXT_CHARS, query, offset);
        truncated = true;
        let mut assembled = picked.text;
        next_offset = picked.next_offset;
        if let Some(next) = next_offset {
            assembled.push_str(&format!(
                "\n\n[… {} of {} blocks omitted; fetch again with offset={next} for the next part …]",
                picked.omitted, picked.total
            ));
        }
        if picked.query_hit == Some(false) {
            assembled.push_str(
                "\n\n[… no block matched the query terms; different words may match, or page with offset …]",
            );
        }
        text = assembled;
    }
    // KI-016: a repeat fetch must announce itself in the text the model reads,
    // not only in a report field it may never look at.
    if cached {
        let age = unix_now().saturating_sub(entry.fetched_at);
        text =
            format!("[cached copy, fetched {age}s ago; pass refresh=true to re-fetch]\n\n{text}");
    }
    WebFetchReport {
        url: entry.url,
        status: entry.status,
        content_type: entry.content_type,
        title: entry.title,
        truncated,
        text,
        cookie_jar_warning: None,
        cached,
        retries,
        next_offset,
        // Cached entries were only ever stored for readable pages (KI-010),
        // so the cache-hit path has nothing to report here.
        unreadable: None,
    }
}

#[derive(Debug, Deserialize)]
pub struct WebFetchInput {
    pub url: String,
    /// When true, return the untransformed body instead of extracted text.
    pub raw: Option<bool>,
    /// §34 P0: why this page is being fetched. Long text is selected by
    /// blocks scored against this query (RECOMP-extractive, zero deps);
    /// without one, selection falls back to keep-ends sampling instead of
    /// the old head-first hard cut.
    pub query: Option<String>,
    /// §28 P1: bypass the local TTL cache and hit the wire even if a fresh
    /// cached copy exists.
    pub refresh: Option<bool>,
    /// KI-016: continue a truncated fetch past its omitted blocks. Page one
    /// biases by `query`; pages after it are contiguous windows of blocks.
    /// The report's `nextOffset` names the value to pass.
    pub offset: Option<usize>,
}

#[derive(Debug, Serialize)]
pub struct WebFetchReport {
    pub url: String,
    pub status: u16,
    pub content_type: String,
    pub title: Option<String>,
    pub truncated: bool,
    pub text: String,
    /// Set when the opt-in cookie jar could not be written. Session cookies are
    /// a *side effect* of the fetch, so a failed save must not fail the fetch —
    /// but it must not vanish either: silently dropping it is how "why am I
    /// logged out again" becomes unexplainable. Omitted when there is nothing
    /// to report, so the shape is unchanged for callers that never set
    /// `HEARTFLOW_COOKIE_JAR`.
    #[serde(rename = "cookieJarWarning", skip_serializing_if = "Option::is_none")]
    pub cookie_jar_warning: Option<String>,
    /// KI-016: pass this as `offset` on the next fetch to continue past the
    /// omitted blocks. Absent when the whole page was returned or the offset
    /// was past the end.
    #[serde(rename = "nextOffset", skip_serializing_if = "Option::is_none")]
    pub next_offset: Option<usize>,
    /// KI-010: why this 2xx page still has no usable text — bot challenge,
    /// login wall, JS-rendered empty shell, binary body. Absent when the page
    /// read fine. Such a body is never cached.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unreadable: Option<String>,
    /// §28 P1: true when served from the local TTL cache instead of the wire.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub cached: bool,
    /// §28 P1: how many automatic backoff retries (429/502/503/504) were
    /// spent before this response. Omitted when zero.
    #[serde(skip_serializing_if = "is_zero_retries")]
    pub retries: u8,
}

fn is_zero_retries(retries: &u8) -> bool {
    *retries == 0
}

#[derive(Debug, thiserror::Error)]
pub enum WebError {
    #[error("invalid url: {0}")]
    InvalidUrl(String),
    #[error("blocked host for safety: {0}")]
    BlockedHost(String),
    #[error("fetch failed: {0}")]
    Http(String),
    /// Every search engine is unavailable, with each one's reason.
    #[error("search failed: {0}")]
    Search(String),
}

/// Fetch `url` over HTTP(S) and return extracted text. Guards against SSRF by
/// allowing only http/https and rejecting loopback/private/link-local/metadata
/// addresses (by literal IP and DNS resolution) — and because redirects are
/// followed by hand (KI-012), every hop passes the site policy, the SSRF
/// guard, and robots.txt before its request is sent, so no protected host
/// ever receives a GET. Body size and wall-clock time are capped.
///
/// # Errors
/// Fails when the URL does not parse, the site policy or the SSRF guard
/// rejects a host on the way (including redirect hops), robots.txt disallows
/// a hop's path, or the client cannot be built, the request cannot be sent,
/// or the body cannot be read.
pub fn web_fetch(input: &WebFetchInput) -> Result<WebFetchReport, WebError> {
    let url =
        reqwest::Url::parse(&input.url).map_err(|error| WebError::InvalidUrl(error.to_string()))?;
    // KI-009 site policy: refuse before the SSRF guard and the cache lookup.
    // Before the cache, because a list entry added later must also kill the
    // cached copy; before any request, because a blocked page must cost zero.
    if let Some(error) = policy_rejection(&url) {
        return Err(error);
    }
    ensure_public(&url)?;

    let client = blocking_client()?;

    // Opt-in session cookies: when HEARTFLOW_COOKIE_JAR names a file, replay
    // stored cookies for this host and capture any the server sets. Unset keeps
    // web_fetch stateless so no one is surprised by a state file on disk.
    let jar_path = cookie_jar_path();
    let mut jar = jar_path
        .as_ref()
        .map(|path| load_cookie_jar(path))
        .unwrap_or_default();
    let now_secs = unix_now();
    let wants_raw = input.raw.unwrap_or(false);
    let refresh = input.refresh.unwrap_or(false);
    let cache_dir = web_cache_dir();

    // §28 P1: a fresh TTL-cache entry serves the request without touching the
    // wire; the query-biased selection still reruns on the cached text.
    if !refresh {
        if let Some(dir) = cache_dir.as_deref() {
            if let Some(entry) = load_cached_fetch(dir, &cache_key(&input.url, wants_raw)) {
                let ttl = cache_ttl_secs(&url, &entry.content_type);
                if now_secs - entry.fetched_at <= ttl {
                    return Ok(finalize_report(
                        entry,
                        true,
                        0,
                        input.query.as_deref(),
                        input.offset.unwrap_or(0),
                    ));
                }
            }
        }
    }

    // KI-012: the client does not auto-follow, so this loop owns every hop.
    // Each iteration re-derives the guards from `current`: a redirect onto an
    // internal host, a blocked site, or a disallowed path is refused before
    // that hop's request — the old auto-follow sent the GET first and only
    // checked the endpoint afterwards.
    let mut current = url.clone();
    let mut hops = 0usize;
    let mut retries: u8 = 0;
    let mut set_cookies: Vec<String> = Vec::new();
    let response = loop {
        if let Some(error) = policy_rejection(&current) {
            return Err(error);
        }
        ensure_public(&current)?;
        // §28 P1: robots.txt compliance, then per-host pacing. Fail-open
        // robots (missing/erroring file = allow) is the universal convention;
        // a disallowed path is refused, not silently emptied.
        let robots = robots_rules_for(&current);
        if !robots_path_allowed(&robots, current.path()) {
            return Err(WebError::BlockedHost(format!(
                "robots.txt disallows {} on {}",
                current.path(),
                current.host_str().unwrap_or_default()
            )));
        }
        let host = current.host_str().unwrap_or_default().to_ascii_lowercase();
        wait_turn_for_host(&host, robots.crawl_delay);

        // §28 P1: send with automatic backoff. Retryable statuses
        // (429/502/503/504) get `FETCH_MAX_RETRIES` extra sends honoring
        // `Retry-After` or the exponential curve; anything else surfaces
        // as-is.
        let now = unix_now();
        let is_secure = current.scheme() == "https";
        let mut answered = None;
        for attempt in 0..=FETCH_MAX_RETRIES {
            let mut request = client.get(current.clone());
            if let Some(header) = build_cookie_header(&jar, &host, current.path(), is_secure, now) {
                request = request.header(reqwest::header::COOKIE, header);
            }
            let sent = request
                .send()
                .map_err(|error| WebError::Http(error.to_string()))?;
            let status = sent.status().as_u16();
            let retry_after = sent
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.trim().parse::<u64>().ok());
            match retry_plan(status, attempt, retry_after) {
                Some(delay) => {
                    retries += 1;
                    drop(sent);
                    std::thread::sleep(delay);
                }
                None => {
                    answered = Some(sent);
                    break;
                }
            }
        }
        let Some(response) = answered else {
            return Err(WebError::Http(
                "retry budget exhausted without a final response".to_string(),
            ));
        };
        set_cookies.extend(
            response
                .headers()
                .get_all(reqwest::header::SET_COOKIE)
                .iter()
                .filter_map(|value| value.to_str().ok())
                .map(str::to_string),
        );
        if response.status().is_redirection() {
            let location = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|value| value.to_str().ok())
                .map(str::to_string);
            drop(response);
            let Some(location) = location else {
                return Err(WebError::Http(format!(
                    "redirect status without a Location header after {hops} hop(s)"
                )));
            };
            hops += 1;
            if hops > MAX_REDIRECT_HOPS {
                return Err(WebError::Http(format!(
                    "more than {MAX_REDIRECT_HOPS} redirects"
                )));
            }
            current = current.join(&location).map_err(|error| {
                WebError::Http(format!("bad redirect location {location:?}: {error}"))
            })?;
            continue;
        }
        break response;
    };
    let final_url = current;
    let status = response.status().as_u16();
    let ok_status = response.status().is_success();
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_string();

    let mut buf = Vec::new();
    response
        .take(MAX_RESPONSE_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|error| WebError::Http(error.to_string()))?;
    let over_cap = buf.len() as u64 > MAX_RESPONSE_BYTES;
    if over_cap {
        buf.truncate(usize::try_from(MAX_RESPONSE_BYTES).unwrap_or(usize::MAX));
    }
    let body = decode_body(&buf, &content_type);

    let is_html = !wants_raw
        && (content_type.contains("html")
            || body.trim_start().starts_with("<!DOCTYPE")
            || body.trim_start().starts_with("<html"));
    let title = is_html.then(|| extract_title(&body)).flatten();
    // Cache stores the pre-selection text: selection is per-request (§34 P0).
    // `body` stays alive beside the text for the KI-010 sanity check, which
    // reads the raw markup (challenge markers live in attributes, not text).
    let (text, raw) = if is_html {
        (html_to_markdown(&body), body)
    } else {
        (body.clone(), body)
    };
    let unreadable = body_sanity(&content_type, &raw, &text, is_html);

    let entry = CachedFetch {
        url: final_url.to_string(),
        raw: wants_raw,
        fetched_at: unix_now(),
        status,
        content_type: content_type.clone(),
        title: title.clone(),
        over_cap,
        text: text.clone(),
    };
    // §28 P1: only successful, within-cap extracts are cached. KI-010 adds
    // readable: a cached challenge page would poison every retry for the
    // whole TTL.
    if ok_status && !over_cap && unreadable.is_none() {
        if let Some(dir) = cache_dir.as_deref() {
            store_cached_fetch(dir, &cache_key(&input.url, wants_raw), &entry);
        }
    }

    let mut report = finalize_report(
        entry,
        false,
        retries,
        input.query.as_deref(),
        input.offset.unwrap_or(0),
    );
    report.unreadable = unreadable;

    let mut cookie_jar_warning = None;
    if let (Some(path), Some(final_host)) = (jar_path.as_deref(), final_url.host_str()) {
        store_set_cookies(&mut jar, &set_cookies, final_host, unix_now());
        if let Err(error) = save_cookie_jar(path, &jar) {
            cookie_jar_warning = Some(format!(
                "cookie jar at {} could not be saved: {error}; cookies set by this response \
                 are gone at the next turn",
                path.display()
            ));
        }
    }
    report.cookie_jar_warning = cookie_jar_warning;

    Ok(report)
}

/// Persistent cookies keyed by host scope, each entry remembering the security
/// and lifetime attributes the server set: `Secure` (replay only over https),
/// `Path` (prefix match on a `/` boundary), and `Max-Age` folded to an absolute
/// Unix expiry. `Expires` HTTP-dates are intentionally not parsed and fail open
/// as session cookies, matching `retry.rs`'s refusal to hand-roll date math.
/// Scoping by `Domain` (or the response host) covers login/session replay for
/// the built-in `web_fetch` without pulling a cookie crate into the deps.
type CookieJar = BTreeMap<String, BTreeMap<String, StoredCookie>>;

/// One stored cookie: its value plus the attributes that gate replay.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
struct StoredCookie {
    value: String,
    /// `Secure`: only send back over an https request.
    #[serde(default)]
    secure: bool,
    /// Absolute expiry in Unix seconds, folded from `Max-Age`. `None` is a
    /// session cookie; a timestamp at or before now means "drop on replay".
    #[serde(default)]
    expires: Option<i64>,
    /// `Path` attribute; `None` matches any path.
    #[serde(default)]
    path: Option<String>,
}

/// Backward-compatible deserialization: jars written before these attributes
/// existed stored a bare string value. Accept both shapes so an old cookie file
/// upgrades in place instead of being discarded.
impl<'de> Deserialize<'de> for StoredCookie {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Repr {
            Legacy(String),
            Full {
                value: String,
                #[serde(default)]
                secure: bool,
                #[serde(default)]
                expires: Option<i64>,
                #[serde(default)]
                path: Option<String>,
            },
        }
        Ok(match Repr::deserialize(deserializer)? {
            Repr::Legacy(value) => StoredCookie {
                value,
                secure: false,
                expires: None,
                path: None,
            },
            Repr::Full {
                value,
                secure,
                expires,
                path,
            } => StoredCookie {
                value,
                secure,
                expires,
                path,
            },
        })
    }
}

/// Current Unix time in seconds, saturating to a sane bound rather than
/// panicking on a clock before the epoch.
fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// Jar file path when cookie persistence is enabled via `HEARTFLOW_COOKIE_JAR`.
fn cookie_jar_path() -> Option<PathBuf> {
    env::var_os("HEARTFLOW_COOKIE_JAR").map(PathBuf::from)
}

fn load_cookie_jar(path: &Path) -> CookieJar {
    fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

/// Persist the jar, reporting failure instead of discarding it: the caller
/// turns this into a note on the fetch report, because a jar that silently
/// stops being written is indistinguishable from a server that stopped
/// sending cookies.
fn save_cookie_jar(path: &Path, jar: &CookieJar) -> std::io::Result<()> {
    let text = serde_json::to_string_pretty(jar)
        .map_err(|error| std::io::Error::other(format!("serialize failed: {error}")))?;
    fs::write(path, text)
}

/// A stored `scope` applies to `host` on exact match or parent-domain suffix
/// (`example.com` covers `www.example.com`, never `evilexample.com`).
fn host_matches(scope: &str, host: &str) -> bool {
    host == scope || host.ends_with(&format!(".{scope}"))
}

/// Build a `Cookie` header from every jar entry whose scope applies to `host`,
/// filtered by the request's security and path context and by expiry: a `Secure`
/// cookie is withheld over plain http, an expired one is dropped, and a cookie
/// scoped to a `Path` is sent only when the request path matches.
fn build_cookie_header(
    jar: &CookieJar,
    host: &str,
    request_path: &str,
    is_secure: bool,
    now_secs: i64,
) -> Option<String> {
    let mut pairs = Vec::new();
    for (scope, cookies) in jar {
        if !host_matches(scope, host) {
            continue;
        }
        for (name, cookie) in cookies {
            if cookie.secure && !is_secure {
                continue;
            }
            if cookie.expires.is_some_and(|expires| now_secs >= expires) {
                continue;
            }
            if cookie
                .path
                .as_deref()
                .is_some_and(|path| !path_matches(path, request_path))
            {
                continue;
            }
            pairs.push(format!("{name}={}", cookie.value));
        }
    }
    (!pairs.is_empty()).then(|| pairs.join("; "))
}

/// RFC 6265 path matching: `cookie_path` applies when it equals the request
/// path or is a prefix ending at a `/` boundary, so `/foo` covers `/foo` and
/// `/foo/bar` but never `/foobar`.
fn path_matches(cookie_path: &str, request_path: &str) -> bool {
    let cookie_path = if cookie_path.is_empty() {
        "/"
    } else {
        cookie_path
    };
    if cookie_path == request_path {
        return true;
    }
    if !request_path.starts_with(cookie_path) {
        return false;
    }
    cookie_path.ends_with('/') || request_path[cookie_path.len()..].starts_with('/')
}

/// Split a `Set-Cookie` value into (name, optional Domain attribute, stored
/// cookie). `Max-Age` (delta seconds) is folded into an absolute Unix expiry
/// against `now_secs`; `Secure` and `Path` are captured. `Expires` HTTP-dates
/// are intentionally not parsed (see `StoredCookie`).
fn parse_set_cookie(raw: &str, now_secs: i64) -> Option<(String, Option<String>, StoredCookie)> {
    let mut segments = raw.split(';');
    let (name, value) = segments.next()?.split_once('=')?;
    let name = name.trim();
    if name.is_empty() {
        return None;
    }
    let mut domain = None;
    let mut path = None;
    let mut secure = false;
    let mut expires = None;
    for attr in segments {
        let val_start = attr.find('=');
        let key = match val_start {
            Some(idx) => attr[..idx].trim(),
            None => attr.trim(),
        };
        if key.eq_ignore_ascii_case("secure") {
            secure = true;
            continue;
        }
        let Some(val) = val_start.map(|idx| attr[idx + 1..].trim()) else {
            continue;
        };
        if key.eq_ignore_ascii_case("domain") {
            domain = Some(val.to_string());
        } else if key.eq_ignore_ascii_case("path") && !val.is_empty() {
            path = Some(val.to_string());
        } else if key.eq_ignore_ascii_case("max-age") {
            if let Ok(secs) = val.parse::<i64>() {
                expires = Some(now_secs.saturating_add(secs));
            }
        }
    }
    Some((
        name.to_string(),
        domain,
        StoredCookie {
            value: value.trim().to_string(),
            secure,
            expires,
            path,
        },
    ))
}

/// Merge captured `Set-Cookie` headers into `jar`, scoping each by its `Domain`
/// attribute (leading dot stripped) or the response host when absent.
fn store_set_cookies(
    jar: &mut CookieJar,
    set_cookies: &[String],
    response_host: &str,
    now_secs: i64,
) {
    let response_host = response_host.to_ascii_lowercase();
    for raw in set_cookies {
        let Some((name, domain, cookie)) = parse_set_cookie(raw, now_secs) else {
            continue;
        };
        let scope = domain.map_or_else(
            || response_host.clone(),
            |domain| domain.trim_start_matches('.').to_ascii_lowercase(),
        );
        if scope.is_empty() {
            continue;
        }
        jar.entry(scope).or_default().insert(name, cookie);
    }
}

/// Reject non-http(s) schemes and any host that resolves to a private, loopback,
/// link-local, multicast, or otherwise internal address.
pub(crate) fn ensure_public(url: &reqwest::Url) -> Result<(), WebError> {
    if !matches!(url.scheme(), "http" | "https") {
        return Err(WebError::InvalidUrl(format!(
            "unsupported scheme '{}'",
            url.scheme()
        )));
    }
    let host = url
        .host_str()
        .ok_or_else(|| WebError::InvalidUrl("url has no host".to_string()))?;
    let host_lower = host.to_ascii_lowercase();
    if host_lower == "localhost"
        || [".localhost", ".local", ".internal"]
            .iter()
            .copied()
            .any(|suffix| host_lower.ends_with(suffix))
    {
        return Err(WebError::BlockedHost(host.to_string()));
    }

    if let Ok(ip) = host.parse::<IpAddr>() {
        return if is_blocked_ip(ip) {
            Err(WebError::BlockedHost(host.to_string()))
        } else {
            Ok(())
        };
    }

    let port = url.port_or_known_default().unwrap_or(443);
    let ips = (host, port)
        .to_socket_addrs()
        .map_err(|_| WebError::BlockedHost(format!("{host} (unresolved)")))?
        .map(|addr| addr.ip())
        .collect::<Vec<_>>();
    if ips.is_empty() {
        return Err(WebError::BlockedHost(format!("{host} (no addresses)")));
    }
    if ips.iter().copied().any(is_blocked_ip) {
        return Err(WebError::BlockedHost(host.to_string()));
    }
    Ok(())
}

/// Internal-use address ranges an agent must never reach (SSRF / cloud metadata).
fn is_blocked_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_multicast()
                || v4.is_broadcast()
        }
        IpAddr::V6(v6) => {
            // Order matters: some toolchains map `::1` through `to_ipv4`, so
            // check native IPv6 internal ranges before any embedded-IPv4 fallback.
            if v6.is_loopback() || v6.is_unspecified() || v6.is_multicast() {
                return true;
            }
            // fc00::/7 unique-local addresses.
            if (v6.segments()[0] & 0xfe00) == 0xfc00 {
                return true;
            }
            if let Some(v4) = v6.to_ipv4() {
                return is_blocked_ip(IpAddr::V4(v4));
            }
            false
        }
    }
}

/// Extract the first `<title>` text from an HTML document.
/// §34 P0 block selection with KI-016 granularity. Selection units are
/// blank-line blocks; an oversized block is first split at its heading lines
/// (`#`–`######`), then at line boundaries, then hard-split — so no unit
/// exceeds [`UNIT_MAX_CHARS`] and one huge block can no longer eat the whole
/// budget (the KI-016 repro: neovim.io's first+last blocks alone passed the
/// 20K cap and nothing middle survived any query). The first unit always
/// survives; the last only while it is small (a giant tail is footer more
/// often than conclusion). `offset > 0` pages: the window is then the
/// contiguous units from that index, ends no longer forced.
fn select_blocks_by_budget(
    text: &str,
    max_chars: usize,
    query: Option<&str>,
    offset: usize,
) -> Selection {
    let units = split_units(text);
    let total = units.len();

    // Score: term overlap with the query when present, else 1.0 (ties broken
    // by stride sampling below). Terms are split on non-alphanumeric runs.
    let query_terms: Vec<String> = query
        .map(|q| {
            q.to_lowercase()
                .split(|c: char| !c.is_alphanumeric())
                .filter(|t| t.len() > 1)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let scores: Vec<f64> = units
        .iter()
        .map(|unit| {
            if query_terms.is_empty() {
                return 1.0;
            }
            let lower = unit.to_lowercase();
            let hits = query_terms
                .iter()
                .filter(|term| lower.contains(term.as_str()))
                .count();
            f64::from(u32::try_from(hits).unwrap_or(0)) / query_terms.len() as f64
        })
        .collect();
    // KI-016: a query that matches nothing must say so, or the model reads a
    // query-biased cut as if the words had steered it.
    let query_hit = (!query_terms.is_empty()).then(|| scores.iter().any(|&score| score > 0.0));

    if total == 0 {
        return Selection {
            text: String::new(),
            omitted: 0,
            total,
            next_offset: None,
            query_hit,
        };
    }
    if offset >= total {
        return Selection {
            text: format!(
                "(offset {offset} is past the end; this page has {total} blocks - fetch a smaller offset)"
            ),
            omitted: 0,
            total,
            next_offset: None,
            query_hit,
        };
    }

    // Everything fits: pass the text through unchanged, like the old
    // short-page fast path.
    let total_chars: usize = units.iter().map(|unit| unit.chars().count() + 2).sum();
    if offset == 0 && total_chars <= max_chars {
        return Selection {
            text: text.to_string(),
            omitted: 0,
            total,
            next_offset: None,
            query_hit,
        };
    }

    // Pagination window: contiguous units from `offset` while the budget
    // lasts. Units are capped, so at least one always fits the fresh budget.
    if offset > 0 {
        let mut budget = max_chars;
        let mut end = offset;
        while end < total {
            let cost = units[end].chars().count() + 2;
            if cost > budget {
                break;
            }
            budget -= cost;
            end += 1;
        }
        let mut out = units[offset..end].join("\n\n");
        let next_offset = (end < total).then_some(end);
        if let Some(next) = next_offset {
            out.push_str(&format!(
                "\n\n[… blocks {next} to {} follow; fetch again with offset={next} …]",
                total - 1
            ));
        }
        return Selection {
            text: out,
            omitted: total - end,
            total,
            next_offset,
            query_hit,
        };
    }

    // Page one: ends always (last only while small) + a ranked middle.
    let last = total - 1;
    let keep_last = last > 0 && units[last].chars().count() <= LAST_UNIT_KEEP_CHARS;
    let mut chosen = vec![false; total];
    chosen[0] = true;
    if keep_last {
        chosen[last] = true;
    }
    let mut budget = max_chars
        .saturating_sub(units[0].chars().count() + 2)
        .saturating_sub(if keep_last {
            units[last].chars().count() + 2
        } else {
            0
        });
    let middle: Vec<usize> = if keep_last {
        (1..last).collect()
    } else {
        (1..=last).collect()
    };
    if query_terms.is_empty() {
        // No query: even-stride sampling across the middle — keeps spread
        // instead of greedy-filling from one region. Stride is derived from
        // the middle's average unit size vs the remaining budget.
        let middle_chars: usize = middle.iter().map(|&i| units[i].chars().count() + 2).sum();
        let stride = if middle_chars > budget && budget > 0 {
            (middle_chars / budget).max(1)
        } else {
            1
        };
        for &index in middle.iter().step_by(stride) {
            let cost = units[index].chars().count() + 2;
            if cost > budget {
                continue;
            }
            chosen[index] = true;
            budget -= cost;
        }
    } else {
        // Query mode: score desc, then original position (stable).
        let mut candidates = middle;
        candidates.sort_by(|&a, &b| {
            scores[b]
                .partial_cmp(&scores[a])
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(a.cmp(&b))
        });
        for &index in &candidates {
            let cost = units[index].chars().count() + 2;
            if cost > budget {
                break;
            }
            chosen[index] = true;
            budget -= cost;
        }
    }
    let omitted = chosen.iter().filter(|keep| !**keep).count();
    let mut out = String::new();
    let mut gap = false;
    for (index, keep) in chosen.iter().enumerate() {
        if *keep {
            if gap {
                out.push_str(GAP_MARKER);
                gap = false;
            }
            out.push_str(units[index]);
            out.push_str("\n\n");
        } else {
            gap = true;
        }
    }
    let text = out.trim_end().to_string();
    // Paging resumes at the first skipped unit; a contiguous window from there
    // may re-show already-seen units later in the document (a kept tail), which
    // is the acceptable direction of overlap — nothing is skipped twice.
    let next_offset = chosen
        .iter()
        .position(|keep| !*keep)
        .filter(|_| omitted > 0);
    Selection {
        text,
        omitted,
        total,
        next_offset,
        query_hit,
    }
}

/// Longest unit the selector treats as atomic.
const UNIT_MAX_CHARS: usize = 1200;
/// The last unit is kept unconditionally only up to this size.
const LAST_UNIT_KEEP_CHARS: usize = 400;
/// Gap marker inserted where units were skipped.
const GAP_MARKER: &str = "[… omitted …]\n\n";

/// What a selection produced: the assembled text plus what the caller needs to
/// page on and to know whether the query steered anything.
#[derive(Debug)]
struct Selection {
    text: String,
    omitted: usize,
    total: usize,
    /// Offset that continues past the omitted region, when one exists.
    next_offset: Option<usize>,
    /// Whether any unit in the whole page matched at least one query term;
    /// `None` when no query was given.
    query_hit: Option<bool>,
}

/// Split extracted text into selection units: blank-line blocks, oversized
/// blocks split at heading lines, then at line boundaries, then hard-split at
/// [`UNIT_MAX_CHARS`] for a line with no boundaries at all. Every unit is a
/// slice of the original, so assembly stays copy-free.
fn split_units(text: &str) -> Vec<&str> {
    let mut units = Vec::new();
    for block in text.split("\n\n").filter(|block| !block.trim().is_empty()) {
        if block.chars().count() <= UNIT_MAX_CHARS {
            units.push(block);
            continue;
        }
        // Oversized block: cut at heading lines first (a heading leads its
        // section), then cap each piece at line boundaries.
        let mut cuts: Vec<usize> = Vec::new();
        let mut offset = 0usize;
        for line in block.split_inclusive('\n') {
            if offset > 0 && is_heading_line(line) {
                cuts.push(offset);
            }
            offset += line.len();
        }
        if cuts.is_empty() {
            push_line_capped(&mut units, block);
        } else {
            let mut begin = 0usize;
            for cut in cuts {
                push_line_capped(&mut units, &block[begin..cut]);
                begin = cut;
            }
            push_line_capped(&mut units, &block[begin..]);
        }
    }
    units
}

/// `#` through `######` followed by a space, at the start of a line.
fn is_heading_line(line: &str) -> bool {
    let hashes = line.len() - line.trim_start_matches('#').len();
    (1..=6).contains(&hashes) && line[hashes..].starts_with(' ')
}

/// Push `segment` as units of at most [`UNIT_MAX_CHARS`] chars, cutting at
/// line boundaries; a line longer than the cap is hard-split by chars.
fn push_line_capped<'a>(units: &mut Vec<&'a str>, segment: &'a str) {
    let mut unit_start = 0usize;
    let mut unit_chars = 0usize;
    let mut offset = 0usize;
    for line in segment.split_inclusive('\n') {
        let line_end = offset + line.len();
        let line_chars = line.chars().count();
        if line_chars > UNIT_MAX_CHARS {
            if unit_chars > 0 {
                units.push(&segment[unit_start..offset]);
            }
            push_char_capped(units, line);
            unit_start = line_end;
            unit_chars = 0;
        } else if unit_chars > 0 && unit_chars + line_chars > UNIT_MAX_CHARS {
            units.push(&segment[unit_start..offset]);
            unit_start = offset;
            unit_chars = line_chars;
        } else {
            unit_chars += line_chars;
        }
        offset = line_end;
    }
    if offset > unit_start {
        units.push(&segment[unit_start..offset]);
    }
}

/// Split `text` into pieces of at most [`UNIT_MAX_CHARS`] chars at char
/// boundaries. Always pushes at least one piece.
fn push_char_capped<'a>(units: &mut Vec<&'a str>, text: &'a str) {
    let mut start = 0usize;
    let mut count = 0usize;
    for (byte_index, _) in text.char_indices() {
        if count == UNIT_MAX_CHARS {
            units.push(&text[start..byte_index]);
            start = byte_index;
            count = 0;
        }
        count += 1;
    }
    units.push(&text[start..]);
}

/// Decode a response body to text (KI-013), in order of authority:
/// Content-Type's `charset` parameter, a byte-order mark, `<meta charset>` in
/// the first 1024 bytes, strict UTF-8, and finally chardetng's statistical
/// guess decoded through encoding_rs. The lossy-UTF-8 fallback this replaces
/// mojibake'd every GBK page on the way through.
fn decode_body(bytes: &[u8], content_type: &str) -> String {
    for part in content_type.split(';') {
        if let Some(label) = part.trim().strip_prefix("charset=") {
            let label = label.trim_matches(|c| c == '"' || c == '\'');
            if let Some(encoding) = encoding_rs::Encoding::for_label(label.as_bytes()) {
                return encoding.decode(bytes).0.into_owned();
            }
        }
    }
    if let Some((encoding, bom_len)) = encoding_rs::Encoding::for_bom(bytes) {
        return encoding.decode(&bytes[bom_len..]).0.into_owned();
    }
    if let Some(encoding) = meta_charset(bytes) {
        return encoding.decode(bytes).0.into_owned();
    }
    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.to_string();
    }
    // 1.0 renames the boolean flags into enums; `Deny` mirrors the old
    // `allow_utf8: false` (the bytes are known non-UTF-8 here, so forcing a
    // legacy candidate avoids re-emitting the same bytes lossily). Same idiom
    // as runtime's `read_text`.
    let mut detector = chardetng::EncodingDetector::new(chardetng::Iso2022JpDetection::Allow);
    detector.feed(bytes, true);
    detector
        .guess(None, chardetng::Utf8Detection::Deny)
        .decode(bytes)
        .0
        .into_owned()
}

/// The `<meta charset>` / `<meta http-equiv content>` label in the first 1024
/// bytes, as an encoding. The head is matched ASCII-lowercased and lossy —
/// charset labels are ASCII, and the surrounding markup may be any encoding.
fn meta_charset(bytes: &[u8]) -> Option<&'static encoding_rs::Encoding> {
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(1024)]).to_ascii_lowercase();
    let mut from = 0usize;
    while let Some(pos) = head[from..].find("charset=") {
        let rest = &head[from + pos + "charset=".len()..];
        let label: String = rest
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .collect();
        if let Some(encoding) = encoding_rs::Encoding::for_label(label.as_bytes()) {
            return Some(encoding);
        }
        from += pos + "charset=".len();
    }
    None
}

/// Short-body markers for the KI-010 challenge and login classes, from the
/// pages actually observed (§38 定案四). Only checked under 600 visible chars,
/// so a long page mentioning 登录 or a captcha is never misjudged.
const CHALLENGE_MARKERS: [&str; 15] = [
    "checking your browser",
    "just a moment",
    "verify you are human",
    "enable javascript and cookies",
    "ddos protection",
    "challenge-platform",
    "__ac_nonce",
    "__ac_signature",
    "人机验证",
    "安全验证",
    "滑块验证",
    "正在验证您的浏览器",
    "浏览器安全检查",
    "访问过于频繁",
    "请完成验证",
];
const LOGIN_MARKERS: [&str; 1] = ["登录后查看"];

/// KI-010 body sanity: name why a 2xx body still is not readable text, `None`
/// when it looks fine. Pure, no I/O. The caller refuses to cache a named
/// body, so a challenge page can never poison the TTL cache.
fn body_sanity(content_type: &str, raw: &str, extracted: &str, is_html: bool) -> Option<String> {
    let lower_type = content_type.to_ascii_lowercase();
    let binary = lower_type.starts_with("image/")
        || lower_type.starts_with("audio/")
        || lower_type.starts_with("video/")
        || lower_type.starts_with("font/")
        || lower_type.contains("octet-stream")
        || lower_type.contains("application/pdf")
        || lower_type.contains("application/zip");
    if binary {
        let note = if lower_type.contains("pdf") {
            "; pdf is not supported - look for an HTML version"
        } else {
            ""
        };
        return Some(format!(
            "binary body ({content_type}): web_fetch cannot extract text from it{note}"
        ));
    }
    if raw.contains('\0') {
        return Some(format!(
            "binary body (NUL bytes under {content_type}): web_fetch cannot extract text from it"
        ));
    }
    let total = raw.chars().count();
    let replacements = raw.matches('\u{FFFD}').count();
    if total > 0 && replacements * 20 > total {
        return Some(format!(
            "undecodable body: {replacements} of {total} characters are replacement characters after decoding"
        ));
    }
    if is_html {
        let visible: usize = extracted
            .split_whitespace()
            .map(|part| part.chars().count())
            .sum();
        // Challenge and login first: their visible text is usually under the
        // empty threshold too, and the marker verdict is the actionable one.
        if visible < 600 {
            let lower = raw.to_lowercase();
            if let Some(marker) = CHALLENGE_MARKERS
                .iter()
                .find(|marker| lower.contains(*marker))
            {
                return Some(format!(
                    "bot-challenge page: the short body carries the marker {marker:?}; web_fetch cannot pass it - look for the same content elsewhere"
                ));
            }
            if LOGIN_MARKERS.iter().any(|marker| raw.contains(marker)) {
                return Some(String::from(
                    "login wall: the short body asks for sign-in; web_fetch cannot pass it - look for the same content elsewhere",
                ));
            }
        }
        if visible < 80 {
            return Some(String::from(
                "empty body: 2xx but the HTML yields no text - the page renders by JavaScript and web_fetch sees nothing",
            ));
        }
    }
    None
}

fn extract_title(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let start = lower.find("<title")?;
    let gt = lower[start..].find('>')?;
    let content_start = start + gt + 1;
    let end = lower[content_start..].find("</title>")?;
    let raw = &html[content_start..content_start + end];
    let text = html_to_text(raw);
    (!text.is_empty()).then_some(text)
}

/// Strip markup to readable text: drop script/style/head/svg/template blocks,
/// remove remaining tags, decode common entities, and collapse whitespace.
pub(crate) fn html_to_text(html: &str) -> String {
    let lower = html.to_ascii_lowercase();
    let bytes = html.as_bytes();
    let skip = [
        "<script",
        "<style",
        "<head",
        "<noscript",
        "<template",
        "<svg",
    ];
    let mut out = String::with_capacity(html.len() / 2 + 8);
    let mut i = 0_usize;
    while i < bytes.len() {
        let mut advanced = false;
        for tag in skip {
            if lower[i..].starts_with(tag) {
                let name = &tag[1..];
                let close_needle = format!("</{name}");
                if let Some(rel) = lower[i..].find(&close_needle) {
                    let mut j = i + rel + close_needle.len();
                    while j < bytes.len() && bytes[j] != b'>' {
                        j += 1;
                    }
                    i = (j + 1).min(bytes.len());
                    advanced = true;
                    break;
                }
            }
        }
        if advanced {
            continue;
        }
        if bytes[i] == b'<' {
            // A block tag is a word boundary; an inline tag is not. Dropping
            // `<strong>` from `正则<strong>表达式</strong>` must leave 正则表达式
            // whole, which only matters for scripts without spaces between words.
            if !is_inline_tag(&lower[i..]) {
                out.push(' ');
            }
            while i < bytes.len() && bytes[i] != b'>' {
                i += 1;
            }
            i = (i + 1).min(bytes.len());
            continue;
        }
        // Search the entity window by byte: `;` is ASCII, so its offset is always
        // a char boundary, while `i + 12` need not be (a window cut mid-character
        // would panic on the slice below).
        if bytes[i] == b'&' {
            let limit = (i + 12).min(bytes.len());
            if let Some(semi) = bytes[i..limit].iter().position(|b| *b == b';') {
                out.push_str(&decode_entity(&lower[i + 1..i + semi]));
                i += semi + 1;
                continue;
            }
        }
        let ch = html[i..].chars().next().unwrap_or('\u{fffd}');
        out.push(ch);
        i += ch.len_utf8();
    }
    collapse_whitespace(&out)
}

/// Tags that format or link text inside a word.
const INLINE_TAGS: &[&str] = &[
    "a", "abbr", "b", "bdi", "bdo", "cite", "code", "em", "font", "i", "kbd", "mark", "nobr", "q",
    "s", "small", "span", "strong", "sub", "sup", "time", "tt", "u", "var", "wbr",
];

/// Whether the tag starting at `tag` (which begins with `<`) is inline.
fn is_inline_tag(tag: &str) -> bool {
    let name = tag
        .strip_prefix("</")
        .or_else(|| tag.strip_prefix('<'))
        .unwrap_or_default();
    let len = name.bytes().take_while(u8::is_ascii_alphanumeric).count();
    INLINE_TAGS.contains(&&name[..len])
}

/// Decode the handful of HTML entities that commonly appear in body text.
pub(crate) fn decode_entity(name: &str) -> String {
    match name {
        "amp" => "&".to_string(),
        "lt" => "<".to_string(),
        "gt" => ">".to_string(),
        "quot" => "\"".to_string(),
        "apos" => "'".to_string(),
        "nbsp" => " ".to_string(),
        // Typographic spacing and punctuation: search engines lean on these.
        "ensp" | "emsp" | "thinsp" => " ".to_string(),
        "hellip" => "…".to_string(),
        "mdash" => "—".to_string(),
        "ndash" => "–".to_string(),
        "lsquo" | "rsquo" => "'".to_string(),
        "ldquo" | "rdquo" => "\"".to_string(),
        "middot" => "·".to_string(),
        "copy" => "©".to_string(),
        other => {
            if let Some(hex) = other
                .strip_prefix("#x")
                .or_else(|| other.strip_prefix("#X"))
            {
                u32::from_str_radix(hex, 16)
                    .ok()
                    .and_then(char::from_u32)
                    .map_or_else(|| format!("&{other};"), String::from)
            } else if let Some(dec) = other.strip_prefix('#') {
                dec.parse::<u32>()
                    .ok()
                    .and_then(char::from_u32)
                    .map_or_else(|| format!("&{other};"), String::from)
            } else {
                format!("&{other};")
            }
        }
    }
}

/// Collapse all runs of whitespace (including newlines) into single spaces.
pub(crate) fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Decode HTML entities in a tag-free text run (reusing [`decode_entity`]).
fn decode_html_text(text: &str) -> String {
    let lower = text.to_ascii_lowercase();
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0usize;
    while i < bytes.len() {
        // Same byte-wise scan as `html_to_text`, for the same reason.
        if bytes[i] == b'&' {
            let limit = (i + 12).min(bytes.len());
            if let Some(semi) = bytes[i..limit].iter().position(|b| *b == b';') {
                out.push_str(&decode_entity(&lower[i + 1..i + semi]));
                i += semi + 1;
                continue;
            }
        }
        let ch = text[i..].chars().next().unwrap_or('\u{fffd}');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Ensure `out` sits at the start of a fresh line (no-op at buffer start or when
/// already on a new line), so block elements break without stacking blank rows.
fn ensure_newline(out: &mut String) {
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
}

/// Append decoded text, collapsing any whitespace run to a single space (unless
/// `collapse` is false, i.e. inside a `<pre>` block) and never starting a line
/// with a stray space.
fn push_text(out: &mut String, text: &str, collapse: bool) {
    let decoded = decode_html_text(text);
    if !collapse {
        out.push_str(&decoded);
        return;
    }
    for ch in decoded.chars() {
        if ch.is_whitespace() {
            if !out.is_empty() && !out.ends_with('\n') && !out.ends_with(' ') && !out.ends_with('[')
            {
                out.push(' ');
            }
            continue;
        }
        out.push(ch);
    }
}

/// Extract the value of attribute `key` from an opening tag's interior (the text
/// after `<`). Byte offsets of the lower-cased copy line up with the original
/// because only ASCII folding differs, so the value is sliced case-preservingly
/// (URL paths are case sensitive) and entity-decoded.
pub(crate) fn attr(tag: &str, key: &str) -> Option<String> {
    let lower_tag = tag.to_ascii_lowercase();
    let at = lower_tag.find(key)?;
    let after = &lower_tag[at + key.len()..];
    let ws = after.len() - after.trim_start().len();
    let eq = after.trim_start();
    if !eq.starts_with('=') {
        return None;
    }
    let value_from = at + key.len() + ws + 1; // just past '='
    let rest = tag.get(value_from..)?.trim_start();
    let first = *rest.as_bytes().first()?;
    let value = if first == b'"' || first == b'\'' {
        let s = &rest[1..];
        let end = s.find(first as char)?;
        &s[..end]
    } else {
        let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        &rest[..end]
    };
    (!value.is_empty()).then(|| decode_html_text(value))
}

/// Turn an HTML document into lightweight, structure-preserving markdown, so a
/// documentation page reaches the model as readable sections rather than one
/// collapsed line. It drops non-prose blocks (`script`/`style`/`head`/...), puts
/// block elements on their own line, marks headings with `#`, list items with
/// `- `, fences `<pre>` as code, and keeps anchors as `[text](url)` so the agent
/// can act on the URL (a keyless, dependency-free idea borrowed from how good
/// agent fetch tools spend tokens). Not a full DOM parser: unrecognised markup
/// degrades to its text content.
#[allow(clippy::too_many_lines)] // one cohesive linear HTML scanner
fn html_to_markdown(html: &str) -> String {
    // Whole-document skip list: non-content containers whose entire subtree
    // is noise for the model. The first six are structural (script/style...);
    // the readability six (roadmap C-2 ②) drop page chrome — navigation,
    // banners, footers, side rails, form widgets, embedded frames — before
    // any text extraction, so the article body is what survives.
    const SKIP: [&str; 12] = [
        "script", "style", "head", "noscript", "template", "svg", "nav", "header", "footer",
        "aside", "form", "iframe",
    ];
    const BLOCK: [&str; 17] = [
        "p",
        "div",
        "section",
        "article",
        "main",
        "blockquote",
        "table",
        "thead",
        "tbody",
        "tfoot",
        "ul",
        "ol",
        "dl",
        "dt",
        "dd",
        "figure",
        "figcaption",
    ];
    let lower = html.to_ascii_lowercase();
    let bytes = html.as_bytes();
    let n = bytes.len();
    let mut out = String::with_capacity(html.len() / 2 + 8);
    let mut i = 0usize;
    let mut link_href: Option<String> = None;
    let mut in_pre = false;
    while i < n {
        if bytes[i] == b'<' {
            let mut j = i + 1;
            while j < n && bytes[j] != b'>' {
                j += 1;
            }
            let inner = &html[i + 1..j.min(n)];
            i = if j < n { j + 1 } else { n };
            if inner.is_empty() {
                continue;
            }
            let closing = inner.starts_with('/');
            let body = if closing { &inner[1..] } else { inner };
            if body.starts_with('!') {
                continue; // comment or doctype
            }
            let name_end = body.find(char::is_whitespace).unwrap_or(body.len());
            let name = body[..name_end].to_ascii_lowercase();
            if SKIP.contains(&name.as_str()) {
                if !closing {
                    i = match lower[i..].find(&format!("</{name}")) {
                        Some(rel) => i + rel,
                        None => n,
                    };
                }
                continue;
            }
            match name.as_str() {
                "br" => out.push('\n'),
                "hr" => ensure_newline(&mut out),
                "pre" => {
                    ensure_newline(&mut out);
                    out.push_str("```\n");
                    in_pre = !closing;
                }
                "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                    if closing {
                        ensure_newline(&mut out);
                    } else {
                        ensure_newline(&mut out);
                        let level = name.as_bytes()[1] - b'0';
                        for _ in 0..level {
                            out.push('#');
                        }
                        out.push(' ');
                    }
                }
                "li" => {
                    if closing {
                        ensure_newline(&mut out);
                    } else {
                        ensure_newline(&mut out);
                        out.push_str("- ");
                    }
                }
                "a" => {
                    if closing {
                        if let Some(href) = link_href.take() {
                            out.push_str("](");
                            out.push_str(&href);
                            out.push(')');
                        }
                    } else if let Some(href) = attr(body, "href") {
                        if href.starts_with("http://") || href.starts_with("https://") {
                            link_href = Some(href);
                            out.push('[');
                        }
                    }
                }
                _ => {
                    if BLOCK.contains(&name.as_str()) {
                        ensure_newline(&mut out);
                    }
                }
            }
        } else {
            let mut k = i;
            while k < n && bytes[k] != b'<' {
                k += 1;
            }
            push_text(&mut out, &html[i..k], !in_pre);
            i = k;
        }
    }
    // Readability pass: after extraction, boilerplate link lists (nav bars
    // that survived inline, "related posts" rails, tag clouds) read as runs
    // of link-dominant lines; collapse them so the article prose stands out.
    collapse_link_runs(&finalize_markdown(&out))
}

/// Replace `[text](url)` spans with just `text`, so a line's non-link residue
/// can be measured. Hand-written (no regex dep): finds the `](` + `)` pair.
fn strip_md_links(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(open) = rest.find('[') {
        let after_open = &rest[open + 1..];
        if let Some(bracket) = after_open.find("](") {
            let url_part = &after_open[bracket + 2..];
            if let Some(close) = url_part.find(')') {
                out.push_str(&rest[..open]);
                out.push_str(&after_open[..bracket]);
                rest = &url_part[close + 1..];
                continue;
            }
        }
        out.push_str(&rest[..open + 1]);
        rest = &rest[open + 1..];
    }
    out.push_str(rest);
    out
}

/// A link-dominant line: mostly one or more markdown links with a nav-label
/// residue around them — a bare word or two (≤12 non-whitespace chars),
/// and crucially no sentence punctuation (prose that carries a link reads
/// "See the [guide](..) for details.", nav reads "Careers").
fn link_dominant(line: &str) -> bool {
    if !line.contains("](") {
        return false;
    }
    let stripped = strip_md_links(line);
    let trimmed = stripped.trim();
    if trimmed
        .chars()
        .any(|ch| ".,;:!?，。；：！？、".contains(ch))
    {
        return false;
    }
    trimmed.chars().filter(|ch| !ch.is_whitespace()).count() <= 12
}

/// Collapse runs of `MIN_LINK_RUN`+ consecutive link-dominant lines into one
/// marker line; shorter runs and prose-with-links lines pass through.
fn collapse_link_runs(markdown: &str) -> String {
    const MIN_LINK_RUN: usize = 4;
    let mut out: Vec<String> = Vec::new();
    let mut run: Vec<String> = Vec::new();
    for line in markdown.lines() {
        if link_dominant(line) {
            run.push(line.to_string());
        } else {
            flush_link_run(&mut out, &mut run, MIN_LINK_RUN);
            out.push(line.to_string());
        }
    }
    flush_link_run(&mut out, &mut run, MIN_LINK_RUN);
    let mut joined = out.join("\n");
    if markdown.ends_with('\n') {
        joined.push('\n');
    }
    joined
}

fn flush_link_run(out: &mut Vec<String>, run: &mut Vec<String>, min: usize) {
    if run.len() >= min {
        out.push(format!("[collapsed {} boilerplate links]", run.len()));
    } else {
        out.append(run);
    }
    run.clear();
}

/// Collapse runs of newlines to at most one blank line and trim the ends.
fn finalize_markdown(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let mut newlines = 0usize;
    for ch in src.chars() {
        if ch == '\n' {
            newlines += 1;
            continue;
        }
        if newlines > 0 {
            out.push('\n');
            if newlines > 1 {
                out.push('\n');
            }
            newlines = 0;
        }
        out.push(ch);
    }
    out.trim().to_string()
}

/// One ranked search result: a title, its URL (the actionable handle to pass to
/// `web_fetch`), a short snippet, and where it came from.
#[derive(Debug, Clone, Serialize)]
pub struct WebSearchHit {
    pub title: String,
    pub url: String,
    pub snippet: String,
    /// Engines that returned this URL, in the configured engine order.
    pub engines: Vec<String>,
    /// 1-based rank within each engine, parallel to `engines`. A URL several
    /// engines agree on is the safer pick, and these say how strongly.
    pub ranks: Vec<usize>,
}

/// Output of [`web_search`].
#[derive(Debug, Serialize)]
pub struct WebSearchReport {
    pub query: String,
    /// Engines that answered, joined with `+`: where the results came from.
    pub provider: String,
    pub hits: Vec<WebSearchHit>,
    pub note: Option<String>,
    /// Engines that failed or were skipped, each with its reason. A failure is
    /// reported, never quietly replaced by another engine's results.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub failed: BTreeMap<String, String>,
    /// KI-009: blocked-site entries and how many unique URLs each removed
    /// before fusion. Absent when nothing was excluded. A link here cannot be
    /// fetched either — look for the same content on another site.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub excluded: BTreeMap<String, usize>,
    /// Characters of title + URL + snippet this call was allowed to return.
    pub char_budget: usize,
    /// Whether lower-ranked hits were cut to stay within `char_budget`.
    pub truncated: bool,
}

#[derive(Debug, Deserialize)]
pub struct WebSearchInput {
    pub query: String,
    pub max_results: Option<usize>,
    /// Recency bound for the whole query: `day | week | month | year`. Only
    /// engines with a server-side time filter apply it (searxng, hn); the
    /// HTML SERPs ignore it (§48). Unknown words are dropped with a note.
    pub freshness: Option<String>,
}

/// Caller-side knobs of a search, as opposed to [`WebSearchInput`], which is
/// what the model fills in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WebSearchOptions {
    /// Characters of title + URL + snippet the report may contain. Hits are
    /// kept in rank order until the next one would not fit; the best hit is
    /// kept regardless.
    pub char_budget: usize,
}

impl Default for WebSearchOptions {
    fn default() -> Self {
        Self {
            char_budget: search::DEFAULT_CHAR_BUDGET,
        }
    }
}

/// Web search with the default options: the engines named by
/// `HEARTFLOW_SEARCH_ENGINES` and the default character budget.
///
/// # Errors
/// Fails when the HTTP client cannot be built or every engine is unavailable
/// (each one's reason is in the message).
pub fn web_search(input: &WebSearchInput) -> Result<WebSearchReport, WebError> {
    web_search_with(input, &WebSearchOptions::default())
}

/// Web search with explicit options. See [`web_search`] for the behavior.
///
/// # Errors
/// Same conditions as [`web_search`].
pub fn web_search_with(
    input: &WebSearchInput,
    options: &WebSearchOptions,
) -> Result<WebSearchReport, WebError> {
    let limit = input
        .max_results
        .unwrap_or(search::DEFAULT_RESULTS)
        .clamp(1, search::MAX_RESULTS);
    // Unknown freshness words are dropped rather than guessed at: an engine
    // receiving a bound it cannot parse would either error or silently
    // ignore it, and the note keeps the model aware.
    let freshness = input.freshness.as_deref().and_then(|word| {
        let bound = word.trim().to_ascii_lowercase();
        matches!(bound.as_str(), "day" | "week" | "month" | "year").then_some(bound)
    });
    search::search(
        &input.query,
        limit,
        options.char_budget,
        freshness.as_deref(),
    )
}

/// Parse `DuckDuckGo`'s HTML SERP into ranked hits. Each result is an anchor with
/// `class="result__a"` (the title, behind a `uddg=` redirect) followed by a
/// `class="result__snippet"` anchor. Pure and offline-testable; the live fetch
/// only feeds it bytes. Fusion fills in `engines` and `ranks`.
pub(crate) fn parse_duckduckgo(html: &str) -> Vec<WebSearchHit> {
    let lower = html.to_ascii_lowercase();
    let mut hits = Vec::new();
    let mut from = 0usize;
    while let Some(rel) = lower[from..].find("result__a") {
        let at = from + rel;
        let Some(gt_rel) = html[at..].find('>') else {
            break;
        };
        let gt = at + gt_rel;
        let a_start = html[..at].rfind("<a").unwrap_or(at);
        let href = attr(&html[a_start..gt], "href").unwrap_or_default();
        let Some(close_rel) = lower[gt..].find("</a>") else {
            break;
        };
        let close = gt + close_rel;
        let title = collapse_whitespace(&html_to_text(&html[gt + 1..close]));
        let snippet = match lower[close..].find("result__snippet") {
            Some(rel2) => {
                let sp = close + rel2;
                let sgt = html[sp..].find('>').map_or(sp, |g| sp + g);
                let scl = html[sgt..].find("</a>").map_or(sgt, |c| sgt + c);
                let raw = html.get((sgt + 1).min(scl)..scl).unwrap_or("");
                collapse_whitespace(&html_to_text(raw))
            }
            None => String::new(),
        };
        let url = decode_ddg_redirect(&href);
        if !url.is_empty() && !title.is_empty() {
            hits.push(WebSearchHit {
                title,
                url,
                snippet,
                engines: Vec::new(),
                ranks: Vec::new(),
            });
        }
        from = close.max(at + 1);
    }
    hits
}

/// `DuckDuckGo` wraps every result URL as `//duckduckgo.com/l/?uddg=<encoded>`.
/// Unwrap the real target (percent-decoded via the URL parser); pass through a
/// plain http(s) link, and drop anything else (e.g. ad or internal links).
pub(crate) fn decode_ddg_redirect(href: &str) -> String {
    let candidate = if href.strip_prefix("//").is_some() {
        format!("https:{href}")
    } else {
        href.to_string()
    };
    if let Ok(u) = reqwest::Url::parse(&candidate) {
        if let Some(target) = u
            .query_pairs()
            .find(|(k, _)| k == "uddg")
            .map(|(_, v)| v.into_owned())
        {
            return target;
        }
        if matches!(u.scheme(), "http" | "https") {
            return candidate;
        }
    }
    String::new()
}

#[cfg(test)]
mod tests {
    use super::{
        attr, blocking_client, build_cookie_header, collapse_whitespace, decode_ddg_redirect,
        decode_entity, decode_html_text, ensure_public, extract_title, hfproxy, host_matches,
        html_to_markdown, html_to_text, is_blocked_ip, load_cookie_jar, parse_duckduckgo,
        parse_set_cookie, path_matches, save_cookie_jar, search_client, select_blocks_by_budget,
        store_set_cookies, web_fetch, CookieJar, WebError, WebFetchInput,
    };
    use std::env;
    use std::net::IpAddr;

    #[test]
    fn block_selection_keeps_ends_and_biases_by_query() {
        // §34 P0: the tail must survive — the old head-first cut dropped it.
        let blocks: Vec<String> = (0..40)
            .map(|i| format!("block {i} filler text\nsecond line {i}"))
            .collect();
        // Plant the payload in the LAST middle block.
        let mut blocks = blocks;
        blocks[38] = "the benchmark table you asked for: 90% recall".to_string();
        let text = blocks.join("\n\n");
        let picked = select_blocks_by_budget(&text, 300, Some("benchmark table"), 0);
        assert!(
            picked.omitted > 0,
            "must have omitted some blocks: {picked:?}"
        );
        assert!(
            picked.text.contains("benchmark table"),
            "query-biased block survives"
        );
        assert!(picked.text.starts_with("block 0"), "document opening kept");
        assert!(picked.text.contains("second line 39"), "document tail kept");
        // The omitted region is reachable: the report names where to resume,
        // and paging from there returns a contiguous window from that point.
        let next = picked
            .next_offset
            .expect("an omitted middle names its offset");
        let page = select_blocks_by_budget(&text, 300, Some("benchmark table"), next);
        assert!(
            page.text.contains("benchmark table") || next < 38,
            "the resume window reaches the planted block"
        );
    }

    #[test]
    fn block_selection_without_query_keeps_a_spread_and_ends() {
        let blocks: Vec<String> = (0..30)
            .map(|i| format!("para {i} ") + &"x".repeat(40))
            .collect();
        let text = blocks.join("\n\n");
        let picked = select_blocks_by_budget(&text, 600, None, 0);
        assert!(picked.omitted > 0);
        assert!(picked.text.starts_with("para 0"));
        assert!(picked.text.contains("para 29"), "tail kept");
        assert!(picked.text.contains("[… omitted …]"), "gaps marked");
        assert!(picked.query_hit.is_none(), "no query, no hit verdict");
    }

    #[test]
    fn block_selection_short_text_passes_through() {
        let picked = select_blocks_by_budget("one\n\ntwo\n\nthree", 10_000, None, 0);
        assert_eq!(picked.omitted, 0);
        assert!(picked.text.contains("three"));
        assert_eq!(picked.next_offset, None);
    }

    /// KI-016 repro shape: one giant block with no blank lines and no query
    /// hits must still break into page-able units instead of returning whole.
    #[test]
    fn a_oversized_single_block_is_split_into_pageable_units() {
        let section = |i: usize| format!("## Section {i}\nline {i} detail");
        let text = (0..80).map(section).collect::<Vec<_>>().join("\n");
        let picked = select_blocks_by_budget(&text, 2_000, Some("wumpus"), 0);
        assert!(picked.omitted > 0, "the page is far over budget");
        assert_eq!(picked.query_hit, Some(false), "no unit matched");
        assert!(picked.text.starts_with("## Section 0"), "opening kept");
        // Units are heading sections, so later pages start at real headings.
        let next = picked.next_offset.expect("pages continue");
        let page = select_blocks_by_budget(&text, 2_000, Some("wumpus"), next);
        assert!(
            page.text.contains("## Section"),
            "a resumed page still shows sections"
        );
    }

    /// The KI-016 budget starvation: first+last larger than the whole budget
    /// must not starve the middle any more — units are capped, ends included.
    #[test]
    fn huge_end_blocks_no_longer_starve_the_middle() {
        // Two ~10K ends and 40 small middles: the old code returned ends only.
        let giant_head = format!("head\n{}", "x".repeat(10_000));
        let giant_tail = format!("{}\ntail", "y".repeat(10_000));
        let mut parts = vec![giant_head];
        parts.extend((0..40).map(|i| format!("middle {i} content")));
        parts.push(giant_tail);
        let text = parts.join("\n\n");
        let picked = select_blocks_by_budget(&text, 4_000, Some("middle 17"), 0);
        assert!(
            picked.text.contains("middle 17"),
            "the queried middle survives: {}",
            picked.omitted
        );
        // The assembled text stays within the budget plus marker slack.
        assert!(
            picked.text.chars().count() < 4_000 + picked.text.lines().count() * 40,
            "assembled text approximates the budget"
        );
    }

    /// An offset past the end is reported, not an empty success.
    #[test]
    fn offset_past_the_end_is_reported() {
        let picked = select_blocks_by_budget("one\n\ntwo\n\nthree", 10_000, None, 99);
        assert!(picked.text.contains("past the end"));
        assert_eq!(picked.next_offset, None);
        assert!(picked.omitted == 0);
    }

    // -- KI-013 decode chain --------------------------------------------------

    #[test]
    fn decode_prefers_the_content_type_charset() {
        let (gbk, _, _) = encoding_rs::GBK.encode("中文正文内容，包含常用标点。");
        let decoded = super::decode_body(&gbk, "text/html; charset=GBK");
        assert_eq!(decoded, "中文正文内容，包含常用标点。");
    }

    #[test]
    fn decode_follows_a_meta_charset_when_the_header_is_silent() {
        let (gbk, _, _) = encoding_rs::GBK.encode("中文正文内容");
        let mut page = b"<html><head><meta charset=\"gbk\"></head><body>".to_vec();
        page.extend_from_slice(&gbk);
        page.extend_from_slice(b"</body></html>");
        let decoded = super::decode_body(&page, "text/html");
        assert!(decoded.contains("中文正文内容"), "{decoded}");
    }

    #[test]
    fn decode_honours_a_bom_over_everything_later() {
        // UTF-16LE BOM + "中文" (2D 4E 87 65), hand-built so no encoder
        // surprises us with its own BOM.
        let bytes = [0xFF, 0xFE, 0x2D, 0x4E, 0x87, 0x65];
        let decoded = super::decode_body(&bytes, "");
        assert_eq!(decoded, "中文");
    }

    #[test]
    fn decode_keeps_valid_utf8_byte_for_byte() {
        let text = "plain utf-8 ✓ 中文";
        let decoded = super::decode_body(text.as_bytes(), "application/json");
        assert_eq!(decoded, text);
    }

    #[test]
    fn decode_sniffs_undclared_legacy_encodings() {
        // GBK bytes with no header, no meta, no BOM: the sniff recovers them
        // instead of lossy-collapsing to replacement characters.
        let (gbk, _, _) = encoding_rs::GBK.encode("中文测试输出内容，包含常用标点符号。");
        let decoded = super::decode_body(&gbk, "application/octet-stream");
        assert_eq!(decoded, "中文测试输出内容，包含常用标点符号。");
    }

    // -- KI-010 body sanity ---------------------------------------------------

    #[test]
    fn sanity_names_a_bot_challenge_on_a_short_body() {
        let raw = String::from("<html><body>Checking your browser before accessing</body></html>");
        let verdict = super::body_sanity("text/html", &raw, "Checking your browser", true);
        assert!(
            verdict
                .as_deref()
                .is_some_and(|v| v.contains("bot-challenge")),
            "{verdict:?}"
        );
    }

    #[test]
    fn sanity_names_a_login_wall() {
        let raw = String::from("<html><body>专栏文章，登录后查看全文</body></html>");
        let verdict = super::body_sanity("text/html", &raw, "专栏文章，登录后查看全文", true);
        assert!(
            verdict.as_deref().is_some_and(|v| v.contains("login wall")),
            "{verdict:?}"
        );
    }

    #[test]
    fn sanity_names_a_js_empty_shell() {
        let raw = String::from("<html><head><title>app</title></head><body><div id=root></div><script src=app.js></script></body></html>");
        let verdict = super::body_sanity("text/html", &raw, "", true);
        assert!(
            verdict.as_deref().is_some_and(|v| v.contains("empty body")),
            "{verdict:?}"
        );
    }

    #[test]
    fn sanity_names_binary_bodies() {
        let verdict = super::body_sanity("image/png", "raw bytes here", "raw bytes here", false);
        assert!(
            verdict.as_deref().is_some_and(|v| v.contains("image/png")),
            "{verdict:?}"
        );
        let verdict = super::body_sanity("application/pdf", "%PDF-1.7", "%PDF-1.7", false);
        assert!(
            verdict.as_deref().is_some_and(|v| v.contains("pdf")),
            "{verdict:?}"
        );
        let verdict = super::body_sanity("text/html", "a\0b", "a b", true);
        assert!(
            verdict.as_deref().is_some_and(|v| v.contains("NUL")),
            "{verdict:?}"
        );
    }

    #[test]
    fn sanity_names_an_undecodable_body() {
        // 10% replacement characters crosses the 5% line.
        let mut raw = String::new();
        for i in 0..100 {
            raw.push(if i % 10 == 0 { '\u{FFFD}' } else { 'a' });
        }
        let verdict = super::body_sanity("text/plain", &raw, &raw, false);
        assert!(
            verdict
                .as_deref()
                .is_some_and(|v| v.contains("undecodable")),
            "{verdict:?}"
        );
    }

    /// A long page mentioning 登录 / 验证 wording must NOT be misjudged: the
    /// short-body gate exists exactly for that.
    #[test]
    fn sanity_spares_a_long_page_that_mentions_login_words() {
        let paragraph = "本文介绍登录与验证码的最佳实践，正文很长。";
        let extracted = paragraph.repeat(200);
        let raw = format!("<html><body>{}</body></html>", extracted);
        let verdict = super::body_sanity("text/html", &raw, &extracted, true);
        assert_eq!(verdict, None);
    }

    /// A readable page stays unmarked, so the cache keeps taking it.
    #[test]
    fn sanity_passes_a_readable_page() {
        let extracted = "solid readable content. ".repeat(40);
        let raw = format!("<html><body>{extracted}</body></html>");
        let verdict = super::body_sanity("text/html; charset=utf-8", &raw, &extracted, true);
        assert_eq!(verdict, None);
    }

    // §28 P1: politeness guards.

    #[test]
    fn robots_patterns_match_literals_wildcards_and_anchors() {
        use super::robots_pattern_matches;
        assert!(robots_pattern_matches("/admin", "/admin"));
        assert!(robots_pattern_matches("/admin", "/admin/settings"));
        // robots.txt literals are PREFIX matches by spec: /admin also covers
        // /administration — that is the standard, not a bug.
        assert!(robots_pattern_matches("/admin", "/administration"));
        assert!(!robots_pattern_matches("/admin/", "/admin"));
        assert!(robots_pattern_matches("/*.pdf", "/papers/report.pdf"));
        assert!(!robots_pattern_matches("/*.pdf", "/papers/report.html"));
        assert!(robots_pattern_matches("/private$", "/private"));
        assert!(!robots_pattern_matches("/private$", "/private/x"));
        assert!(robots_pattern_matches("/a*end", "/a_middle_end"));
    }

    #[test]
    fn longest_rule_wins_and_allow_breaks_ties() {
        use super::{parse_robots, robots_path_allowed};
        let rules = parse_robots("User-agent: *\nDisallow: /admin\nAllow: /admin/public\n");
        assert!(!robots_path_allowed(&rules, "/admin/keys"));
        assert!(robots_path_allowed(&rules, "/admin/public/data"));
        // Tie on length: Allow wins.
        let tie = parse_robots("User-agent: *\nDisallow: /x\nAllow: /x\n");
        assert!(robots_path_allowed(&tie, "/x/y"));
        // No matching rule at all: allowed.
        assert!(robots_path_allowed(&rules, "/open"));
    }

    #[test]
    fn robots_group_selection_prefers_named_agent_and_merges_delays() {
        use super::parse_robots;
        use std::time::Duration;
        let text = "User-agent: Googlebot\nDisallow: /\n\n\
                    User-agent: Chrome\nCrawl-delay: 2\nAllow: /\n\n\
                    User-agent: *\nDisallow: /secret\nCrawl-delay: 5\n";
        // A Chrome group exists: it governs, the `*` rules do not apply.
        let rules = parse_robots(text);
        assert!(rules.disallow.is_empty(), "no * group rules leak in");
        assert_eq!(rules.crawl_delay, Some(Duration::from_secs(2)));
        // Without a Chrome group, the `*` group applies.
        let star = parse_robots("User-agent: *\nDisallow: /secret\n");
        assert!(star.disallow.iter().any(|p| p == "/secret"));
        // Consecutive UA lines share one group; rules end it.
        let shared = parse_robots("User-agent: Chrome\nUser-agent: chromehead\nDisallow: /x\n");
        assert_eq!(shared.disallow, vec!["/x".to_string()]);
        // An empty Disallow line adds no rule; the real rule survives.
        let empty = parse_robots("User-agent: *\nDisallow:\nDisallow: /\n");
        assert_eq!(empty.disallow, vec!["/".to_string()]);
    }

    #[test]
    fn retry_plan_honors_statuses_cap_and_retry_after() {
        use super::{retry_plan, FETCH_MAX_RETRIES};
        use std::time::Duration;
        assert!(retry_plan(429, 0, None).is_some());
        assert!(retry_plan(503, 0, None).is_some());
        assert!(retry_plan(403, 0, None).is_none(), "403 never retried");
        assert!(retry_plan(500, 0, None).is_none(), "500 not in the set");
        assert!(
            retry_plan(429, FETCH_MAX_RETRIES, None).is_none(),
            "budget exhausted"
        );
        // Retry-After within the cap is honored verbatim.
        assert_eq!(retry_plan(429, 0, Some(3)), Some(Duration::from_secs(3)));
        // Beyond the cap: no retry, report honestly.
        assert!(retry_plan(429, 0, Some(600)).is_none());
    }

    #[test]
    fn cache_ttl_tiers_split_serp_docs_and_default() {
        use super::cache_ttl_secs;
        let serp = reqwest::Url::parse("https://duckduckgo.com/html/?q=rust").unwrap();
        assert_eq!(cache_ttl_secs(&serp, "text/html"), 30 * 60);
        let api = reqwest::Url::parse("https://api.github.com/repos/x/y").unwrap();
        assert_eq!(cache_ttl_secs(&api, "application/json"), 7 * 24 * 60 * 60);
        let docs = reqwest::Url::parse("https://example.com/docs/guide").unwrap();
        assert_eq!(cache_ttl_secs(&docs, "text/html"), 7 * 24 * 60 * 60);
        let plain = reqwest::Url::parse("https://example.com/blog/post").unwrap();
        assert_eq!(cache_ttl_secs(&plain, "text/html"), 6 * 60 * 60);
    }

    #[test]
    fn cache_round_trips_and_expires_by_ttl() {
        use super::{cache_key, load_cached_fetch, store_cached_fetch, CachedFetch};
        let dir = env::temp_dir().join(format!("hf_webcache_{}", std::process::id()));
        let entry = CachedFetch {
            url: "https://example.com/guide".to_string(),
            raw: false,
            fetched_at: 1_000,
            status: 200,
            content_type: "text/html".to_string(),
            title: Some("Guide".to_string()),
            over_cap: false,
            text: "# Guide\nbody".to_string(),
        };
        let key = cache_key(entry.url.as_str(), false);
        store_cached_fetch(&dir, &key, &entry);
        // Fresh within TTL: loads back intact.
        assert!(load_cached_fetch(&dir, &key).is_some());
        // Key depends on the raw flag.
        assert_ne!(
            cache_key(entry.url.as_str(), false),
            cache_key(entry.url.as_str(), true)
        );
        // Empty text is never stored (§28: 空结果不缓存).
        store_cached_fetch(
            &dir,
            "empty-key",
            &CachedFetch {
                text: String::new(),
                url: entry.url.clone(),
                raw: false,
                fetched_at: 1_000,
                status: 200,
                content_type: String::new(),
                title: None,
                over_cap: false,
            },
        );
        assert!(load_cached_fetch(&dir, "empty-key").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn web_clients_ignore_an_implicit_env_proxy_in_direct_mode() {
        // Both web tools build through blocking_client(). With an explicit
        // direct decision, reqwest must not resurrect HTTP_PROXY on its own.
        use std::net::TcpListener;
        use std::sync::Mutex;

        static ENV_LOCK: Mutex<()> = Mutex::new(());
        let _guard = ENV_LOCK.lock().unwrap_or_else(|error| error.into_inner());

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind fake proxy");
        listener
            .set_nonblocking(true)
            .expect("nonblocking listener");
        let port = listener.local_addr().expect("fake proxy addr").port();
        env::set_var("HTTP_PROXY", format!("http://127.0.0.1:{port}"));
        hfproxy::init_global(Some(&hfproxy::ProxyConfig {
            mode: Some("direct".to_string()),
            address: None,
            rules: None,
            no_proxy: None,
        }));

        let client = blocking_client().expect("client builds");
        let _ = client.get("http://127.0.0.1:1/").send();
        // The search engines go through the same builder on a tighter clock.
        let search = search_client().expect("search client builds");
        let _ = search.get("http://127.0.0.1:1/").send();

        env::remove_var("HTTP_PROXY");
        assert!(
            listener.accept().is_err(),
            "direct mode leaked the implicit env proxy to a web client"
        );
    }

    #[test]
    fn blocks_internal_addresses() {
        for ip in [
            "127.0.0.1",
            "10.0.0.5",
            "192.168.1.1",
            "172.16.0.1",
            "169.254.169.254",
            "0.0.0.0",
            "::1",
            "fc00::1",
            "::ffff:127.0.0.1",
        ] {
            let ip: IpAddr = ip.parse().expect("literal ip");
            assert!(is_blocked_ip(ip), "{ip} should be blocked");
        }
        for ip in ["93.184.216.34", "2606:2800:220:1:248:1893:25c8:1946"] {
            let ip: IpAddr = ip.parse().expect("public ip");
            assert!(!is_blocked_ip(ip), "{ip} should be allowed");
        }
    }

    /// KI-009: a seed-listed site is refused before any request is spent, with
    /// the next step in the message. This test needs no network: the refusal
    /// happens before the client is even built.
    #[test]
    fn a_blocked_site_is_refused_before_anything_is_sent() {
        let input = WebFetchInput {
            url: String::from("https://www.zhihu.com/question/1"),
            raw: None,
            query: None,
            refresh: None,
            offset: None,
        };
        let error = web_fetch(&input).expect_err("a blocked site cannot be fetched");
        assert!(
            matches!(error, WebError::BlockedHost(ref message) if message.contains("blocked-site list") && message.contains("zhihu.com") && message.contains("another site")),
            "{error}"
        );
        // A subdomain of a blocked entry hits the same wall.
        let input = WebFetchInput {
            url: String::from("https://zhuanlan.zhihu.com/p/2"),
            raw: None,
            query: None,
            refresh: None,
            offset: None,
        };
        assert!(web_fetch(&input).is_err());
    }

    #[test]
    fn rejects_private_and_bad_scheme() {
        let scheme = reqwest::Url::parse("ftp://example.com").expect("parse");
        assert!(ensure_public(&scheme).is_err());
        let loopback = reqwest::Url::parse("http://127.0.0.1/secret").expect("parse");
        assert!(ensure_public(&loopback).is_err());
        let meta = reqwest::Url::parse("http://169.254.169.254/latest/meta-data").expect("parse");
        assert!(ensure_public(&meta).is_err());
        let named = reqwest::Url::parse("http://localhost/").expect("parse");
        assert!(ensure_public(&named).is_err());
    }

    #[test]
    fn rejects_internal_host_suffixes_and_unresolved_hosts() {
        // `.localhost` and friends are rejected on the literal host string, before
        // any DNS lookup, so these assertions never touch the network.
        for host in [
            "http://sub.localhost/",
            "http://printer.internal/",
            "http://nas.local/",
        ] {
            let url = reqwest::Url::parse(host).expect("parse");
            assert!(ensure_public(&url).is_err(), "{host} should be blocked");
        }
        // `.invalid` is guaranteed by RFC 2606 to never resolve; reaching this
        // line exercises the `BlockedHost (unresolved)` branch.
        let unresolved =
            reqwest::Url::parse("http://heartflow-does-not-exist.invalid/").expect("parse");
        assert!(ensure_public(&unresolved).is_err());
    }

    #[test]
    fn strips_markup_and_decodes_entities() {
        let html = "<html><head><title>T</title></head><body><script>alert(1)</script><style>p{}</style><p>Hello &amp; welcome&#33;</p><div>  spaced   out </div></body></html>";
        let text = html_to_text(html);
        assert!(text.contains("Hello & welcome!"));
        assert!(text.contains("spaced out"));
        assert!(!text.contains("alert"));
        assert!(!text.contains("p{}"));
        assert!(!text.contains('<'));
    }

    #[test]
    fn inline_tags_do_not_split_words() {
        // Search engines emphasize the matched terms inside a title.
        assert_eq!(
            html_to_text("正则<strong>表达式</strong> – 语法"),
            "正则表达式 – 语法"
        );
        assert_eq!(
            html_to_text("<b>Rust</b> Programming <em>Language</em>"),
            "Rust Programming Language"
        );
        assert_eq!(html_to_text("<a href=\"x\">doc</a>.rust"), "doc.rust");
        // Block tags and line breaks still separate words.
        assert_eq!(
            html_to_text("<p>one</p><p>two</p><div>three</div>a<br>b"),
            "one two three a b"
        );
    }

    #[test]
    fn extracts_title() {
        let html = "<html><head><title> My Page &amp; More </title></head><body>x</body></html>";
        assert_eq!(extract_title(html).as_deref(), Some("My Page & More"));
    }

    #[test]
    fn entity_and_whitespace_helpers() {
        assert_eq!(decode_entity("amp"), "&");
        assert_eq!(decode_entity("#65"), "A");
        assert_eq!(decode_entity("#x41"), "A");
        assert_eq!(decode_entity("unknown"), "&unknown;");
        assert_eq!(collapse_whitespace("  a \n b\tc  "), "a b c");
        // Typographic entities search engines put in snippets.
        assert_eq!(decode_entity("ensp"), " ");
        assert_eq!(decode_entity("hellip"), "…");
        assert_eq!(html_to_text("<p>a&ensp;&#0183;&ensp;b</p>"), "a · b");
    }

    #[test]
    fn entity_scan_never_splits_a_multibyte_character() {
        // A bare `&` followed by CJK text used to cut the 12-byte scan window
        // mid-character and panic on the slice.
        assert_eq!(
            html_to_text("<p>&中文中文中文中文</p>"),
            "&中文中文中文中文"
        );
        assert_eq!(decode_html_text("&中文中文中文中文"), "&中文中文中文中文");
        assert_eq!(decode_html_text("&amp;中文"), "&中文");
    }

    #[test]
    fn parses_set_cookie_with_attributes() {
        let (name, domain, cookie) =
            parse_set_cookie("session=abc123; Path=/; Domain=.Example.com; Secure", 0)
                .expect("valid cookie");
        assert_eq!(name, "session");
        assert_eq!(cookie.value, "abc123");
        assert_eq!(domain.as_deref(), Some(".Example.com"));
        assert!(cookie.secure, "Secure flag captured");
        assert_eq!(cookie.path.as_deref(), Some("/"));
        assert!(parse_set_cookie("=novalue; Path=/", 0).is_none());
    }

    #[test]
    fn max_age_folds_to_absolute_expiry() {
        let (_, _, cookie) = parse_set_cookie("a=1; Max-Age=60", 1_000).expect("valid");
        assert_eq!(cookie.expires, Some(1_060));
        let (_, _, session) = parse_set_cookie("b=2", 1_000).expect("valid");
        assert!(session.expires.is_none(), "no Max-Age is a session cookie");
    }

    #[test]
    fn cookie_scope_matches_subdomains_only() {
        assert!(host_matches("example.com", "example.com"));
        assert!(host_matches("example.com", "www.example.com"));
        assert!(!host_matches("example.com", "evilexample.com"));
    }

    #[test]
    fn path_matches_slash_boundary() {
        assert!(path_matches("/foo", "/foo"));
        assert!(path_matches("/foo", "/foo/bar"));
        assert!(path_matches("/foo/", "/foo/bar"));
        assert!(!path_matches("/foo", "/foobar"));
        assert!(path_matches("/", "/anything"));
    }

    #[test]
    fn jar_scopes_cookies_and_blocks_leaks() {
        let mut jar = CookieJar::new();
        store_set_cookies(
            &mut jar,
            &[
                "sid=1; Domain=example.com".to_string(),
                "t=2".to_string(), // no Domain -> scoped to the response host
            ],
            "www.example.com",
            0,
        );
        assert_eq!(
            jar.get("example.com")
                .and_then(|c| c.get("sid"))
                .map(|cookie| cookie.value.as_str()),
            Some("1")
        );
        assert_eq!(
            jar.get("www.example.com")
                .and_then(|c| c.get("t"))
                .map(|cookie| cookie.value.as_str()),
            Some("2")
        );
        let header = build_cookie_header(&jar, "shop.example.com", "/", true, 0).expect("header");
        assert!(header.contains("sid=1"));
        assert!(
            !header.contains("t=2"),
            "host-specific cookie must not leak to a sibling subdomain"
        );
    }

    #[test]
    fn secure_cookie_withheld_over_plain_http() {
        let mut jar = CookieJar::new();
        store_set_cookies(&mut jar, &["tok=s; Secure".to_string()], "example.com", 0);
        assert_eq!(
            build_cookie_header(&jar, "example.com", "/", false, 0),
            None,
            "a Secure cookie must not replay over http"
        );
        let header = build_cookie_header(&jar, "example.com", "/", true, 0).expect("https header");
        assert!(header.contains("tok=s"));
    }

    #[test]
    fn expired_cookie_is_dropped_on_replay() {
        let mut jar = CookieJar::new();
        store_set_cookies(
            &mut jar,
            &["a=1; Max-Age=60".to_string()],
            "example.com",
            1_000,
        );
        assert!(build_cookie_header(&jar, "example.com", "/", true, 1_030)
            .expect("still fresh")
            .contains("a=1"));
        assert_eq!(
            build_cookie_header(&jar, "example.com", "/", true, 1_060),
            None,
            "a cookie at or past its expiry is not replayed"
        );
    }

    #[test]
    fn path_attribute_gates_replay() {
        let mut jar = CookieJar::new();
        store_set_cookies(&mut jar, &["p=1; Path=/api".to_string()], "example.com", 0);
        assert!(build_cookie_header(&jar, "example.com", "/api", true, 0)
            .expect("/api")
            .contains("p=1"));
        assert!(build_cookie_header(&jar, "example.com", "/api/v1", true, 0)
            .expect("/api/v1")
            .contains("p=1"));
        assert_eq!(
            build_cookie_header(&jar, "example.com", "/apifoo", true, 0),
            None,
            "/api must not match /apifoo"
        );
        assert_eq!(build_cookie_header(&jar, "example.com", "/", true, 0), None);
    }

    #[test]
    fn legacy_bare_string_cookie_upgrades_on_load() {
        // A jar written before attributes existed stored bare string values; it
        // must still deserialize, upgrading each entry to a session cookie.
        let legacy = r#"{"example.com":{"sid":"old"}}"#;
        let jar: CookieJar = serde_json::from_str(legacy).expect("legacy jar parses");
        let cookie = jar
            .get("example.com")
            .and_then(|c| c.get("sid"))
            .expect("sid");
        assert_eq!(cookie.value, "old");
        assert!(!cookie.secure);
        assert!(cookie.expires.is_none());
        assert!(cookie.path.is_none());
    }

    #[test]
    fn cookie_jar_persists_to_disk() {
        let path = std::env::temp_dir().join(format!("hf-cookies-{}.json", std::process::id()));
        let mut jar = CookieJar::new();
        store_set_cookies(
            &mut jar,
            &["sid=1; Domain=example.com".to_string()],
            "example.com",
            0,
        );
        save_cookie_jar(&path, &jar).expect("jar should save");
        assert_eq!(load_cookie_jar(&path), jar);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn cookie_jar_save_reports_an_unwritable_path() {
        // A directory where the jar file should be: creating the file fails, and
        // the failure must reach the caller rather than being dropped.
        let dir = std::env::temp_dir().join(format!("hf-jar-dir-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create dir");
        let error = save_cookie_jar(&dir, &CookieJar::new()).expect_err("writing a dir must fail");
        assert!(
            !error.to_string().is_empty(),
            "the error carries the OS reason"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn markdown_preserves_structure_not_one_line() {
        let html = "<h1>Title</h1><p>Para one.</p><ul><li>alpha</li><li>beta</li></ul>\
            <p>See <a href=\"https://x.example/p\">the docs &amp; ref</a> for more.</p>\
            <pre>let x = 1;</pre><script>evil()</script>";
        let md = html_to_markdown(html);
        assert!(md.contains("# Title"), "heading marker: {md:?}");
        assert!(md.contains("Para one."), "paragraph text");
        assert!(
            md.contains("- alpha") && md.contains("- beta"),
            "list items"
        );
        assert!(
            md.contains("[the docs & ref](https://x.example/p)"),
            "link kept as text+url: {md:?}"
        );
        assert!(
            md.contains("```") && md.contains("let x = 1;"),
            "code fence"
        );
        assert!(!md.contains("evil"), "script dropped");
        assert!(!md.contains('<'), "no raw tags survive: {md:?}");
        // The point of the change: the body is multi-line, not one collapsed blob.
        assert!(md.lines().count() >= 5, "structured into lines: {md:?}");
    }

    #[test]
    fn markdown_decodes_entities_and_keeps_cjk() {
        let md = html_to_markdown("<p>\u{4f60}\u{597d} &amp; world &lt;3</p>");
        assert!(
            md.contains("\u{4f60}\u{597d} & world <3"),
            "cjk+entities: {md:?}"
        );
    }

    #[test]
    fn markdown_drops_head_and_whitespace_runs() {
        let md = html_to_markdown(
            "<head><title>T</title><meta x=1></head><body><div>  a   b  </div></body>",
        );
        assert!(!md.contains('T'), "head dropped: {md:?}");
        assert_eq!(md.trim(), "a b", "inner run collapsed to one space");
    }

    #[test]
    fn attr_reads_quoted_and_unquoted_values() {
        assert_eq!(
            attr(r#"a href="https://e.com/x?a=1&amp;b=2" class="r""#, "href").as_deref(),
            Some("https://e.com/x?a=1&b=2")
        );
        assert_eq!(
            attr(r"a href=https://e.com/x title=y", "href").as_deref(),
            Some("https://e.com/x")
        );
        assert_eq!(attr("a rel=\"n\"", "href"), None, "missing attr");
        assert_eq!(
            attr("a hrefx=\"y\"", "href"),
            None,
            "href must be followed by ="
        );
    }

    #[test]
    fn ddg_redirect_unwraps_real_url() {
        let encoded = "//duckduckgo.com/l/?uddg=https%3A%2F%2Fexample.com%2Fdoc&rut=abc";
        assert_eq!(decode_ddg_redirect(encoded), "https://example.com/doc");
        assert_eq!(decode_ddg_redirect("https://e.com/p"), "https://e.com/p");
        assert_eq!(decode_ddg_redirect("/ads/ban.gif"), "", "non-http dropped");
    }

    #[test]
    fn parse_duckduckgo_extracts_ranked_hits() {
        let serp = r#"<div class="result">
            <a rel="nofollow" class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Frust-lang.org%2Fbook">The Rust Programming Language</a>
            <a class="result__snippet" href="...">A long &amp; detailed <b>book</b> about Rust.</a>
        </div>
        <div class="result">
            <a class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fdoc.rust-lang.org%2Fstd">std - Rust</a>
            <a class="result__snippet" href="...">Standard library docs.</a>
        </div>"#;
        let hits = parse_duckduckgo(serp);
        assert_eq!(hits.len(), 2, "two results");
        assert_eq!(hits[0].url, "https://rust-lang.org/book");
        assert_eq!(hits[0].title, "The Rust Programming Language");
        assert_eq!(hits[0].snippet, "A long & detailed book about Rust.");
        assert_eq!(hits[1].url, "https://doc.rust-lang.org/std");
        assert_eq!(
            parse_duckduckgo("<p>no results here</p>").len(),
            0,
            "empty SERP"
        );
    }
}

#[cfg(test)]
mod readability_tests {
    use super::{collapse_link_runs, html_to_markdown, link_dominant, strip_md_links};

    #[test]
    fn page_chrome_containers_drop_and_article_body_survives() {
        let html = concat!(
            "<html><body>",
            "<nav><a href=\"https://x/home\">Home</a> <a href=\"https://x/docs\">Docs</a></nav>",
            "<header><h1>Site Banner</h1><p>promo text</p></header>",
            "<article><h2>Real Title</h2><p>The actual article body talks about ownership.</p>",
            "<p>Second paragraph with <a href=\"https://rust-lang.org\">a real link</a> inline.</p></article>",
            "<footer>© 2026 <a href=\"https://x/about\">About</a></footer>",
            "</body></html>"
        );
        let md = html_to_markdown(html);
        assert!(md.contains("Real Title"), "article heading survives");
        assert!(md.contains("actual article body"), "article prose survives");
        assert!(
            md.contains("[a real link](https://rust-lang.org)"),
            "inline prose link survives"
        );
        assert!(!md.contains("Site Banner"), "header dropped");
        assert!(!md.contains("Home"), "nav dropped");
        assert!(!md.contains("promo"), "header prose dropped");
        assert!(!md.contains("About"), "footer dropped");
        assert!(!md.contains("© 2026"), "footer text dropped");
    }

    #[test]
    fn forms_and_iframes_drop_whole() {
        let html = concat!(
            "<body><form><label>Search</label><input placeholder=\"query\"></form>",
            "<iframe src=\"https://ads.example\"></iframe>",
            "<p>Body after widgets.</p></body>"
        );
        let md = html_to_markdown(html);
        assert!(md.contains("Body after widgets"));
        assert!(!md.contains("Search"));
        assert!(!md.contains("ads.example"));
    }

    #[test]
    fn link_runs_collapse_but_prose_links_do_not() {
        // Six link-only lines collapse to one marker.
        let rail = "[Home](https://x/)\n[Docs](https://x/d)\n[Blog](https://x/b)\n[About](https://x/a)\n[Careers](https://x/c)\n[Contact](https://x/t)\n";
        let collapsed = collapse_link_runs(rail);
        assert_eq!(collapsed, "[collapsed 6 boilerplate links]\n");
        // Three lines stay (under the threshold).
        let short = "[A](https://a)\n[B](https://b)\n[C](https://c)\n";
        assert_eq!(collapse_link_runs(short), short);
        // Prose sentences carrying a link are never link-dominant.
        let prose = "Read the [ownership chapter](https://doc.rust-lang.org/book/ch04-01-what-is-ownership.html) for the full rules, it is worth it.\n";
        assert_eq!(collapse_link_runs(prose), prose);
    }

    #[test]
    fn strip_md_links_measures_residue_and_keeps_text() {
        assert_eq!(strip_md_links("[text](https://u)"), "text");
        assert_eq!(
            strip_md_links("see [a](https://a) and [b](https://b)"),
            "see a and b"
        );
        // Unclosed bracket passes through untouched.
        assert_eq!(strip_md_links("array[0] value"), "array[0] value");
        assert!(link_dominant("[x](https://x)"));
        assert!(link_dominant("[Careers](https://x/c)"));
        assert!(!link_dominant("see [docs](https://d) for the full guide"));
        assert!(!link_dominant("plain text no links"));
    }
}
