//! Deduplication identity for result URLs.
//!
//! Engines rarely spell one page the same way: one wraps it in a tracking
//! redirect, another appends `utm_*` or a `#section` anchor, a third links the
//! `/en/` localized twin. [`url_key`] turns a raw result URL into the identity
//! fusion merges on, plus the cleaned URL the model is shown.
//!
//! Identity keeps everything that can change the response — scheme (http and
//! https stay distinct), host, port, path and query *case* — and drops only
//! what is known not to.

use reqwest::Url;

/// Query parameters naming the campaign or the click, never the page.
const TRACKING_PARAMS: [&str; 10] = [
    "fbclid", "gclid", "dclid", "msclkid", "yclid", "mc_cid", "mc_eid", "igshid", "ref", "source",
];
/// The `utm_*` family keeps growing, so it is matched by prefix.
const TRACKING_PREFIX: &str = "utm_";
/// Directory index files: `/page/index.html` and `/page/` are one resource.
const INDEX_FILES: [&str; 3] = ["index.html", "index.htm", "index.php"];

/// The 184 ISO 639-1 language codes, sorted for `binary_search`. Anchoring on
/// the standard keeps ordinary two-letter path segments such as `/go/` or
/// `/in/` from passing as locales.
const ISO_639_1: [&str; 184] = [
    "aa", "ab", "ae", "af", "ak", "am", "an", "ar", "as", "av", "ay", "az", "ba", "be", "bg", "bh",
    "bi", "bm", "bn", "bo", "br", "bs", "ca", "ce", "ch", "co", "cr", "cs", "cu", "cv", "cy", "da",
    "de", "dv", "dz", "ee", "el", "en", "eo", "es", "et", "eu", "fa", "ff", "fi", "fj", "fo", "fr",
    "fy", "ga", "gd", "gl", "gn", "gu", "gv", "ha", "he", "hi", "ho", "hr", "ht", "hu", "hy", "hz",
    "ia", "id", "ie", "ig", "ii", "ik", "io", "is", "it", "iu", "ja", "jv", "ka", "kg", "ki", "kj",
    "kk", "kl", "km", "kn", "ko", "kr", "ks", "ku", "kv", "kw", "ky", "la", "lb", "lg", "li", "ln",
    "lo", "lt", "lu", "lv", "mg", "mh", "mi", "mk", "ml", "mn", "mr", "ms", "mt", "my", "na", "nb",
    "nd", "ne", "ng", "nl", "nn", "no", "nr", "nv", "ny", "oc", "oj", "om", "or", "os", "pa", "pi",
    "pl", "ps", "pt", "qu", "rm", "rn", "ro", "ru", "rw", "sa", "sc", "sd", "se", "sg", "si", "sk",
    "sl", "sm", "sn", "so", "sq", "sr", "ss", "st", "su", "sv", "sw", "ta", "te", "tg", "th", "ti",
    "tk", "tl", "tn", "to", "tr", "ts", "tt", "tw", "ty", "ug", "uk", "ur", "uz", "ve", "vi", "vo",
    "wa", "wo", "xh", "yi", "yo", "za", "zh", "zu",
];

/// Identity of one result URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UrlKey {
    exact: String,
    /// `(identity without the locale segment, normalized BCP 47 tag)`. Present
    /// only when the path starts with a locale.
    locale: Option<(String, String)>,
    display: String,
}

impl UrlKey {
    /// Identity with the path as given: this is what identical spellings of
    /// one page share.
    pub(crate) fn exact(&self) -> &str {
        &self.exact
    }

    /// Identity and locale tag for the localized-twin merge, if any.
    pub(crate) fn locale(&self) -> Option<(&str, &str)> {
        self.locale
            .as_ref()
            .map(|(folded, tag)| (folded.as_str(), tag.as_str()))
    }

    /// The engine's URL minus tracking parameters and fragment: what the model
    /// is shown and may hand back to `web_fetch`. Path, locale, slash and
    /// scheme are left exactly as the engine reported them, because those are
    /// the parts a server can be strict about.
    pub(crate) fn display(&self) -> &str {
        &self.display
    }
}

/// Build the [`UrlKey`] of a raw result URL, or `None` when it is not a
/// fetchable http(s) URL. Callers skip such results without letting them take
/// up a rank.
pub(crate) fn url_key(raw: &str) -> Option<UrlKey> {
    let mut url = Url::parse(raw).ok()?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return None;
    }
    // A fragment never reaches the server.
    url.set_fragment(None);

    let kept = url.query().map(kept_pairs).unwrap_or_else(Vec::new);
    let identity_query = sorted_query(&kept);
    let display_query = joined(&kept);

    let (exact_path, locale) = normalize_path(url.path());

    let mut identity = url.clone();
    identity.set_path(&exact_path);
    identity.set_query(identity_query.as_deref());

    let locale = locale.map(|(folded_path, tag)| {
        let mut folded = url.clone();
        folded.set_path(&folded_path);
        folded.set_query(identity_query.as_deref());
        (folded.to_string(), tag)
    });

    url.set_query(display_query.as_deref());
    Some(UrlKey {
        exact: identity.to_string(),
        locale,
        display: url.to_string(),
    })
}

/// The query pairs that survive, in the engine's order.
fn kept_pairs(query: &str) -> Vec<&str> {
    query
        .split('&')
        .filter(|pair| !pair.is_empty() && !is_tracking(pair))
        .collect()
}

/// Whether one `key=value` pair is campaign tracking. Keys are compared
/// case-insensitively: `UTM_Source` is as disposable as `utm_source`.
fn is_tracking(pair: &str) -> bool {
    let key = pair.split('=').next().unwrap_or(pair);
    let key = key.to_ascii_lowercase();
    key.starts_with(TRACKING_PREFIX) || TRACKING_PARAMS.contains(&key.as_str())
}

/// Identity ignores pair order (`?a=1&b=2` is `?b=2&a=1`); sorting whole pairs
/// also settles repeated keys (`?tag=a&tag=b`) the same way on both sides.
fn sorted_query(pairs: &[&str]) -> Option<String> {
    let mut sorted = pairs.to_vec();
    sorted.sort_unstable();
    joined(&sorted)
}

/// The surviving pairs as a query string, without the leading `?` that
/// [`Url::set_query`] adds itself.
fn joined(pairs: &[&str]) -> Option<String> {
    (!pairs.is_empty()).then(|| pairs.join("&"))
}

/// Whether two distinct keys name the same page: the page without a locale
/// and any one of its localized twins, or two spellings of the same locale.
/// Two different locales are two documents and never merge.
pub(crate) fn twins(a: &UrlKey, b: &UrlKey) -> bool {
    if a.exact() == b.exact() {
        return true;
    }
    match (a.locale(), b.locale()) {
        (None, None) => false,
        (Some((folded, _)), None) => folded == b.exact(),
        (None, Some((folded, _))) => folded == a.exact(),
        (Some((a_folded, a_tag)), Some((b_folded, b_tag))) => {
            a_folded == b_folded && a_tag == b_tag
        }
    }
}

/// Returns the identity path and, when the path starts with a locale segment,
/// the path without it (normalized the same way) plus the normalized tag.
fn normalize_path(path: &str) -> (String, Option<(String, String)>) {
    let path = strip_index_file(path);
    let locale = strip_locale(path).map(|(folded, tag)| (strip_trailing_slash(&folded), tag));
    (strip_trailing_slash(path), locale)
}

/// `/page/index.html` and `/page/` resolve to the same bytes on virtually
/// every server. The filename must be a whole segment: `/docs/reindex.html`
/// only ends like one.
fn strip_index_file(path: &str) -> &str {
    for index in INDEX_FILES {
        if let Some(directory) = path.strip_suffix(index) {
            if directory.ends_with('/') {
                return directory;
            }
        }
    }
    path
}

/// Drop a leading locale segment (`/en-US/docs` becomes `/docs`). A bare
/// `/en` is left alone: without a following path there is nothing that says
/// "prefix" rather than an ordinary page.
fn strip_locale(path: &str) -> Option<(String, String)> {
    let rest = path.strip_prefix('/')?;
    let (segment, remainder) = rest.split_once('/')?;
    let tag = locale_tag(segment)?;
    Some((format!("/{remainder}"), tag))
}

/// BCP 47 shape with an ISO 639-1 language: `en`, `en-US`, `pt_BR`,
/// `zh-Hans`, `es-419`. Subtags are matched case-insensitively and returned
/// lowercased with `-` separators, so `en_US` and `en-us` are one locale.
fn locale_tag(segment: &str) -> Option<String> {
    let language = segment
        .get(..2)
        .filter(|letters| letters.bytes().all(|b| b.is_ascii_alphabetic()))?
        .to_ascii_lowercase();
    if ISO_639_1.binary_search(&language.as_str()).is_err() {
        return None;
    }

    let mut tag = language;
    // `get(2..)` yields `Some("")` for a bare language, which is not a tail.
    if let Some(tail) = segment.get(2..).filter(|tail| !tail.is_empty()) {
        let separator = *tail.as_bytes().first()?;
        if !matches!(separator, b'-' | b'_') {
            return None;
        }
        for subtag in tail[1..].split(['-', '_']) {
            if !is_subtag(subtag) {
                return None;
            }
            tag.push('-');
            tag.push_str(&subtag.to_ascii_lowercase());
        }
    }
    Some(tag)
}

/// Region: two letters or three digits. Script: four letters.
fn is_subtag(subtag: &str) -> bool {
    let bytes = subtag.as_bytes();
    match bytes.len() {
        2 => bytes.iter().all(|b| b.is_ascii_alphabetic()),
        3 => bytes.iter().all(|b| b.is_ascii_digit()),
        4 => bytes.iter().all(|b| b.is_ascii_alphabetic()),
        _ => false,
    }
}

/// `/page/` and `/page` are one resource; the root keeps its slash.
fn strip_trailing_slash(path: &str) -> String {
    match path.strip_suffix('/').filter(|shorter| !shorter.is_empty()) {
        Some(shorter) => shorter.to_string(),
        None => path.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::{locale_tag, url_key};
    use crate::web::decode_ddg_redirect;

    fn exact(raw: &str) -> String {
        url_key(raw).expect("key").exact().to_string()
    }

    fn assert_same(left: &str, right: &str) {
        assert_eq!(exact(left), exact(right), "{left} vs {right}");
    }

    fn assert_distinct(left: &str, right: &str) {
        assert_ne!(exact(left), exact(right), "{left} vs {right}");
    }

    #[test]
    fn tracking_parameters_do_not_change_identity() {
        let plain = "https://example.com/doc?id=7";
        assert_same(
            plain,
            "https://example.com/doc?id=7&utm_source=twitter&utm_campaign=launch",
        );
        assert_same(plain, "https://example.com/doc?id=7&UTM_Medium=social");
        for parameter in [
            "fbclid=abc",
            "gclid=abc",
            "dclid=abc",
            "msclkid=abc",
            "yclid=abc",
            "mc_cid=abc",
            "mc_eid=abc",
            "igshid=abc",
            "ref=newsletter",
            "source=rss",
        ] {
            assert_same(plain, &format!("https://example.com/doc?{parameter}&id=7"));
        }
    }

    #[test]
    fn fragment_trailing_slash_and_index_file_fold_away() {
        assert_same(
            "https://example.com/doc#section-2",
            "https://example.com/doc",
        );
        assert_same("https://example.com/doc/", "https://example.com/doc");
        assert_same(
            "https://example.com/doc/index.html",
            "https://example.com/doc",
        );
        assert_same(
            "https://example.com/doc/index.htm?a=1",
            "https://example.com/doc?a=1",
        );
        assert_same("https://example.com/index.php", "https://example.com/");
        // Only a whole path segment: this is a page of its own.
        assert_distinct(
            "https://example.com/docs/reindex.html",
            "https://example.com/docs/re",
        );
        // A lone trailing `?` is an empty query.
        assert_same("https://example.com/doc?", "https://example.com/doc");
    }

    #[test]
    fn host_case_and_pair_order_fold_away() {
        assert_same("HTTPS://Example.COM:443/Doc", "https://example.com/Doc");
        assert_same(
            "https://example.com/?z=1&a=2",
            "https://example.com/?a=2&z=1",
        );
    }

    #[test]
    fn case_sensitive_parts_stay_distinct() {
        assert_distinct(
            "https://example.com/RustBook",
            "https://example.com/rustbook",
        );
        assert_distinct(
            "https://example.com/?q=RustBook",
            "https://example.com/?q=rustbook",
        );
        // Tracking is matched case-insensitively, ordinary parameters are not.
        assert_distinct("https://example.com/?Id=7", "https://example.com/?id=7");
    }

    #[test]
    fn scheme_and_www_stay_distinct() {
        assert_distinct("http://example.com/doc", "https://example.com/doc");
        assert_distinct("https://www.example.com/doc", "https://example.com/doc");
    }

    #[test]
    fn unfetchable_urls_have_no_key() {
        for raw in [
            "not a url",
            "javascript:void(0)",
            "data:text/plain,hello",
            "ftp://example.com/doc",
            "/relative/path",
            "//example.com/no-scheme",
            "mailto:someone@example.com",
        ] {
            assert!(url_key(raw).is_none(), "{raw} must not get a key");
        }
    }

    #[test]
    fn iso_table_is_complete_and_sorted() {
        // `binary_search` needs this; a code pasted out of order would silently
        // make its locale look like an ordinary path segment.
        assert_eq!(super::ISO_639_1.len(), 184);
        assert!(super::ISO_639_1.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(super::ISO_639_1.contains(&"zh") && super::ISO_639_1.contains(&"en"));
        assert!(!super::ISO_639_1.contains(&"go"));
    }

    #[test]
    fn iso_language_prefix_is_a_locale() {
        for (path, tag) in [
            ("/en/docs", "en"),
            ("/en-US/docs", "en-us"),
            ("/en_US/docs", "en-us"),
            ("/zh-Hans/docs", "zh-hans"),
            ("/zh_Hant_TW/docs", "zh-hant-tw"),
            ("/pt-BR/", "pt-br"),
            ("/es-419/docs", "es-419"),
        ] {
            let key = url_key(&format!("https://example.com{path}")).expect("key");
            assert_eq!(key.locale().map(|(_, tag)| tag), Some(tag), "{path}");
        }
    }

    #[test]
    fn ordinary_two_letter_segments_are_not_locales() {
        // `/go` and `/in` are not ISO 639-1; the roadmap calls out `/go`.
        for path in [
            "/go/website",
            "/go",
            "/in/jane-doe",
            "/us/careers",
            "/jobs",
            "/docs",
            "/en",           // bare: nothing marks it as a prefix
            "/en-US",        // bare
            "/english/docs", // three letters
            "/en-USabc/docs",
            "/zh-/docs",
        ] {
            let key = url_key(&format!("https://example.com{path}")).expect("key");
            assert!(key.locale().is_none(), "{path} is not a locale prefix");
        }
        assert!(locale_tag("zz").is_none(), "not on the ISO list");
    }

    #[test]
    fn locale_prefix_folds_to_the_unprefixed_page() {
        let key = url_key("https://rust-lang.org/en-US/learn?utm_source=x").expect("key");
        assert_eq!(
            key.locale().map(|(folded, _)| folded),
            Some("https://rust-lang.org/learn")
        );
        let key = url_key("https://example.com/en-US/page/index.html").expect("key");
        assert_eq!(
            key.locale().map(|(folded, _)| folded),
            Some("https://example.com/page")
        );
        // The folded identity keeps scheme, host and query case.
        let key = url_key("https://Example.com/en/docs?Q=A").expect("key");
        assert_eq!(
            key.locale().map(|(folded, _)| folded),
            Some("https://example.com/docs?Q=A")
        );
        // ...and is normalized exactly like the identity it must match.
        let key = url_key("https://example.com/en-US/learn/?Q=A#x").expect("key");
        assert_eq!(
            key.locale().map(|(folded, _)| folded.to_string()),
            Some(exact("https://example.com/learn?Q=A")),
            "a trailing slash on one side must not hide the twin"
        );
    }

    #[test]
    fn display_url_is_the_engine_url_minus_tracking_and_fragment() {
        let key = url_key("https://example.com/en-US/doc/?id=7#top").expect("key");
        assert_eq!(key.display(), "https://example.com/en-US/doc/?id=7");
        // The encoding of surviving pairs is the engine's own.
        let key = url_key("https://example.com/s?q=a%2Fb+c&utm_source=x").expect("key");
        assert_eq!(key.display(), "https://example.com/s?q=a%2Fb+c");
        let key = url_key("https://example.com/doc?utm_source=x#top").expect("key");
        assert_eq!(key.display(), "https://example.com/doc");
    }

    #[test]
    fn ddg_redirect_variants_compare_equal_after_expansion() {
        // The same page reached through DuckDuckGo's wrapper with and without
        // the wrapper's own `rut` parameter, plus an anchored direct link.
        let wrapped = decode_ddg_redirect(
            "//duckduckgo.com/l/?uddg=https%3A%2F%2Fexample.com%2Fdoc%3Futm_source%3Dddg&rut=abc",
        );
        let direct = "https://example.com/doc#intro";
        assert_eq!(
            url_key(&wrapped).expect("key").exact(),
            url_key(direct).expect("key").exact()
        );
    }
}
