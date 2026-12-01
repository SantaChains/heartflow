use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::io::Read;
use std::net::{IpAddr, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use proxy as hfproxy;
use serde::{Deserialize, Serialize};

use crate::search;

/// Maximum response bytes pulled off the wire; bounds memory and tokens.
pub(crate) const MAX_RESPONSE_BYTES: u64 = 1_048_576; // 1 MiB
/// Characters of extracted text handed back to the model.
const MAX_TEXT_CHARS: usize = 20_000;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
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

/// Build a blocking client for `web_fetch`.
fn blocking_client() -> Result<reqwest::blocking::Client, WebError> {
    client_builder()
        .timeout(REQUEST_TIMEOUT)
        .build()
        .map_err(|error| WebError::Http(error.to_string()))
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
/// allowing only http/https, rejecting loopback/private/link-local/metadata
/// addresses (by literal IP, DNS resolution, and final-redirect re-check), and
/// capping body size and wall-clock time.
///
/// # Errors
/// Fails when the URL does not parse, the SSRF guard rejects the host
/// (non-http(s) scheme, loopback/private/link-local/metadata address --
/// re-checked after every redirect), or the client cannot be built, the
/// request cannot be sent, or the body cannot be read.
pub fn web_fetch(input: &WebFetchInput) -> Result<WebFetchReport, WebError> {
    let url =
        reqwest::Url::parse(&input.url).map_err(|error| WebError::InvalidUrl(error.to_string()))?;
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
    let host = url.host_str().unwrap_or_default().to_ascii_lowercase();
    let is_secure = url.scheme() == "https";
    let request_path = url.path();
    let now_secs = unix_now();

    let mut request = client.get(url.clone());
    if let Some(header) = build_cookie_header(&jar, &host, request_path, is_secure, now_secs) {
        request = request.header(reqwest::header::COOKIE, header);
    }
    let response = request
        .send()
        .map_err(|error| WebError::Http(error.to_string()))?;

    // A redirect can move an allowed host onto an internal one; re-check final URL.
    let final_url = response.url().clone();
    if final_url != url {
        ensure_public(&final_url)?;
    }
    let set_cookies: Vec<String> = response
        .headers()
        .get_all(reqwest::header::SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .map(str::to_string)
        .collect();
    let status = response.status().as_u16();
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
    let body = String::from_utf8_lossy(&buf).into_owned();

    let wants_raw = input.raw.unwrap_or(false);
    let is_html = !wants_raw
        && (content_type.contains("html")
            || body.trim_start().starts_with("<!DOCTYPE")
            || body.trim_start().starts_with("<html"));
    let title = is_html.then(|| extract_title(&body)).flatten();
    let mut text = if is_html {
        html_to_markdown(&body)
    } else {
        body
    };

    let mut truncated = over_cap;
    if text.chars().count() > MAX_TEXT_CHARS {
        // §34 P0: block selection instead of a head-first hard cut. The old
        // `take(MAX_TEXT_CHARS)` dropped the tail of every long document —
        // conclusions, examples, benchmark tables — exactly the parts that
        // answer late questions. Blocks split on blank lines; with a query
        // they are scored by term overlap (RECOMP-extractive, zero deps);
        // first and last blocks are always kept; omissions are marked.
        let (selected, omitted) = select_blocks_by_budget(
            &text,
            MAX_TEXT_CHARS,
            input.query.as_deref(),
        );
        truncated = true;
        if omitted > 0 {
            text = format!("{selected}\n\n[… {omitted} blocks omitted; pass a query to bias which blocks survive …]");
        } else {
            text = selected;
        }
    }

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

    Ok(WebFetchReport {
        url: final_url.to_string(),
        status,
        content_type,
        title,
        truncated,
        text,
        cookie_jar_warning,
    })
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
/// §34 P0 block selection: split text into blank-line blocks, keep the first
/// and last always (document opening + conclusions), fill the rest of the
/// char budget with blocks ranked by term overlap with `query` (when given)
/// or by even stride sampling (when not), preserving document order in the
/// assembled output. Returns `(selected_text, omitted_block_count)`.
fn select_blocks_by_budget(
    text: &str,
    max_chars: usize,
    query: Option<&str>,
) -> (String, usize) {
    let blocks: Vec<&str> = text.split("\n\n").filter(|b| !b.trim().is_empty()).collect();
    if blocks.len() <= 2 {
        return (text.to_string(), 0);
    }
    let total_chars: usize = blocks.iter().map(|b| b.chars().count() + 2).sum();
    if total_chars <= max_chars {
        return (text.to_string(), 0);
    }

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
    let scores: Vec<f64> = blocks
        .iter()
        .map(|block| {
            if query_terms.is_empty() {
                return 1.0;
            }
            let lower = block.to_lowercase();
            let hits = query_terms
                .iter()
                .filter(|term| lower.contains(term.as_str()))
                .count();
            f64::from(u32::try_from(hits).unwrap_or(0)) / query_terms.len() as f64
        })
        .collect();

    // Keep order; selection = ends always + a ranked middle.
    let mut chosen = vec![false; blocks.len()];
    chosen[0] = true;
    let last = blocks.len() - 1;
    chosen[last] = true;
    let mut budget = max_chars
        .saturating_sub(blocks[0].chars().count() + blocks[last].chars().count() + 4);
    let middle: Vec<usize> = (1..last).collect();
    if query_terms.is_empty() {
        // No query: even-stride sampling across the middle — keeps spread
        // instead of greedy-filling from one region. Stride is derived from
        // the middle's average block size vs the remaining budget.
        let middle_chars: usize = middle
            .iter()
            .map(|&i| blocks[i].chars().count() + 2)
            .sum();
        let stride = if middle_chars > budget && budget > 0 {
            (middle_chars / budget).max(1)
        } else {
            1
        };
        for &index in middle.iter().step_by(stride) {
            let cost = blocks[index].chars().count() + 2;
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
            let cost = blocks[index].chars().count() + 2;
            if cost > budget {
                break;
            }
            chosen[index] = true;
            budget -= cost;
        }
    }
    let omitted = chosen.iter().filter(|c| !**c).count();
    let mut out = String::new();
    let mut gap = false;
    for (index, keep) in chosen.iter().enumerate() {
        if *keep {
            if gap {
                out.push_str("[… omitted …]\n\n");
                gap = false;
            }
            out.push_str(blocks[index]);
            out.push_str("\n\n");
        } else {
            gap = true;
        }
    }
    (out.trim_end().to_string(), omitted)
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
    /// Characters of title + URL + snippet this call was allowed to return.
    pub char_budget: usize,
    /// Whether lower-ranked hits were cut to stay within `char_budget`.
    pub truncated: bool,
}

#[derive(Debug, Deserialize)]
pub struct WebSearchInput {
    pub query: String,
    pub max_results: Option<usize>,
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
    search::search(&input.query, limit, options.char_budget)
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
        store_set_cookies, CookieJar,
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
        let (selected, omitted) = select_blocks_by_budget(&text, 300, Some("benchmark table"));
        assert!(omitted > 0, "must have omitted some blocks: {omitted}");
        assert!(selected.contains("benchmark table"), "query-biased block survives");
        assert!(selected.starts_with("block 0"), "document opening kept");
        assert!(selected.contains("second line 39"), "document tail kept");
    }

    #[test]
    fn block_selection_without_query_keeps_a_spread_and_ends() {
        let blocks: Vec<String> = (0..30)
            .map(|i| format!("para {i} ") + &"x".repeat(40))
            .collect();
        let text = blocks.join("\n\n");
        let (selected, omitted) = select_blocks_by_budget(&text, 600, None);
        assert!(omitted > 0);
        assert!(selected.starts_with("para 0"));
        assert!(selected.contains("para 29"), "tail kept");
        assert!(selected.contains("[… omitted …]"), "gaps marked");
    }

    #[test]
    fn block_selection_short_text_passes_through() {
        let (selected, omitted) = select_blocks_by_budget("one\n\ntwo\n\nthree", 10_000, None);
        assert_eq!(omitted, 0);
        assert!(selected.contains("three"));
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
