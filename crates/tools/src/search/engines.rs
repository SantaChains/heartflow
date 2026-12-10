//! Search backends. An engine is one blocking request plus a pure parser, so
//! everything but the request is unit-tested offline.

use std::env;
use std::io::Read;

use reqwest::blocking::Client;
use reqwest::Url;
use serde::Deserialize;

use super::{EngineFailure, SearchEngine};
use crate::web::{
    self, attr, collapse_whitespace, ensure_public, html_to_text, WebSearchHit, MAX_RESPONSE_BYTES,
};

/// Engines named by `HEARTFLOW_SEARCH_ENGINES` when it is unset or blank.
/// DuckDuckGo is unreachable from some networks without a proxy and Bing is
/// reachable there, so the pair keeps search working where either alone would
/// not.
const DEFAULT_SPEC: &str = "ddg,bing";
const ENGINE_ENV: &str = "HEARTFLOW_SEARCH_ENGINES";

/// Engines named by `HEARTFLOW_SEARCH_ENGINES`, plus one problem for every
/// entry that could not be used.
pub(crate) fn configured() -> (Vec<Box<dyn SearchEngine>>, Vec<String>) {
    resolve(&env::var(ENGINE_ENV).unwrap_or_default())
}

/// Interpret an engine list. A list naming nothing (` , `) means the default
/// pair, and one with no usable entry falls back to it rather than leaving
/// `web_search` with nothing to ask.
fn resolve(spec: &str) -> (Vec<Box<dyn SearchEngine>>, Vec<String>) {
    if spec.split(',').all(|entry| entry.trim().is_empty()) {
        return from_spec(DEFAULT_SPEC);
    }
    let (mut engines, mut problems) = from_spec(spec);
    if engines.is_empty() {
        problems.push(format!(
            "{ENGINE_ENV} names no usable engine; using the default {DEFAULT_SPEC}"
        ));
        let (fallback, _) = from_spec(DEFAULT_SPEC);
        engines = fallback;
    }
    (engines, problems)
}

/// Parse a comma-separated engine list. Unusable entries are reported rather
/// than dropped in silence, and an engine named twice is asked once.
pub(crate) fn from_spec(spec: &str) -> (Vec<Box<dyn SearchEngine>>, Vec<String>) {
    let mut engines: Vec<Box<dyn SearchEngine>> = Vec::new();
    let mut problems = Vec::new();
    for entry in spec.split(',') {
        let entry = entry.trim();
        if entry.is_empty() {
            continue;
        }
        match build(entry) {
            Ok(engine) => {
                if engines.iter().any(|known| known.id() == engine.id()) {
                    continue;
                }
                engines.push(engine);
            }
            Err(problem) => problems.push(format!("{ENGINE_ENV}: {problem}")),
        }
    }
    (engines, problems)
}

fn build(entry: &str) -> Result<Box<dyn SearchEngine>, String> {
    match entry {
        "ddg" | "duckduckgo" => Ok(Box::new(DuckDuckGo)),
        "bing" => Ok(Box::new(Bing)),
        // §48: Hacker News over the official Algolia API — the adapter that
        // beat general search on a real timeline task (dated, scored, zero
        // markup to scrape). Also the freshness-friendly default companion.
        "hn" | "hackernews" => Ok(Box::new(Hn)),
        // §28 P2 site adapters: official keyless structured endpoints.
        "arxiv" => Ok(Box::new(super::sites::Arxiv)),
        "github" => Ok(Box::new(super::sites::Github)),
        "crossref" => Ok(Box::new(super::sites::Crossref)),
        "wayback" => Ok(Box::new(super::sites::Wayback)),
        _ => entry.strip_prefix("wikipedia:").map_or_else(
            || {
                entry.strip_prefix("searxng:").map_or_else(
                    || Err(format!("unknown engine '{entry}'")),
                    |instance| {
                        Searxng::new(instance)
                            .map(|engine| Box::new(engine) as Box<dyn SearchEngine>)
                    },
                )
            },
            |lang| Ok(Box::new(super::sites::Wikipedia::new(lang)) as Box<dyn SearchEngine>),
        ),
    }
}

/// A page an engine returned successfully.
pub(crate) struct Page {
    status: u16,
    pub(crate) body: String,
    /// Where redirects ended.
    final_url: Url,
}

/// GET `url` and read at most [`MAX_RESPONSE_BYTES`]. `on_status` turns a
/// non-success status into the failure that fits the engine.
fn get(
    client: &Client,
    url: Url,
    on_status: impl FnOnce(u16) -> EngineFailure,
) -> Result<Page, EngineFailure> {
    get_with(client, url, &[], on_status)
}

/// [`get`] with extra request headers.
fn get_with(
    client: &Client,
    url: Url,
    headers: &[(&str, &str)],
    on_status: impl FnOnce(u16) -> EngineFailure,
) -> Result<Page, EngineFailure> {
    let mut request = client.get(url);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let response = request.send().map_err(transport)?;
    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(on_status(status));
    }
    let final_url = response.url().clone();
    let mut bytes = Vec::new();
    response
        .take(MAX_RESPONSE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| EngineFailure::Transport(format!("read failed: {error}")))?;
    bytes.truncate(usize::try_from(MAX_RESPONSE_BYTES).unwrap_or(usize::MAX));
    Ok(Page {
        status,
        body: String::from_utf8_lossy(&bytes).into_owned(),
        final_url,
    })
}

/// 403 and 429 mean the upstream is refusing this client; the rest are
/// ordinary failures.
fn status_failure(status: u16) -> EngineFailure {
    match status {
        403 | 429 => EngineFailure::Throttled(status),
        other => EngineFailure::Status(other),
    }
}

/// Summarize a transport failure without the URL: the endpoint is already
/// known, and the reason is what a note needs.
fn transport(error: reqwest::Error) -> EngineFailure {
    if error.is_timeout() {
        return EngineFailure::Transport("timed out".to_string());
    }
    if error.is_connect() {
        return EngineFailure::Transport("connection failed".to_string());
    }
    EngineFailure::Transport(error.without_url().to_string())
}

fn refused(error: web::WebError) -> EngineFailure {
    EngineFailure::Transport(format!("endpoint refused: {error}"))
}

/// Parse a built-in endpoint and put the query in its `q` parameter, encoded.
fn builtin(raw: &str, query: &str) -> Result<Url, EngineFailure> {
    let mut endpoint = Url::parse(raw)
        .map_err(|_| EngineFailure::NotResultsPage("built-in endpoint does not parse"))?;
    endpoint.query_pairs_mut().append_pair("q", query);
    Ok(endpoint)
}

/// Shared path of the two hosted engines: guard the endpoint the way
/// `web_fetch` guards a page, fetch, then guard wherever redirects landed.
/// The §28 P2 site adapters (search/sites.rs) share it.
pub(crate) fn fetch_hosted(client: &Client, endpoint: Url) -> Result<Page, EngineFailure> {
    fetch_hosted_with(client, endpoint, &[])
}

/// [`fetch_hosted`] with extra request headers (Bing's Accept-Language).
pub(crate) fn fetch_hosted_with(
    client: &Client,
    endpoint: Url,
    headers: &[(&str, &str)],
) -> Result<Page, EngineFailure> {
    ensure_public(&endpoint).map_err(refused)?;
    let page = get_with(client, endpoint, headers, status_failure)?;
    ensure_public(&page.final_url).map_err(refused)?;
    Ok(page)
}

/// DuckDuckGo's HTML endpoint: keyless, and the only engine `web_search` had
/// before fusion.
struct DuckDuckGo;

impl SearchEngine for DuckDuckGo {
    fn id(&self) -> String {
        "ddg".to_string()
    }

    fn search(
        &self,
        client: &Client,
        query: &str,
        _count: usize,
        _freshness: Option<&str>,
    ) -> Result<Vec<WebSearchHit>, EngineFailure> {
        let page = fetch_hosted(client, builtin("https://html.duckduckgo.com/html/", query)?)?;
        parse_duckduckgo_page(page.status, &page.body)
    }
}

/// Read DuckDuckGo's reply. A bot challenge arrives as 202 with a form the
/// browser has to run; reporting it as "no results" would hide a block the
/// user can do something about.
fn parse_duckduckgo_page(status: u16, body: &str) -> Result<Vec<WebSearchHit>, EngineFailure> {
    if status == 202 || body.contains("challenge-form") || body.contains("anomaly-modal") {
        return Err(EngineFailure::NotResultsPage(
            "duckduckgo raised a bot challenge",
        ));
    }
    Ok(web::parse_duckduckgo(body))
}

/// Bing's web results: keyless, with an index of its own.
struct Bing;

impl SearchEngine for Bing {
    fn id(&self) -> String {
        "bing".to_string()
    }

    fn search(
        &self,
        client: &Client,
        query: &str,
        _count: usize,
        _freshness: Option<&str>,
    ) -> Result<Vec<WebSearchHit>, EngineFailure> {
        // §38 定案五: `count` is dropped (ignored for cookieless clients, one
        // page either way) and `adlt` pins the safe level.
        // §48 (2026-12-10 实测): Accept-Language alone did not stop the exit
        // routing — www.bing.com 302'd onto cn.bing.com and the query landed
        // in the Chinese index (site:/phrase operators ignored, official
        // English docs behind mirrors). Bing's own docs name `mkt` the
        // *primary* locale signal, so it travels with every request, chosen
        // by the query's script like Accept-Language; `setlang` reinforces
        // it. `cc` is deliberately absent — searxng's discipline: bing sends
        // junk for `cc=us/cn/ru`. Bing's HTML endpoint has no server-side
        // time filter, so freshness is ignored.
        let (language, market, setlang) = bing_locale(query);
        let endpoint = |ensearch: bool| -> Result<Url, EngineFailure> {
            let mut url = builtin("https://www.bing.com/search", query)?;
            url.query_pairs_mut().append_pair("adlt", "moderate");
            url.query_pairs_mut().append_pair("mkt", market);
            url.query_pairs_mut().append_pair("setlang", setlang);
            if ensearch {
                // cn.bing.com's own override: force international results.
                url.query_pairs_mut().append_pair("ensearch", "1");
            }
            Ok(url)
        };
        let headers = &[("Accept-Language", language)];
        let page = fetch_hosted_with(client, endpoint(false)?, headers)?;
        if !query.chars().any(is_cjk_char) && page.final_url.host_str() == Some("cn.bing.com") {
            // The exit still routed us onto the Chinese market. Retry once
            // through `ensearch=1`; if that also lands in cn, the parse below
            // speaks for itself (and the fusion guard flags off-topic).
            let retried = fetch_hosted_with(client, endpoint(true)?, headers)?;
            return parse_bing(&retried.body);
        }
        parse_bing(&page.body)
    }
}

/// Hacker News over its official keyless Algolia API
/// (`https://hn.algolia.com/api/v1/search`). Structured JSON — no markup to
/// scrape and no bot gate — and every hit carries a real date and score, so
/// "what happened recently" and "find the discussion about X" route here
/// instead of a general SERP that answers with a 2022 news story. §48.
struct Hn;

impl SearchEngine for Hn {
    fn id(&self) -> String {
        "hn".to_string()
    }

    fn search(
        &self,
        client: &Client,
        query: &str,
        count: usize,
        freshness: Option<&str>,
    ) -> Result<Vec<WebSearchHit>, EngineFailure> {
        let mut endpoint = builtin("https://hn.algolia.com/api/v1/search", query)?;
        let per_page = count.clamp(1, 50);
        endpoint
            .query_pairs_mut()
            .append_pair("tags", "story")
            .append_pair("hitsPerPage", per_page.to_string().as_str());
        if let Some(bound) = freshness {
            // Algolia's numeric filter vocabulary: created_at_i is unix
            // seconds, so the recency bound becomes a floor filter.
            let window = freshness_window_seconds(bound).unwrap_or(0);
            if window > 0 {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|elapsed| elapsed.as_secs())
                    .unwrap_or(0);
                endpoint.query_pairs_mut().append_pair(
                    "numericFilters",
                    &format!("created_at_i>{}", now.saturating_sub(window)),
                );
            }
        }
        let page = get(client, endpoint, status_failure)?;
        parse_hn(&page.body)
    }
}

/// Map a freshness word to a window in seconds. Unknown words map to nothing
/// (no filter) rather than guessing.
#[must_use]
fn freshness_window_seconds(bound: &str) -> Option<u64> {
    match bound {
        "day" => Some(24 * 3600),
        "week" => Some(7 * 24 * 3600),
        "month" => Some(30 * 24 * 3600),
        "year" => Some(365 * 24 * 3600),
        _ => None,
    }
}

/// The subset of Algolia's reply that matters here.
#[derive(Deserialize)]
struct HnReply {
    #[serde(default)]
    hits: Vec<HnHit>,
}

#[derive(Deserialize)]
struct HnHit {
    #[serde(default)]
    story_title: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    object_id: Option<String>,
    points: Option<u64>,
    #[serde(default)]
    num_comments: Option<u64>,
    #[serde(default)]
    created_at: Option<String>,
}

/// Parse Algolia's JSON reply. Ask-HN stories have no `url` — they point at
/// the item page, which `object_id` builds. The snippet front-loads the
/// metadata a general SERP never carries: the post date, the score, the
/// discussion size.
fn parse_hn(body: &str) -> Result<Vec<WebSearchHit>, EngineFailure> {
    let reply: HnReply = serde_json::from_str(body)
        .map_err(|error| EngineFailure::Transport(format!("hn reply is not JSON: {error}")))?;
    let mut hits = Vec::new();
    for hit in reply.hits {
        let title = hit
            .title
            .or(hit.story_title)
            .map(|text| collapse_whitespace(&text))
            .filter(|text| !text.is_empty());
        let Some(title) = title else {
            continue;
        };
        let url = hit
            .url
            .map(|url| url.trim().to_string())
            .filter(|url| !url.is_empty())
            .or_else(|| {
                hit.object_id
                    .clone()
                    .map(|id| format!("https://news.ycombinator.com/item?id={id}"))
            });
        let Some(url) = url else {
            continue;
        };
        let mut snippet = String::new();
        if let Some(date) = hit.created_at.as_deref() {
            // The reply is ISO-8601; the date prefix is the visible signal.
            snippet.push_str(date.get(..10).unwrap_or(date));
        }
        if let Some(points) = hit.points {
            if !snippet.is_empty() {
                snippet.push_str(" \u{b7} ");
            }
            snippet.push_str(&format!("{points} points"));
        }
        if let Some(comments) = hit.num_comments {
            snippet.push_str(&format!(" \u{b7} {comments} comments"));
        }
        hits.push(WebSearchHit {
            title,
            url,
            snippet,
            engines: Vec::new(),
            ranks: Vec::new(),
        });
    }
    Ok(hits)
}

/// Accept-Language + `mkt` + `setlang` for one query, chosen by the query's
/// script (§48): Bing's own docs name `mkt` the primary locale signal, and a
/// market mismatched to the query script is what pinned an English query to
/// the Chinese index on a CN exit.
#[must_use]
fn bing_locale(query: &str) -> (&'static str, &'static str, &'static str) {
    if query.chars().any(is_cjk_char) {
        ("zh-CN,zh;q=0.9,en;q=0.5", "zh-CN", "zh")
    } else {
        ("en-US,en;q=0.9", "en-US", "en")
    }
}

/// CJK unified ideographs plus kana and hangul — anything a zh/en split
/// should treat as Chinese-script.
fn is_cjk_char(c: char) -> bool {
    let code = c as u32;
    (0x3400..=0x4DBF).contains(&code)
        || (0x4E00..=0x9FFF).contains(&code)
        || (0x3040..=0x30FF).contains(&code)
        || (0xAC00..=0xD7AF).contains(&code)
}

/// Parse Bing's organic results: one `<li class="b_algo">` per hit, the title
/// and URL in the `<h2>` anchor inside it, the snippet in the first `<p>` after
/// it. Every hit also opens with a site-icon anchor that usually points at the
/// same URL, so the heading is the one unambiguous place to read from.
fn parse_bing(html: &str) -> Result<Vec<WebSearchHit>, EngineFailure> {
    // A SERP always carries the results container, even with nothing in it. A
    // page without it is a challenge or a markup change, not an empty answer.
    if !html.contains("id=\"b_results\"") && !html.contains("id=b_results") {
        return Err(EngineFailure::NotResultsPage(
            "bing returned a page without results markup",
        ));
    }
    let lower = html.to_ascii_lowercase();
    let mut hits = Vec::new();
    let mut cursor = 0;
    while let Some(item) = find_tag(&lower, "li", cursor) {
        cursor = item + 1;
        let Some(open_end) = lower[item..].find('>') else {
            break;
        };
        let is_result = attr(&html[item..item + open_end], "class")
            .is_some_and(|class| class.split_whitespace().any(|name| name == "b_algo"));
        if !is_result {
            continue;
        }
        // The block ends at the next list item, which skips any deep links.
        let end = find_tag(&lower, "li", item + open_end).unwrap_or(lower.len());
        let block = &html[item..end];
        let block_lower = &lower[item..end];

        let Some((anchor_end, url)) = bing_anchor(block, block_lower) else {
            continue;
        };
        let url = unwrap_bing_link(&url);
        let title_end = block_lower[anchor_end..]
            .find("</h2>")
            .or_else(|| block_lower[anchor_end..].find("</a>"))
            .map_or(block.len(), |close| anchor_end + close);
        let title = html_to_text(&block[anchor_end + 1..title_end]);

        let snippet = find_tag(&block_lower[title_end..], "p", 0)
            .and_then(|at| {
                let open_end = block_lower[title_end + at..].find('>')?;
                let from = title_end + at + open_end + 1;
                let to = block_lower[from..]
                    .find("</p>")
                    .map_or(block.len(), |close| from + close);
                Some(html_to_text(&block[from..to]))
            })
            .unwrap_or_default();

        if !title.is_empty() {
            hits.push(WebSearchHit {
                title,
                url,
                snippet,
                engines: Vec::new(),
                ranks: Vec::new(),
            });
        }
    }
    Ok(hits)
}

/// `(offset of the anchor's closing `>`, absolute href)` of one result block:
/// the anchor inside its heading, or when there is no heading the first
/// absolute link in the block. Relative and scripted links are not results.
fn bing_anchor(block: &str, block_lower: &str) -> Option<(usize, String)> {
    // Starting at the heading skips the site-icon link above it.
    let heading = find_tag(block_lower, "h2", 0).unwrap_or(0);
    let mut cursor = heading;
    while let Some(anchor) = find_tag(block_lower, "a", cursor) {
        cursor = anchor + 1;
        let open_end = anchor + block_lower[anchor..].find('>')?;
        let href = attr(&block[anchor..open_end], "href").unwrap_or_default();
        if href.starts_with("https://") || href.starts_with("http://") {
            return Some((open_end, href));
        }
    }
    None
}

/// Bing wraps organic results in a click tracker:
/// `https://www.bing.com/ck/a?...&u=a1<base64url of the target>` (no padding),
/// on both the www and cn hosts. Unwrap to the real target — the model wants
/// the page URL, and the tracker is exactly the kind of link a later
/// `web_fetch` would waste a request on. Anything that does not decode
/// comes back unchanged; no cookies are forged and no challenge is solved.
fn unwrap_bing_link(url: &str) -> String {
    use base64::Engine as _;
    let Ok(parsed) = Url::parse(url) else {
        return url.to_string();
    };
    let host = parsed.host_str().unwrap_or_default();
    if host != "www.bing.com" && host != "cn.bing.com" || parsed.path() != "/ck/a" {
        return url.to_string();
    }
    let Some(encoded) = parsed
        .query_pairs()
        .find(|(key, _)| key == "u")
        .map(|(_, value)| value.to_string())
        .and_then(|value| value.strip_prefix("a1").map(str::to_string))
    else {
        return url.to_string();
    };
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(&encoded)
        .or_else(|_| base64::engine::general_purpose::URL_SAFE.decode(&encoded))
        .ok()
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .filter(|target| Url::parse(target).is_ok())
        .unwrap_or_else(|| url.to_string())
}

/// Offset of the next `<name` tag at or after `from`, where the name ends at
/// the tag: `<li>` and `<li class=..>` match, `<link>` does not.
fn find_tag(lower: &str, name: &str, from: usize) -> Option<usize> {
    let needle = format!("<{name}");
    lower[from..]
        .match_indices(&needle)
        .find_map(|(offset, _)| {
            let at = from + offset;
            let next = *lower.as_bytes().get(at + needle.len())?;
            matches!(next, b'>' | b' ' | b'\t' | b'\n' | b'\r' | b'/').then_some(at)
        })
}

/// A SearXNG instance's JSON API, opted into with `searxng:<instance-url>`.
struct Searxng {
    /// Instance root, always ending in `/` so that `join("search")` appends to
    /// it rather than replacing its last segment.
    base: Url,
}

impl Searxng {
    fn new(raw: &str) -> Result<Self, String> {
        let mut base =
            Url::parse(raw.trim()).map_err(|_| format!("searxng: '{raw}' is not a URL"))?;
        if !matches!(base.scheme(), "http" | "https") || base.host_str().is_none() {
            return Err(format!("searxng: '{raw}' needs an http(s) instance URL"));
        }
        base.set_query(None);
        base.set_fragment(None);
        if !base.path().ends_with('/') {
            base.set_path(&format!("{}/", base.path()));
        }
        Ok(Self { base })
    }
}

impl SearchEngine for Searxng {
    fn id(&self) -> String {
        let port = self
            .base
            .port()
            .map_or_else(String::new, |port| format!(":{port}"));
        format!("searxng:{}{port}", self.base.host_str().unwrap_or_default())
    }

    fn search(
        &self,
        client: &Client,
        query: &str,
        _count: usize,
        freshness: Option<&str>,
    ) -> Result<Vec<WebSearchHit>, EngineFailure> {
        // The instance is the operator's choice, not a page the model picked:
        // a LAN address is a legitimate target here, so no public-host guard.
        // The query travels as an encoded parameter and cannot move the target.
        let mut endpoint = self
            .base
            .join("search")
            .map_err(|_| EngineFailure::NotResultsPage("instance URL is not a base"))?;
        endpoint
            .query_pairs_mut()
            .append_pair("q", query)
            .append_pair("categories", "general")
            .append_pair("format", "json");
        // §48: the instance filters server-side, so the recency bound is real
        // here — pass it through in searxng's own vocabulary.
        if let Some(bound) = freshness {
            endpoint.query_pairs_mut().append_pair("time_range", bound);
        }
        let page = get(client, endpoint, |status| match status {
            // The usual cause: the instance lists only `html` in `search.formats`.
            403 => EngineFailure::NotResultsPage(
                "instance refused the request; enable json in its search.formats",
            ),
            other => status_failure(other),
        })?;
        parse_searxng(&page.body)
    }
}

/// The subset of SearXNG's reply that matters here. Fields are optional
/// because engines feeding the instance may leave any of them null.
#[derive(Deserialize)]
struct SearxngReply {
    #[serde(default)]
    results: Vec<SearxngEntry>,
}

#[derive(Deserialize)]
struct SearxngEntry {
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    title: Option<String>,
    /// SearXNG's name for the snippet.
    #[serde(default)]
    content: Option<String>,
    /// `general` is a web page; images, videos and news are other categories.
    #[serde(default)]
    category: Option<String>,
}

fn parse_searxng(body: &str) -> Result<Vec<WebSearchHit>, EngineFailure> {
    // Instances that do not list `json` in `search.formats` answer with their
    // HTML page or a 403, so the likely fix is the same in both cases.
    let reply: SearxngReply = serde_json::from_str(body).map_err(|_| {
        EngineFailure::NotResultsPage(
            "instance returned no SearXNG JSON; enable json in its search.formats",
        )
    })?;
    Ok(reply
        .results
        .into_iter()
        .filter(|entry| {
            matches!(entry.category.as_deref(), None | Some("" | "general"))
                && entry
                    .url
                    .as_deref()
                    .is_some_and(|url| !url.trim().is_empty())
                && entry
                    .title
                    .as_deref()
                    .is_some_and(|title| !title.trim().is_empty())
        })
        .map(|entry| WebSearchHit {
            title: entry
                .title
                .map_or_else(String::new, |title| collapse_whitespace(&title)),
            url: entry.url.unwrap_or_default().trim().to_string(),
            snippet: entry
                .content
                .map_or_else(String::new, |content| collapse_whitespace(&content)),
            engines: Vec::new(),
            ranks: Vec::new(),
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::{
        bing_locale, build, freshness_window_seconds, from_spec, parse_bing, parse_duckduckgo_page,
        parse_hn, parse_searxng, resolve, Searxng,
    };
    use crate::search::{EngineFailure, SearchEngine};
    use crate::web::WebSearchHit;

    fn ids(spec: &str) -> (Vec<String>, Vec<String>) {
        let (engines, problems) = resolve(spec);
        (engines.iter().map(|engine| engine.id()).collect(), problems)
    }

    fn lines(hits: &[WebSearchHit]) -> Vec<String> {
        hits.iter()
            .map(|hit| format!("{} | {} | {}", hit.title, hit.url, hit.snippet))
            .collect()
    }

    /// Shape of a Bing SERP as served to a plain HTTP client: each result opens
    /// with stylesheet links and a site-icon anchor, the heading follows.
    const BING_SERP: &str = r#"<ol id="b_results" class="">
<li class="b_ad" data-id="x"><div class="ad"><a href="https://ads.example/click">Sponsored</a></div></li>
<li class="b_algo" data-id iid=SERP.5329><link rel="stylesheet" href="/rp/a.css" type="text/css"/>
<div class="b_tpcn"><a class="tilk" aria-label="rust-lang.org" tabindex="-1" href="https://rust-lang.org/?form=QBLH" h="ID=SERP,5127.1">
<div class="tptxt"><div class="tptt">rust-lang.org</div><div class="b_attribution"><cite>https://rust-lang.org</cite></div></div></a></div>
<h2><a target="_blank" href="https://rust-lang.org/" h="ID=SERP,5127.2"><strong>Rust Programming Language</strong></a></h2>
<div class="b_caption"><p class="b_lineclamp2" data-rslinkclamp-iid="">17 小时之前&ensp;&#0183;&ensp;Rust is blazingly fast and memory-efficient: with no runtime or garbage collector&hellip;</p></div>
<ul class="b_vlist2col b_slp"><li><a href="https://rust-lang.org/tools/install">Install</a></li></ul></li>
<li class="b_algo b_algoBorder"><div class="b_tpcn"><a class="tilk" href="https://doc.rust-lang.org/book/">doc</a></div>
<h2><a href="https://doc.rust-lang.org/book/">The <strong>Rust Programming Language</strong></a></h2>
<div class="b_caption"><p class="b_lineclamp4">2 天之前&ensp;&#0183;&ensp;The Rust Programming Language by Steve Klabnik, Carol Nichols, and Chris Krycho.</p>
<div class="t_togglex">...</div></div></li>
<li class="b_algo"><h2><a href="https://bare.example/no-snippet">Bare result</a></h2></li>
<li class="b_algo"><a class="tilk" href="https://icon-only.example/">icon</a></li>
<li class="b_algo"><h2><a href="javascript:void(0)">No real link</a></h2></li>
</ol>"#;

    #[test]
    fn bing_locale_follows_the_query_script() {
        // §48: mkt is Bing's primary locale signal; the script decides.
        assert_eq!(
            bing_locale("zig comptime_int overflow"),
            ("en-US,en;q=0.9", "en-US", "en")
        );
        assert_eq!(
            bing_locale(" rusttokio select cancel safety docs.rs "),
            ("en-US,en;q=0.9", "en-US", "en")
        );
        assert_eq!(
            bing_locale("\u{7814}\u{7a76} rust \u{6240}\u{6709}\u{6743}"),
            ("zh-CN,zh;q=0.9,en;q=0.5", "zh-CN", "zh")
        );
    }

    #[test]
    fn freshness_windows_cover_the_four_words_only() {
        assert_eq!(freshness_window_seconds("day"), Some(24 * 3600));
        assert_eq!(freshness_window_seconds("week"), Some(7 * 24 * 3600));
        assert_eq!(freshness_window_seconds("month"), Some(30 * 24 * 3600));
        assert_eq!(freshness_window_seconds("year"), Some(365 * 24 * 3600));
        // Anything else is dropped, not guessed.
        assert_eq!(freshness_window_seconds("hour"), None);
        assert_eq!(freshness_window_seconds(""), None);
    }

    #[test]
    fn hn_reply_parses_with_dates_scores_and_item_fallback() {
        let body = r#"{"hits":[
            {"title":"Rust 1.90 released","url":"https://blog.rust-lang.org/","points":412,"num_comments":180,"created_at":"2026-12-01T09:00:00Z","object_id":"40123"},
            {"story_title":"Ask HN: best terminal agent?","url":null,"points":55,"num_comments":92,"created_at":"2026-12-09T18:30:00Z","object_id":"40500"},
            {"title":null,"url":null,"points":null,"created_at":null,"object_id":"40600"},
            {"title":"No url and no id","url":"  ","points":1,"created_at":"2026-01-01T00:00:00Z"}
        ]}"#;
        let hits = parse_hn(body).expect("parses");
        assert_eq!(
            hits.len(),
            2,
            "titleless drops; blank url without object_id drops too"
        );
        assert_eq!(hits[0].url, "https://blog.rust-lang.org/");
        assert!(
            hits[0].snippet.starts_with("2026-12-01"),
            "the date leads the snippet: {}",
            hits[0].snippet
        );
        assert!(hits[0].snippet.contains("412 points"));
        assert!(hits[0].snippet.contains("180 comments"));
        // Ask-HN: no url — the item page is built from object_id.
        assert_eq!(hits[1].url, "https://news.ycombinator.com/item?id=40500");
        assert!(hits[1].title.contains("Ask HN"));
    }

    #[test]
    fn hn_builds_the_numeric_freshness_filter_shape() {
        // The filter vocabulary is Algolia's numericFilters; verify the
        // window arithmetic without a live request.
        let window = freshness_window_seconds("week").expect("week");
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_secs())
            .unwrap_or(0);
        let floor = now.saturating_sub(window);
        assert!(now > floor);
        assert_eq!(now - floor, 7 * 24 * 3600);
    }

    #[test]
    fn bing_results_come_from_the_heading_anchor() {
        let hits = parse_bing(BING_SERP).expect("SERP parses");
        assert_eq!(
            lines(&hits),
            [
                "Rust Programming Language | https://rust-lang.org/ | 17 小时之前 · Rust is blazingly fast and memory-efficient: with no runtime or garbage collector…",
                "The Rust Programming Language | https://doc.rust-lang.org/book/ | 2 天之前 · The Rust Programming Language by Steve Klabnik, Carol Nichols, and Chris Krycho.",
                "Bare result | https://bare.example/no-snippet | ",
                "icon | https://icon-only.example/ | ",
            ]
        );
    }

    #[test]
    fn bing_page_without_the_results_container_is_not_an_empty_answer() {
        let failure = parse_bing("<html><body>Please solve the challenge</body></html>")
            .expect_err("not a SERP");
        assert!(
            matches!(failure, EngineFailure::NotResultsPage(reason) if reason.contains("results markup")),
            "{failure:?}"
        );
        let empty =
            parse_bing(r#"<ol id="b_results"><li class="b_no">No results for x.</li></ol>"#)
                .expect("SERP with nothing in it");
        assert!(empty.is_empty(), "a real empty SERP is an empty answer");
    }

    #[test]
    fn duckduckgo_challenge_is_not_an_empty_answer() {
        let failure =
            parse_duckduckgo_page(200, "<form id=\"challenge-form\" action=\"/\"></form>")
                .expect_err("challenge");
        assert!(
            matches!(failure, EngineFailure::NotResultsPage(_)),
            "{failure:?}"
        );
        assert!(parse_duckduckgo_page(202, "<html></html>").is_err());
        assert!(parse_duckduckgo_page(200, "<p>no results here</p>")
            .expect("ordinary page")
            .is_empty());
    }

    const SEARXNG_JSON: &str = r#"{
      "query": "rust", "number_of_results": 3,
      "results": [
        {"url": "https://rust-lang.org/", "title": "Rust\n Programming  Language", "content": "A language\nempowering everyone.", "engine": "duckduckgo", "engines": ["duckduckgo", "bing"], "score": 2.5, "category": "general", "positions": [1, 2]},
        {"url": "https://cdn.example/rust.png", "title": "Rust logo", "content": "image", "category": "images"},
        {"url": "https://doc.rust-lang.org/book/", "title": "The Book", "content": null, "category": "general"},
        {"url": "https://news.example/x", "title": "News", "content": "n", "category": "news"},
        {"url": "", "title": "No URL", "content": "c", "category": "general"},
        {"url": "https://untitled.example/", "title": "", "content": "c", "category": "general"}
      ],
      "answers": [], "suggestions": [], "unresponsive_engines": []
    }"#;

    #[test]
    fn searxng_keeps_general_pages_and_normalizes_whitespace() {
        let hits = parse_searxng(SEARXNG_JSON).expect("JSON parses");
        assert_eq!(
            lines(&hits),
            [
                "Rust Programming Language | https://rust-lang.org/ | A language empowering everyone.",
                "The Book | https://doc.rust-lang.org/book/ | ",
            ]
        );
        let failure = parse_searxng("<html>results page</html>").expect_err("not JSON");
        assert!(
            matches!(failure, EngineFailure::NotResultsPage(reason) if reason.contains("search.formats")),
            "{failure:?}"
        );
    }

    /// A one-shot HTTP server on loopback: answers the first request with
    /// `status` and `body`, and hands back the request line it received.
    fn serve_once(
        status: &'static str,
        body: &'static str,
    ) -> (String, std::thread::JoinHandle<String>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let instance = format!("http://{}", listener.local_addr().expect("addr"));
        let request = std::thread::spawn(move || {
            use std::io::{Read, Write};

            let (mut stream, _) = listener.accept().expect("accept");
            let mut raw = Vec::new();
            let mut buffer = [0_u8; 1024];
            while !raw.windows(4).any(|window| window == b"\r\n\r\n") {
                let read = stream.read(&mut buffer).expect("read");
                assert!(read > 0, "client closed before finishing its headers");
                raw.extend_from_slice(&buffer[..read]);
            }
            let reply = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
                 Connection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(reply.as_bytes()).expect("write");
            String::from_utf8_lossy(&raw)
                .lines()
                .next()
                .unwrap_or_default()
                .to_string()
        });
        (instance, request)
    }

    /// No public instance reachable from every network answers with JSON, so
    /// the real request is exercised against a loopback stand-in. It also
    /// shows the instance address is the operator's: loopback is not refused.
    #[test]
    fn searxng_asks_for_general_results_as_json() {
        let (instance, request) = serve_once("200 OK", SEARXNG_JSON);
        let engine = Searxng::new(&instance).expect("instance");
        // The instance's ephemeral port is part of the marker.
        assert!(
            engine.id().starts_with("searxng:127.0.0.1:"),
            "{}",
            engine.id()
        );
        let client = crate::web::search_client().expect("client");

        let hits = engine
            .search(&client, "rust lang", 5, None)
            .expect("answers");

        assert_eq!(
            request.join().expect("server thread"),
            "GET /search?q=rust+lang&categories=general&format=json HTTP/1.1"
        );
        assert_eq!(
            lines(&hits),
            [
                "Rust Programming Language | https://rust-lang.org/ | A language empowering everyone.",
                "The Book | https://doc.rust-lang.org/book/ | ",
            ]
        );
    }

    #[test]
    fn searxng_refusal_names_the_likely_cause() {
        let (instance, _) = serve_once("403 Forbidden", "{\"error\": \"html only\"}");
        let engine = Searxng::new(&instance).expect("instance");
        let client = crate::web::search_client().expect("client");

        let failure = engine.search(&client, "q", 5, None).expect_err("refused");

        assert!(
            matches!(failure, EngineFailure::NotResultsPage(reason) if reason.contains("search.formats")),
            "{failure:?}"
        );
    }

    #[test]
    fn searxng_instance_url_is_normalized_and_validated() {
        let instance = Searxng::new(" HTTPS://Searx.Example:8080/sub ").expect("valid");
        assert_eq!(instance.id(), "searxng:searx.example:8080");
        assert_eq!(
            instance.base.join("search").expect("joins").as_str(),
            "https://searx.example:8080/sub/search"
        );

        let instance = Searxng::new("https://searx.example").expect("valid");
        assert_eq!(
            instance.base.join("search").expect("joins").as_str(),
            "https://searx.example/search"
        );
        assert_eq!(instance.id(), "searxng:searx.example");

        assert!(Searxng::new("not a url").is_err());
        assert!(Searxng::new("ftp://searx.example").is_err());
        assert!(
            Searxng::new("https://searx.example/?q=x#y").is_ok(),
            "query and fragment are dropped"
        );
    }

    #[test]
    fn engine_spec_defaults_to_duckduckgo_and_bing() {
        for blank in ["", "   ", " , "] {
            let (ids, problems) = ids(blank);
            assert_eq!(ids, ["ddg", "bing"], "{blank:?} means the default pair");
            assert!(problems.is_empty(), "{problems:?}");
        }
    }

    #[test]
    fn engine_spec_accepts_aliases_and_optional_instances() {
        let (ids, problems) = ids(" duckduckgo , searxng:https://searx.example/, ddg,, bing, ");
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(
            ids,
            ["ddg", "searxng:searx.example", "bing"],
            "ddg after duckduckgo names the same engine and is asked once"
        );
    }

    #[test]
    fn engine_spec_reports_what_it_cannot_use() {
        let (ids, problems) = ids("google, bing, searxng:ftp://x");
        assert_eq!(ids, ["bing"], "the usable entry survives");
        assert_eq!(
            problems,
            [
                "HEARTFLOW_SEARCH_ENGINES: unknown engine 'google'",
                "HEARTFLOW_SEARCH_ENGINES: searxng: 'ftp://x' needs an http(s) instance URL",
            ]
        );
    }

    #[test]
    fn an_engine_spec_with_nothing_usable_falls_back_to_the_default() {
        let (ids, problems) = ids("google");
        assert_eq!(
            ids,
            ["ddg", "bing"],
            "search is never left without an engine"
        );
        assert_eq!(
            problems,
            [
                "HEARTFLOW_SEARCH_ENGINES: unknown engine 'google'",
                "HEARTFLOW_SEARCH_ENGINES names no usable engine; using the default ddg,bing"
            ]
        );
        let (engines, _) = from_spec("google");
        assert!(engines.is_empty(), "an unusable entry yields no engine");
        assert!(build("searxng").is_err(), "an instance needs a URL");
    }

    /// KI-011: the click-tracker wrapper unwraps to the real target, both
    /// hosts, and passes anything else through unchanged.
    #[test]
    fn bing_click_tracker_links_unwrap_to_their_target() {
        use base64::Engine as _;
        let target = "https://doc.rust-lang.org/book/";
        let encoded = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(target);
        let wrapped = format!("https://www.bing.com/ck/a?!&&&u=a1{encoded}&ntb=1");
        assert_eq!(super::unwrap_bing_link(&wrapped), target);
        let wrapped = format!("https://cn.bing.com/ck/a?!&&&u=a1{encoded}");
        assert_eq!(super::unwrap_bing_link(&wrapped), target);
        assert_eq!(
            super::unwrap_bing_link("https://example.org/page"),
            "https://example.org/page"
        );
        assert_eq!(
            super::unwrap_bing_link("https://www.bing.com/search?q=x"),
            "https://www.bing.com/search?q=x",
            "a bing URL that is not a tracker stays"
        );
        assert_eq!(
            super::unwrap_bing_link("https://www.bing.com/ck/a?u=a1%%%not-base64"),
            "https://www.bing.com/ck/a?u=a1%%%not-base64",
            "an undecodable payload stays"
        );
    }
}
