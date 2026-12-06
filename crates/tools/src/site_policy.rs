//! Site policy (KI-009, §38 定案一): a compiled-in list of hosts whose pages
//! `web_fetch` cannot read — anti-bot walls (robots / 403 / login) and
//! JS-rendered shells (200 with no text). Search drops their links before
//! fusion and fetch refuses them before robots, the cache, or any request is
//! spent, so the model learns "look elsewhere" in one step instead of
//! burning turns on pages that answer 403.
//!
//! Zero dependencies and no public-suffix list: an entry carries its own
//! scope, because host matching is "equal to the entry or ends with
//! `.` + entry". `zhihu.com` covers `www.zhihu.com` and `zhuanlan.zhihu.com`
//! without covering `notzhihu.com`; `mp.weixin.qq.com` covers exactly one
//! host. `HEARTFLOW_WEB_BLOCKED_SITES` (comma-separated hostnames) adds
//! entries on top of the seed, never removes one.

/// Why a site is on the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BlockedReason {
    /// robots, 403, or a login wall — the site refuses non-browser readers.
    Wall,
    /// The page answers 200 but renders its text only with JavaScript.
    Shell,
}

impl BlockedReason {
    /// The phrase the error and note messages quote.
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Wall => "anti-bot wall",
            Self::Shell => "JS-only shell",
        }
    }
}

/// The seed, from the 2026-12-05 probes recorded in §38. Sites verified
/// readable are deliberately absent (csdn.net, bilibili.com, juejin.cn
/// article pages untested, reddit/x/quora unreachable that day and unverified).
const SEED: [(&str, BlockedReason); 7] = [
    ("zhihu.com", BlockedReason::Wall),
    ("mp.weixin.qq.com", BlockedReason::Wall),
    ("xiaohongshu.com", BlockedReason::Wall),
    ("weibo.com", BlockedReason::Wall),
    ("linkedin.com", BlockedReason::Wall),
    ("douyin.com", BlockedReason::Shell),
    ("toutiao.com", BlockedReason::Wall),
];

/// The env var that adds operator entries: comma-separated hostnames.
pub(crate) const ENV: &str = "HEARTFLOW_WEB_BLOCKED_SITES";

/// Whether `host` is blocked, and by which entry. The entry is the seed
/// hostname or the env entry as written, so a report can say which list entry
/// fired. `host` comes from `Url::host_str()` — already lowercase punycode.
pub(crate) fn blocked(host: &str) -> Option<(String, BlockedReason)> {
    let host = host.to_ascii_lowercase();
    for (entry, reason) in SEED {
        if host_matches_entry(&host, entry) {
            return Some((entry.to_string(), reason));
        }
    }
    let (entries, _) = env_entries();
    for entry in entries {
        if host_matches_entry(&host, &entry) {
            return Some((entry, BlockedReason::Wall));
        }
    }
    None
}

/// Equal to the entry, or a subdomain of it (`.`-boundary, no partial
/// segment matches).
fn host_matches_entry(host: &str, entry: &str) -> bool {
    host == entry
        || host
            .strip_suffix(entry)
            .is_some_and(|prefix| prefix.ends_with('.') && !prefix.is_empty())
}

/// The operator's env entries: the valid ones plus each rejected one, so the
/// search note can name a typo without blocking anything.
pub(crate) fn env_entries() -> (Vec<String>, Vec<String>) {
    let mut valid = Vec::new();
    let mut invalid = Vec::new();
    let raw = std::env::var(ENV).unwrap_or_default();
    for candidate in raw.split(',') {
        let candidate = candidate.trim().to_ascii_lowercase();
        if candidate.is_empty() {
            continue;
        }
        if is_valid_entry(&candidate) {
            if !valid.contains(&candidate) {
                valid.push(candidate);
            }
        } else {
            invalid.push(candidate);
        }
    }
    (valid, invalid)
}

/// A usable entry: at least two dot-separated labels, every label made of
/// `[a-z0-9-]`, and no IP literal (an all-numeric dotted quad, or anything
/// with a colon, which is IPv6 syntax).
fn is_valid_entry(entry: &str) -> bool {
    if entry.contains(':') {
        return false;
    }
    let labels: Vec<&str> = entry.split('.').collect();
    labels.len() >= 2
        && labels.iter().all(|label| {
            !label.is_empty()
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        })
        && !labels
            .iter()
            .all(|label| label.chars().all(|c| c.is_ascii_digit()))
}

#[cfg(test)]
mod tests {
    use super::{blocked, env_entries, is_valid_entry, BlockedReason};

    fn reason_of(host: &str) -> Option<BlockedReason> {
        blocked(host).map(|(_, reason)| reason)
    }

    #[test]
    fn seed_entries_cover_subdomains_but_not_lookalikes() {
        assert_eq!(reason_of("zhihu.com"), Some(BlockedReason::Wall));
        assert_eq!(reason_of("www.zhihu.com"), Some(BlockedReason::Wall));
        assert_eq!(reason_of("zhuanlan.zhihu.com"), Some(BlockedReason::Wall));
        assert_eq!(reason_of("notzhihu.com"), None, "suffix must land on a dot");
        assert_eq!(reason_of("evil.example/zhihu.com"), None);
    }

    #[test]
    fn single_host_entries_stay_single_host() {
        assert_eq!(reason_of("mp.weixin.qq.com"), Some(BlockedReason::Wall));
        assert_eq!(reason_of("weixin.qq.com"), None);
        assert_eq!(reason_of("qq.com"), None);
    }

    #[test]
    fn shells_are_marked_as_shells() {
        assert_eq!(reason_of("www.douyin.com"), Some(BlockedReason::Shell));
        assert_eq!(reason_of("www.toutiao.com"), Some(BlockedReason::Wall));
    }

    #[test]
    fn env_entries_add_without_touching_the_seed() {
        // The seed must not depend on the environment.
        assert_eq!(reason_of("example.org"), None);
        let (valid, invalid) = env_entries();
        assert!(
            valid.is_empty() && invalid.is_empty(),
            "{valid:?} {invalid:?}"
        );
    }

    #[test]
    fn entry_validation_rejects_ips_and_junk() {
        for good in ["example.org", "www.example.org", "my-doc.example.org"] {
            assert!(is_valid_entry(good), "{good}");
        }
        for bad in [
            "",
            "localhost",
            "127.0.0.1",
            "8.8.8.8",
            "EXAMPLE.com",
            "-bad.example",
            "bad-.example",
            "under_score.example",
            "[::1]",
        ] {
            assert!(!is_valid_entry(bad), "{bad}");
        }
    }

    #[test]
    fn match_lands_on_dot_boundaries_only() {
        assert!(super::host_matches_entry("a.zhihu.com", "zhihu.com"));
        assert!(!super::host_matches_entry("xzhihu.com", "zhihu.com"));
        assert!(!super::host_matches_entry(
            "zhihu.com.evil.example",
            "zhihu.com"
        ));
    }
}
