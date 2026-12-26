//! URL-to-feed discovery pipeline with platform transforms, HTML `<link>` extraction, and path probing.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use scraper::{Html, Selector};
use thiserror::Error;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use url::Url;

use crate::domain::{FeedTitle, FeedUrl, ParseUrlError, UnixMillis};
use crate::fetch::{FeedFetchOutcome, FeedFormat, FeedHttpClient, FetchFeedError, parse_feed};

const FALLBACK_PATHS: &[&str] = &[
    "/feed",
    "/rss",
    "/rss.xml",
    "/atom.xml",
    "/feed.xml",
    "/index.xml",
    "/feed.json",
];

const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
const PROBE_CONCURRENCY: usize = 6;

const FEED_MIME_TYPES: &[&str] = &[
    "application/rss+xml",
    "application/atom+xml",
    "application/feed+json",
    "application/json",
];

const GITHUB_RESERVED_ROOTS: &[&str] = &[
    "explore",
    "features",
    "issues",
    "login",
    "marketplace",
    "notifications",
    "orgs",
    "pulls",
    "search",
    "settings",
    "signup",
    "sponsors",
    "topics",
    "users",
];

/// A validated feed candidate returned by [`discover_feeds`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredFeed {
    /// Canonical feed URL (following permanent redirects when observed).
    pub url: FeedUrl,
    /// Discovered feed title (from the parsed feed or `<link title="...">`).
    pub title: FeedTitle,
    /// Detected syndication format.
    pub format: FeedFormat,
}

/// Error returned when feed discovery fails.
#[derive(Debug, Error)]
pub enum DiscoverFeedsError {
    /// Input string was not a valid HTTP/HTTPS URL.
    #[error(transparent)]
    InvalidUrl(#[from] ParseUrlError),
    /// Fetching the target URL failed before discovery could inspect HTML or XML.
    #[error(transparent)]
    Fetch(#[from] FetchFeedError),
    /// No valid RSS, Atom, or JSON Feed could be discovered from the input URL.
    #[error("no RSS, Atom, or JSON feed found at '{url}'")]
    NoFeedsFound {
        /// Normalized input URL.
        url: String,
    },
}

/// Transforms known platform URLs (`YouTube`, Reddit, GitHub) into direct feed candidates.
///
/// `YouTube` `/@handle` pages require fetching HTML first; use [`extract_youtube_channel_id`]
/// on the fetched page body to synthesize that feed URL.
#[must_use]
pub fn transform_known_platform_urls(url: &FeedUrl) -> Vec<FeedUrl> {
    let parsed = url.as_url();
    let Some(host) = parsed.host_str().map(str::to_ascii_lowercase) else {
        return Vec::new();
    };

    if matches!(
        host.as_str(),
        "youtube.com" | "www.youtube.com" | "m.youtube.com"
    ) {
        return transform_youtube_url(parsed);
    }

    if matches!(
        host.as_str(),
        "reddit.com" | "www.reddit.com" | "old.reddit.com" | "new.reddit.com"
    ) {
        return transform_reddit_url(parsed);
    }

    if matches!(host.as_str(), "github.com" | "www.github.com") {
        return transform_github_url(parsed);
    }

    Vec::new()
}

fn transform_youtube_url(url: &Url) -> Vec<FeedUrl> {
    let segments: Vec<&str> = url.path().split('/').filter(|s| !s.is_empty()).collect();

    if let ["channel", channel_id] = segments.as_slice()
        && is_valid_youtube_channel_id(channel_id)
    {
        return FeedUrl::parse(&format!(
            "https://www.youtube.com/feeds/videos.xml?channel_id={channel_id}"
        ))
        .into_iter()
        .collect();
    }

    if let ["playlist"] = segments.as_slice()
        && let Some((_, list_id)) = url
            .query_pairs()
            .find(|(k, v)| k == "list" && !v.trim().is_empty())
    {
        return FeedUrl::parse(&format!(
            "https://www.youtube.com/feeds/videos.xml?playlist_id={}",
            list_id.trim()
        ))
        .into_iter()
        .collect();
    }

    Vec::new()
}

fn is_youtube_handle_url(url: &Url) -> bool {
    let Some(host) = url.host_str().map(str::to_ascii_lowercase) else {
        return false;
    };
    if !matches!(
        host.as_str(),
        "youtube.com" | "www.youtube.com" | "m.youtube.com"
    ) {
        return false;
    }
    url.path()
        .split('/')
        .find(|s| !s.is_empty())
        .is_some_and(|seg| seg.starts_with('@') && seg.len() > 1)
}

fn is_valid_youtube_channel_id(id: &str) -> bool {
    id.starts_with("UC")
        && id.len() >= 10
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Extracts a `YouTube` channel ID (`UC...`) from a `YouTube` channel/handle HTML page.
#[must_use]
pub fn extract_youtube_channel_id(html: &str) -> Option<String> {
    let document = Html::parse_document(html);

    if let Ok(meta_sel) = Selector::parse(r#"meta[itemprop="identifier"][content]"#)
        && let Some(content) = document
            .select(&meta_sel)
            .find_map(|el| el.value().attr("content"))
            .filter(|id| is_valid_youtube_channel_id(id))
    {
        return Some(content.to_owned());
    }

    if let Ok(canonical_sel) = Selector::parse(r#"link[rel="canonical"][href]"#)
        && let Some(id) = document
            .select(&canonical_sel)
            .filter_map(|el| el.value().attr("href"))
            .filter_map(|href| href.split("/channel/").nth(1))
            .map(|rest| rest.split(['/', '?', '#']).next().unwrap_or(rest))
            .find(|id| is_valid_youtube_channel_id(id))
    {
        return Some(id.to_owned());
    }

    for marker in [r#""channelId":""#, r#""externalId":""#] {
        if let Some(rest) = html.split(marker).nth(1)
            && let Some(id) = rest.split('"').next()
            && is_valid_youtube_channel_id(id)
        {
            return Some(id.to_owned());
        }
    }

    None
}

fn has_extension_ci(value: &str, extensions: &[&str]) -> bool {
    std::path::Path::new(value).extension().is_some_and(|ext| {
        extensions
            .iter()
            .any(|target| ext.eq_ignore_ascii_case(target))
    })
}

fn transform_reddit_url(url: &Url) -> Vec<FeedUrl> {
    let path = url.path().trim_end_matches('/');
    if has_extension_ci(path, &["rss", "xml", "json"]) {
        return Vec::new();
    }

    let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    let is_feedable = matches!(
        segments.as_slice(),
        ["r" | "user" | "u", name] if !name.is_empty()
    );
    if !is_feedable {
        return Vec::new();
    }

    let mut rss_url = url.clone();
    rss_url.set_path(&format!("{path}.rss"));
    rss_url.set_fragment(None);
    FeedUrl::parse(rss_url.as_str()).into_iter().collect()
}

fn transform_github_url(url: &Url) -> Vec<FeedUrl> {
    let segments: Vec<&str> = url.path().split('/').filter(|s| !s.is_empty()).collect();
    let [owner, repo] = segments.as_slice() else {
        return Vec::new();
    };
    if owner.is_empty()
        || repo.is_empty()
        || has_extension_ci(repo, &["atom"])
        || GITHUB_RESERVED_ROOTS
            .iter()
            .any(|reserved| owner.eq_ignore_ascii_case(reserved))
    {
        return Vec::new();
    }

    let repo_clean = repo.strip_suffix(".git").unwrap_or(repo);
    [
        format!("https://github.com/{owner}/{repo_clean}/releases.atom"),
        format!("https://github.com/{owner}/{repo_clean}/commits.atom"),
    ]
    .into_iter()
    .filter_map(|candidate| FeedUrl::parse(&candidate).ok())
    .collect()
}

/// Extracts `<link rel="alternate">` feed candidates from HTML, resolving relative `href`s
/// against `base_url` and deduplicating by canonical [`FeedUrl`].
#[must_use]
pub fn extract_html_feed_links(html: &str, base_url: &Url) -> Vec<(FeedUrl, Option<FeedTitle>)> {
    let Ok(selector) = Selector::parse("link[href]") else {
        return Vec::new();
    };
    let document = Html::parse_document(html);
    let mut seen = HashSet::new();
    let mut results = Vec::new();

    for element in document.select(&selector) {
        let value = element.value();
        let is_alternate = value.attr("rel").is_some_and(|rel| {
            rel.split_ascii_whitespace()
                .any(|token| token.eq_ignore_ascii_case("alternate"))
        });
        if !is_alternate {
            continue;
        }

        let is_feed_mime = value.attr("type").is_some_and(|raw_type| {
            let mime = raw_type
                .split(';')
                .next()
                .unwrap_or(raw_type)
                .trim()
                .to_ascii_lowercase();
            FEED_MIME_TYPES.contains(&mime.as_str())
        });
        if !is_feed_mime {
            continue;
        }

        let Some(href) = value.attr("href").map(str::trim).filter(|h| !h.is_empty()) else {
            continue;
        };
        let Ok(joined) = base_url.join(href) else {
            continue;
        };
        let Ok(feed_url) = FeedUrl::parse(joined.as_str()) else {
            continue;
        };
        if !seen.insert(feed_url.clone()) {
            continue;
        }

        let title = value.attr("title").and_then(|t| FeedTitle::parse(t).ok());
        results.push((feed_url, title));
    }

    results
}

/// Discovers one or more valid RSS, Atom, or JSON Feeds from any user-supplied URL.
///
/// Pipeline order:
/// 1. Normalize input with [`FeedUrl::parse_user_input`].
/// 2. Apply known platform transforms (`YouTube`, Reddit, GitHub).
/// 3. Fetch the normalized URL and check if it parses directly as a feed.
/// 4. Parse HTML `<link rel="alternate">` tags from the fetched document and validate candidates.
/// 5. If no valid `<link>` feeds were found, probe common fallback paths concurrently.
///
/// # Errors
/// Returns [`DiscoverFeedsError`] if the URL is invalid, the initial fetch fails, or no
/// valid feed candidates are discovered.
pub async fn discover_feeds(
    client: &FeedHttpClient,
    raw_input: &str,
) -> Result<Vec<DiscoveredFeed>, DiscoverFeedsError> {
    let input_url = FeedUrl::parse_user_input(raw_input)?;

    let platform_candidates = transform_known_platform_urls(&input_url);
    if !platform_candidates.is_empty() {
        let verified = verify_candidates(
            client,
            platform_candidates.into_iter().map(|u| (u, None)).collect(),
            client.config().timeout,
        )
        .await;
        if !verified.is_empty() {
            return Ok(verified);
        }
    }

    let fetched = match client.fetch_feed(&input_url, None, None).await? {
        FeedFetchOutcome::Updated(feed) => feed,
        FeedFetchOutcome::NotModified { .. } => {
            return Err(DiscoverFeedsError::NoFeedsFound {
                url: input_url.as_str().to_owned(),
            });
        }
    };

    let effective_url = fetched.canonical_url();
    if let Ok(parsed) = parse_feed(&fetched.bytes, effective_url, fetched.fetched_at) {
        return Ok(vec![DiscoveredFeed {
            url: effective_url.clone(),
            title: parsed.title,
            format: parsed.format,
        }]);
    }

    let html = String::from_utf8_lossy(&fetched.bytes);

    if is_youtube_handle_url(fetched.final_url.as_url())
        && let Some(channel_id) = extract_youtube_channel_id(&html)
        && let Ok(yt_feed_url) = FeedUrl::parse(&format!(
            "https://www.youtube.com/feeds/videos.xml?channel_id={channel_id}"
        ))
    {
        let verified =
            verify_candidates(client, vec![(yt_feed_url, None)], client.config().timeout).await;
        if !verified.is_empty() {
            return Ok(verified);
        }
    }

    let html_candidates = extract_html_feed_links(&html, fetched.final_url.as_url());
    if !html_candidates.is_empty() {
        let verified = verify_candidates(client, html_candidates, client.config().timeout).await;
        if !verified.is_empty() {
            return Ok(verified);
        }
    }

    let fallback_candidates = build_fallback_urls(fetched.final_url.as_url());
    let fallback_verified = verify_candidates(
        client,
        fallback_candidates.into_iter().map(|u| (u, None)).collect(),
        PROBE_TIMEOUT,
    )
    .await;

    if fallback_verified.is_empty() {
        Err(DiscoverFeedsError::NoFeedsFound {
            url: input_url.as_str().to_owned(),
        })
    } else {
        Ok(fallback_verified)
    }
}

fn build_fallback_urls(base: &Url) -> Vec<FeedUrl> {
    let mut seen = HashSet::new();
    FALLBACK_PATHS
        .iter()
        .filter_map(|path| base.join(path).ok())
        .filter_map(|url| FeedUrl::parse(url.as_str()).ok())
        .filter(|url| seen.insert(url.clone()))
        .collect()
}

async fn verify_candidates(
    client: &FeedHttpClient,
    candidates: Vec<(FeedUrl, Option<FeedTitle>)>,
    timeout: Duration,
) -> Vec<DiscoveredFeed> {
    let semaphore = Arc::new(Semaphore::new(PROBE_CONCURRENCY));
    let mut tasks = JoinSet::new();

    for (index, (url, hint_title)) in candidates.into_iter().enumerate() {
        let client = client.clone();
        let sem = Arc::clone(&semaphore);
        tasks.spawn(async move {
            // Skip individual discovery probe failures so valid sibling candidates succeed.
            let _permit = sem.acquire_owned().await.ok()?;
            let outcome = client.fetch_feed_with_timeout(&url, timeout).await.ok()?;
            let FeedFetchOutcome::Updated(fetched) = outcome else {
                return None;
            };
            let canonical = fetched.canonical_url();
            let parsed = parse_feed(&fetched.bytes, canonical, UnixMillis::now()).ok()?;
            let title = hint_title.unwrap_or(parsed.title);
            Some((
                index,
                DiscoveredFeed {
                    url: canonical.clone(),
                    title,
                    format: parsed.format,
                },
            ))
        });
    }

    let mut found = Vec::new();
    while let Some(res) = tasks.join_next().await {
        if let Ok(Some(item)) = res {
            found.push(item);
        }
    }
    found.sort_by_key(|(idx, _)| *idx);

    let mut seen = HashSet::new();
    found
        .into_iter()
        .map(|(_, feed)| feed)
        .filter(|feed| seen.insert(feed.url.clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transforms_youtube_reddit_and_github_urls() {
        let Ok(yt_ch) = FeedUrl::parse("https://www.youtube.com/channel/UC_x5XG1OV2P6uZZ5FSM9Ttw")
        else {
            panic!("YouTube channel URL should parse");
        };
        let transformed = transform_known_platform_urls(&yt_ch);
        assert_eq!(
            transformed.iter().map(FeedUrl::as_str).collect::<Vec<_>>(),
            vec!["https://www.youtube.com/feeds/videos.xml?channel_id=UC_x5XG1OV2P6uZZ5FSM9Ttw"]
        );

        let Ok(yt_pl) = FeedUrl::parse("https://www.youtube.com/playlist?list=PL12345") else {
            panic!("YouTube playlist URL should parse");
        };
        assert_eq!(
            transform_known_platform_urls(&yt_pl)
                .iter()
                .map(FeedUrl::as_str)
                .collect::<Vec<_>>(),
            vec!["https://www.youtube.com/feeds/videos.xml?playlist_id=PL12345"]
        );

        let Ok(reddit_sub) = FeedUrl::parse("https://www.reddit.com/r/rust/") else {
            panic!("Reddit subreddit URL should parse");
        };
        assert_eq!(
            transform_known_platform_urls(&reddit_sub)
                .iter()
                .map(FeedUrl::as_str)
                .collect::<Vec<_>>(),
            vec!["https://www.reddit.com/r/rust.rss"]
        );

        let Ok(reddit_user) = FeedUrl::parse("https://old.reddit.com/user/spez") else {
            panic!("Reddit user URL should parse");
        };
        assert_eq!(
            transform_known_platform_urls(&reddit_user)
                .iter()
                .map(FeedUrl::as_str)
                .collect::<Vec<_>>(),
            vec!["https://old.reddit.com/user/spez.rss"]
        );

        let Ok(gh_repo) = FeedUrl::parse("https://github.com/rust-lang/rust") else {
            panic!("GitHub repo URL should parse");
        };
        assert_eq!(
            transform_known_platform_urls(&gh_repo)
                .iter()
                .map(FeedUrl::as_str)
                .collect::<Vec<_>>(),
            vec![
                "https://github.com/rust-lang/rust/releases.atom",
                "https://github.com/rust-lang/rust/commits.atom",
            ]
        );

        let Ok(gh_reserved) = FeedUrl::parse("https://github.com/explore/rust") else {
            panic!("GitHub reserved URL should parse");
        };
        assert_eq!(transform_known_platform_urls(&gh_reserved), Vec::new());
    }

    #[test]
    fn extracts_youtube_channel_id_from_meta_and_json() {
        let meta_html = r#"<html><head><meta itemprop="identifier" content="UC_x5XG1OV2P6uZZ5FSM9Ttw"></head></html>"#;
        assert_eq!(
            extract_youtube_channel_id(meta_html).as_deref(),
            Some("UC_x5XG1OV2P6uZZ5FSM9Ttw")
        );

        let script_html = r#"<script>var yt = {"channelId":"UC_abc1234567890"};</script>"#;
        assert_eq!(
            extract_youtube_channel_id(script_html).as_deref(),
            Some("UC_abc1234567890")
        );
    }

    #[test]
    fn extracts_and_deduplicates_html_feed_links() {
        let html = r#"
        <html><head>
          <link rel="alternate" type="application/rss+xml" title="Main RSS" href="/feed.xml">
          <link rel="ALTERNATE" type="application/atom+xml; charset=utf-8" title="Atom" href="atom.xml">
          <link rel="alternate" type="application/feed+json" href="https://example.com/feed.json">
          <link rel="alternate" type="application/rss+xml" title="Duplicate" href="https://example.com/feed.xml">
          <link rel="stylesheet" type="text/css" href="/style.css">
        </head></html>"#;

        let Ok(base) = Url::parse("https://example.com/blog/") else {
            panic!("base URL should parse");
        };
        let links = extract_html_feed_links(html, &base);
        assert_eq!(links.len(), 3);
        assert_eq!(links[0].0.as_str(), "https://example.com/feed.xml");
        assert_eq!(links[0].1.as_ref().map(FeedTitle::as_str), Some("Main RSS"));
        assert_eq!(links[1].0.as_str(), "https://example.com/blog/atom.xml");
        assert_eq!(links[1].1.as_ref().map(FeedTitle::as_str), Some("Atom"));
        assert_eq!(links[2].0.as_str(), "https://example.com/feed.json");
        assert_eq!(links[2].1, None);
    }
}
