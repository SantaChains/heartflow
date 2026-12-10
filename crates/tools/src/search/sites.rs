//! §28 P2: structured site adapters — official keyless endpoints beat
//! scraping HTML. Each adapter is an ordinary [`SearchEngine`], so it rides
//! the same fan-out, cooldown gates, RRF fusion, and char budget as ddg or
//! bing; `HEARTFLOW_SEARCH_ENGINES` names it (`arxiv`, `github`, `crossref`,
//! `wayback`, `wikipedia[:lang]`). Replies are parsed as JSON or Atom — no
//! HTML scraping, which is the whole point: structured fields land in the
//! context as they were published.

use serde::Deserialize;

use super::engines::fetch_hosted;
use super::{clamp_chars, EngineFailure, SearchEngine, SNIPPET_MAX_CHARS};
use crate::web::{self, WebSearchHit};

type Client = reqwest::blocking::Client;
type Url = reqwest::Url;

/// arXiv's Atom API: keyless, one request per query, `all:` fields.
pub(crate) struct Arxiv;

impl SearchEngine for Arxiv {
    fn id(&self) -> String {
        "arxiv".to_string()
    }

    fn search(
        &self,
        client: &Client,
        query: &str,
        count: usize,
        _freshness: Option<&str>,
    ) -> Result<Vec<WebSearchHit>, EngineFailure> {
        // Multi-word queries need quoting; a bare phrase would be an invalid
        // arXiv field expression.
        let target = if query.chars().any(char::is_whitespace) {
            format!("all:\"{query}\"")
        } else {
            format!("all:{query}")
        };
        let mut endpoint = builtin_endpoint("http://export.arxiv.org/api/query")?;
        endpoint
            .query_pairs_mut()
            .append_pair("search_query", &target)
            .append_pair("start", "0")
            .append_pair("max_results", &count.clamp(1, 100).to_string());
        let page = fetch_hosted(client, endpoint)?;
        parse_atom(&page.body)
    }
}

/// GitHub repository search: keyless at 10 requests/minute, so 403 is a
/// throttle, not a refusal to index.
pub(crate) struct Github;

impl SearchEngine for Github {
    fn id(&self) -> String {
        "github".to_string()
    }

    fn search(
        &self,
        client: &Client,
        query: &str,
        count: usize,
        _freshness: Option<&str>,
    ) -> Result<Vec<WebSearchHit>, EngineFailure> {
        let mut endpoint = builtin_endpoint("https://api.github.com/search/repositories")?;
        endpoint
            .query_pairs_mut()
            .append_pair("q", query)
            .append_pair("per_page", &count.clamp(1, 100).to_string());
        let page = fetch_hosted(client, endpoint)?;
        parse_github(&page.body)
    }
}

/// Wikipedia full-text search; `wikipedia:<lang>` picks the wiki (default
/// `en`), which is the one knob worth exposing because the wikis are
/// independent corpora, not mirrors.
pub(crate) struct Wikipedia {
    lang: String,
}

impl Wikipedia {
    pub(crate) fn new(lang: &str) -> Self {
        // A language code is [a-z]{2,3}(-[A-Za-z0-9]+)? — anything else is a
        // spec error and names the default wiki rather than a junk host.
        let lang = lang.trim().to_ascii_lowercase();
        let valid = !lang.is_empty()
            && lang.chars().take(3).all(|c| c.is_ascii_lowercase())
            && lang
                .chars()
                .skip_while(|c| c.is_ascii_lowercase())
                .all(|c| c == '-' || c.is_ascii_alphanumeric());
        Self {
            lang: if valid { lang } else { "en".to_string() },
        }
    }
}

impl SearchEngine for Wikipedia {
    fn id(&self) -> String {
        if self.lang == "en" {
            "wikipedia".to_string()
        } else {
            format!("wikipedia:{}", self.lang)
        }
    }

    fn search(
        &self,
        client: &Client,
        query: &str,
        count: usize,
        _freshness: Option<&str>,
    ) -> Result<Vec<WebSearchHit>, EngineFailure> {
        let mut endpoint =
            builtin_endpoint(&format!("https://{}.wikipedia.org/w/api.php", self.lang))?;
        endpoint
            .query_pairs_mut()
            .append_pair("action", "query")
            .append_pair("list", "search")
            .append_pair("srsearch", query)
            .append_pair("format", "json")
            .append_pair("srlimit", &count.clamp(1, 50).to_string());
        let page = fetch_hosted(client, endpoint)?;
        parse_wikipedia(&self.lang, &page.body)
    }
}

/// CrossRef metadata search: DOI-anchored scholarly records, optionally with
/// publisher abstracts.
pub(crate) struct Crossref;

impl SearchEngine for Crossref {
    fn id(&self) -> String {
        "crossref".to_string()
    }

    fn search(
        &self,
        client: &Client,
        query: &str,
        count: usize,
        _freshness: Option<&str>,
    ) -> Result<Vec<WebSearchHit>, EngineFailure> {
        let mut endpoint = builtin_endpoint("https://api.crossref.org/works")?;
        endpoint
            .query_pairs_mut()
            .append_pair("query", query)
            .append_pair("rows", &count.clamp(1, 50).to_string())
            .append_pair("select", "title,URL,abstract,container-title");
        let page = fetch_hosted(client, endpoint)?;
        parse_crossref(&page.body)
    }
}

/// Wayback Machine CDX index: the query is a URL, the results are its
/// captures — the tool for "what did this page say before it changed".
pub(crate) struct Wayback;

impl SearchEngine for Wayback {
    fn id(&self) -> String {
        "wayback".to_string()
    }

    fn search(
        &self,
        client: &Client,
        query: &str,
        count: usize,
        _freshness: Option<&str>,
    ) -> Result<Vec<WebSearchHit>, EngineFailure> {
        // A scheme-less host is allowed: users type "example.com/page", the
        // CDX API accepts that. Anything with spaces is not a URL.
        if query.trim().is_empty() || query.chars().any(char::is_whitespace) || !query.contains('.')
        {
            return Err(EngineFailure::NotResultsPage(
                "wayback needs a URL as its query (e.g. example.com/page)",
            ));
        }
        let mut endpoint = builtin_endpoint("https://web.archive.org/cdx/search/cdx")?;
        endpoint
            .query_pairs_mut()
            .append_pair("url", query.trim())
            .append_pair("output", "json")
            .append_pair("fl", "timestamp,original,statuscode")
            .append_pair("filter", "statuscode:200")
            .append_pair("limit", &count.clamp(1, 100).to_string());
        let page = fetch_hosted(client, endpoint)?;
        parse_wayback(&page.body)
    }
}

/// One of the adapters' fixed endpoints; never model-supplied, so it only
/// fails when the constant itself is wrong.
fn builtin_endpoint(base: &str) -> Result<Url, EngineFailure> {
    Url::parse(base).map_err(|_| EngineFailure::NotResultsPage("adapter endpoint does not parse"))
}

fn hit(title: &str, url: &str, snippet: &str) -> Option<WebSearchHit> {
    let title = title.trim();
    let url = url.trim();
    if title.is_empty() || url.is_empty() {
        return None;
    }
    Some(WebSearchHit {
        title: title.to_string(),
        url: url.to_string(),
        snippet: clamp_chars(snippet.trim(), SNIPPET_MAX_CHARS),
        engines: Vec::new(),
        ranks: Vec::new(),
    })
}

/// Parse an Atom feed (arXiv): each `<entry>` contributes its `<title>`,
/// `<id>` (the abs page) and `<summary>` (the abstract).
fn parse_atom(body: &str) -> Result<Vec<WebSearchHit>, EngineFailure> {
    use quick_xml::events::Event;
    use quick_xml::Reader;

    let mut reader = Reader::from_str(body);
    let mut buf = Vec::new();
    let mut hits = Vec::new();
    let mut in_entry = false;
    // The entry-level field whose text is being accumulated, if any.
    let mut field: Option<&'static str> = None;
    let mut title = String::new();
    let mut id = String::new();
    let mut summary = String::new();
    loop {
        buf.clear();
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(event)) => match event.name().as_ref() {
                "entry" => {
                    in_entry = true;
                    title.clear();
                    id.clear();
                    summary.clear();
                    field = None;
                }
                "title" if in_entry => field = Some("title"),
                "id" if in_entry => field = Some("id"),
                "summary" if in_entry => field = Some("summary"),
                _ => field = None,
            },
            Ok(Event::Text(text)) => {
                if let Some(target) = field {
                    // Reader-held text is still entity-escaped (quick-xml 0.42
                    // moved unescaping out of the events API). Entities SPLIT
                    // the text into separate events, so accumulate verbatim —
                    // trimming here would glue "heat " and "work" together;
                    // `hit()` trims once at the end.
                    let decoded = quick_xml::escape::unescape(text.as_ref()).map_err(|error| {
                        EngineFailure::Transport(format!("arXiv reply decode failed: {error}"))
                    })?;
                    match target {
                        "title" => title.push_str(&decoded),
                        "id" => id.push_str(&decoded),
                        _ => summary.push_str(&decoded),
                    }
                }
            }
            Ok(Event::GeneralRef(entity)) => {
                // `&amp;` et al. arrive as their own event in 0.42; rebuild and
                // unescape the reference so titles keep their `&`.
                if let Some(target) = field {
                    if let Ok(decoded) =
                        quick_xml::escape::unescape(&format!("&{};", entity.as_ref()))
                    {
                        match target {
                            "title" => title.push_str(&decoded),
                            "id" => id.push_str(&decoded),
                            _ => summary.push_str(&decoded),
                        }
                    }
                }
            }
            Ok(Event::End(event)) => match event.name().as_ref() {
                "entry" => {
                    if let Some(hit) = hit(&title, &id, &summary) {
                        hits.push(hit);
                    }
                    in_entry = false;
                }
                "title" | "id" | "summary" => field = None,
                _ => {}
            },
            Ok(Event::Eof) => break,
            Err(error) => {
                return Err(EngineFailure::Transport(format!(
                    "arXiv reply is not well-formed Atom: {error}"
                )))
            }
            Ok(_) => {}
        }
    }
    Ok(hits)
}

#[derive(Deserialize)]
struct GithubReply {
    #[serde(default)]
    items: Vec<GithubRepo>,
}

#[derive(Deserialize)]
struct GithubRepo {
    #[serde(default)]
    full_name: Option<String>,
    #[serde(default)]
    html_url: Option<String>,
    #[serde(default)]
    description: Option<String>,
}

fn parse_github(body: &str) -> Result<Vec<WebSearchHit>, EngineFailure> {
    let reply: GithubReply = serde_json::from_str(body)
        .map_err(|_| EngineFailure::NotResultsPage("reply is not GitHub search JSON"))?;
    Ok(reply
        .items
        .into_iter()
        .filter_map(|repo| {
            hit(
                repo.full_name.as_deref().unwrap_or_default(),
                repo.html_url.as_deref().unwrap_or_default(),
                repo.description.as_deref().unwrap_or_default(),
            )
        })
        .collect())
}

#[derive(Deserialize)]
struct WikipediaReply {
    #[serde(default)]
    query: Option<WikipediaQuery>,
}

#[derive(Deserialize)]
struct WikipediaQuery {
    #[serde(default)]
    search: Vec<WikipediaPage>,
}

#[derive(Deserialize)]
struct WikipediaPage {
    #[serde(default)]
    title: Option<String>,
    /// Carries `<span class="searchmatch">` highlighting; the text reader
    /// strips the markup and keeps the words.
    #[serde(default)]
    snippet: Option<String>,
}

fn parse_wikipedia(lang: &str, body: &str) -> Result<Vec<WebSearchHit>, EngineFailure> {
    let reply: WikipediaReply = serde_json::from_str(body)
        .map_err(|_| EngineFailure::NotResultsPage("reply is not MediaWiki search JSON"))?;
    Ok(reply
        .query
        .map(|query| query.search)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|page| {
            let title = page.title.as_deref().unwrap_or_default();
            if title.is_empty() {
                return None;
            }
            let url = format!("https://{lang}.wikipedia.org/wiki/{}", urlencode(title));
            hit(
                title,
                &url,
                &web::html_to_text(page.snippet.as_deref().unwrap_or_default()),
            )
        })
        .collect())
}

#[derive(Deserialize)]
struct CrossrefReply {
    #[serde(default)]
    message: Option<CrossrefMessage>,
}

#[derive(Deserialize)]
struct CrossrefMessage {
    #[serde(default)]
    items: Vec<CrossrefWork>,
}

#[derive(Deserialize)]
struct CrossrefWork {
    #[serde(default)]
    title: Vec<String>,
    /// CrossRef publishes the key capitalized as `URL`.
    #[serde(default, rename = "URL")]
    url: Option<String>,
    #[serde(default, rename = "abstract")]
    summary: Option<String>,
    #[serde(default, rename = "container-title")]
    container_title: Vec<String>,
}

fn parse_crossref(body: &str) -> Result<Vec<WebSearchHit>, EngineFailure> {
    let reply: CrossrefReply = serde_json::from_str(body)
        .map_err(|_| EngineFailure::NotResultsPage("reply is not CrossRef JSON"))?;
    Ok(reply
        .message
        .map(|message| message.items)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|work| {
            let title = work.title.first()?;
            let mut snippet = work.summary.as_deref().unwrap_or_default().to_string();
            if let Some(journal) = work.container_title.first() {
                if !snippet.is_empty() {
                    snippet.push_str(" — ");
                }
                snippet.push_str(journal);
            }
            hit(title, work.url.as_deref().unwrap_or_default(), &snippet)
        })
        .collect())
}

/// CDX JSON output is a table: the first row is the column header.
fn parse_wayback(body: &str) -> Result<Vec<WebSearchHit>, EngineFailure> {
    let rows: Vec<Vec<String>> = serde_json::from_str(body)
        .map_err(|_| EngineFailure::NotResultsPage("reply is not CDX JSON"))?;
    if rows
        .first()
        .is_none_or(|header| header.first().is_none_or(|c| c != "timestamp"))
    {
        return Err(EngineFailure::NotResultsPage(
            "CDX reply is missing its header row",
        ));
    }
    Ok(rows
        .into_iter()
        .skip(1)
        .filter_map(|row| {
            let (timestamp, original, status) = (row.first()?, row.get(1)?, row.get(2)?);
            hit(
                &format!("Wayback snapshot of {original}"),
                &format!("https://web.archive.org/web/{timestamp}/{original}"),
                &format!("captured {timestamp}, HTTP {status}"),
            )
        })
        .collect())
}

/// Percent-encode a wiki title for its article URL (spaces become `_`).
fn urlencode(title: &str) -> String {
    let mut out = String::with_capacity(title.len());
    for byte in title.replace(' ', "_").bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(char::from(byte));
            }
            other => {
                let _ = std::fmt::Write::write_fmt(&mut out, format_args!("%{other:02X}"));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{
        parse_atom, parse_crossref, parse_github, parse_wayback, parse_wikipedia, Wikipedia,
    };
    use crate::search::engines::from_spec;
    use crate::search::SearchEngine;

    #[test]
    fn atom_parser_extracts_entries_and_unescapes_entities() {
        let body = r#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns="http://www.w3.org/2005/Atom">
  <title type="html">ArXiv Query: search_query=all:"quantum"</title>
  <entry>
    <id>http://arxiv.org/abs/2401.12345v1</id>
    <title>Quantum heat &amp; work relations</title>
    <summary>  We study quantum heat engines.
Second line.  </summary>
    <author><name>A. Author</name></author>
  </entry>
  <entry>
    <id></id>
    <title></title>
    <summary>empty entry is dropped</summary>
  </entry>
</feed>"#;
        let hits = parse_atom(body).expect("atom ok");
        assert_eq!(hits.len(), 1, "empty-id entry filtered");
        assert_eq!(hits[0].title, "Quantum heat & work relations");
        assert_eq!(hits[0].url, "http://arxiv.org/abs/2401.12345v1");
        assert!(hits[0].snippet.contains("Second line."));
        assert!(!hits[0].snippet.contains("  "), "trimmed");
    }

    #[test]
    fn github_parser_maps_repo_fields() {
        let body = r#"{"total_count":1,"items":[{"full_name":"rust-lang/rust","html_url":"https://github.com/rust-lang/rust","description":"A safe, concurrent language"},{"full_name":null,"html_url":"https://github.com/x/y","description":"missing name"}]}"#;
        let hits = parse_github(body).expect("github ok");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].title, "rust-lang/rust");
        assert_eq!(hits[0].url, "https://github.com/rust-lang/rust");
        assert!(hits[0].snippet.contains("safe, concurrent"));
    }

    #[test]
    fn wikipedia_parser_strips_markup_and_builds_article_urls() {
        let body = r#"{"query":{"search":[{"title":"Rust (programming language)","snippet":"<span class=\"searchmatch\">Rust</span> is a multi-paradigm language"}]}}"#;
        let hits = parse_wikipedia("en", body).expect("wiki ok");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].title, "Rust (programming language)");
        assert_eq!(
            hits[0].url,
            "https://en.wikipedia.org/wiki/Rust_%28programming_language%29"
        );
        assert!(!hits[0].snippet.contains("searchmatch"), "markup stripped");
        assert!(hits[0].snippet.contains("multi-paradigm"));
    }

    #[test]
    fn crossref_parser_joins_abstract_and_journal() {
        let body = r#"{"message":{"items":[{"title":["A Paper Title"],"URL":"https://doi.org/10.1/x","abstract":"<jats:p>Key findings here</jats:p>","container-title":["Journal X"]}]}}"#;
        let hits = parse_crossref(body).expect("crossref ok");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].title, "A Paper Title");
        assert_eq!(hits[0].url, "https://doi.org/10.1/x");
        assert!(hits[0].snippet.contains("Key findings"));
        assert!(hits[0].snippet.contains("— Journal X"));
    }

    #[test]
    fn wayback_parser_builds_snapshot_urls() {
        let body = r#"[["timestamp","original","statuscode"],["20230101000000","example.com/page","200"]]"#;
        let hits = parse_wayback(body).expect("cdx ok");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].title, "Wayback snapshot of example.com/page");
        assert_eq!(
            hits[0].url,
            "https://web.archive.org/web/20230101000000/example.com/page"
        );
        assert!(hits[0].snippet.contains("HTTP 200"));
        // Not JSON, or no header row: an honest failure, not an empty list.
        assert!(parse_wayback("nope").is_err());
        assert!(parse_wayback(r#"[["x"],["y"]]"#).is_err());
    }

    #[test]
    fn wikipedia_language_codes_name_their_wiki() {
        assert_eq!(Wikipedia::new("ZH").lang, "zh");
        assert_eq!(Wikipedia::new("zh").id(), "wikipedia:zh");
        assert_eq!(Wikipedia::new("en").id(), "wikipedia");
        // A non-language token falls back to the default wiki, never a junk host.
        assert_eq!(Wikipedia::new("工具").lang, "en");
        assert_eq!(Wikipedia::new("").lang, "en");
    }

    #[test]
    fn adapters_register_as_engines_and_unknown_names_are_reported() {
        let (engines, problems) = from_spec("arxiv,github,wikipedia:zh,crossref,wayback,ddg");
        assert!(problems.is_empty(), "{problems:?}");
        let ids: Vec<String> = engines.iter().map(|e| e.id()).collect();
        assert_eq!(
            ids,
            [
                "arxiv",
                "github",
                "wikipedia:zh",
                "crossref",
                "wayback",
                "ddg"
            ]
        );
        let (_, problems) = from_spec("arxiv,bogus");
        assert!(problems.len() == 1 && problems[0].contains("unknown engine"));
    }
}
