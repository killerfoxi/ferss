//! Shared in-memory cache for parsed feeds and Readability-extracted article bodies.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::domain::{ArticleUrl, FeedUrl, SanitizedHtml, UnixMillis};
use crate::fetch::ParsedFeed;

/// Default TTL for cached parsed feeds (`5` minutes).
pub const DEFAULT_FEED_CACHE_TTL: Duration = Duration::from_mins(5);

/// Minimum TTL clamp applied to positive upstream `Cache-Control: max-age` values (`30` seconds).
pub const MIN_FEED_CACHE_TTL: Duration = Duration::from_secs(30);

/// Maximum TTL clamp applied to positive upstream `Cache-Control: max-age` values (`15` minutes).
pub const MAX_FEED_CACHE_TTL: Duration = Duration::from_mins(15);

/// Default TTL for cached Readability-extracted articles (`1` hour).
pub const DEFAULT_ARTICLE_CACHE_TTL: Duration = Duration::from_hours(1);

/// Default maximum number of cached parsed feeds.
pub const MAX_CACHED_FEEDS: usize = 128;

/// Default maximum number of cached extracted articles.
pub const MAX_CACHED_ARTICLES: usize = 256;

/// Cached parsed feed payload and upstream HTTP caching metadata shared across users.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedFeedFetch {
    /// Parsed, sanitized syndication feed entries shared without re-parsing XML.
    pub parsed: std::sync::Arc<ParsedFeed>,
    /// Canonical redirect target if the fetch followed a permanent redirect (`301`/`308`).
    pub permanent_redirect: Option<FeedUrl>,
    /// Upstream `ETag` validator, if returned.
    pub etag: Option<String>,
    /// Upstream `Last-Modified` validator, if returned.
    pub last_modified: Option<String>,
    /// Parsed `Cache-Control: max-age=...` directive, if returned.
    pub cache_max_age: Option<Duration>,
    /// Timestamp when the upstream HTTP `200` response was fetched.
    pub fetched_at: UnixMillis,
}

/// Cached Readability-extracted article HTML and plain text shared across users.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedArticle {
    /// Sanitized extracted article HTML.
    pub html: SanitizedHtml,
    /// Whitespace-normalized plain text for full-text search indexing.
    pub plain_text: String,
}

#[derive(Debug)]
struct CachedFeedEntry {
    value: CachedFeedFetch,
    cached_at: Instant,
    last_used: Instant,
    ttl: Duration,
}

#[derive(Debug)]
struct CachedArticleEntry {
    value: std::sync::Arc<CachedArticle>,
    cached_at: Instant,
    last_used: Instant,
}

#[derive(Debug, Default)]
struct CacheState {
    feeds: HashMap<String, CachedFeedEntry>,
    articles: HashMap<String, CachedArticleEntry>,
}

/// Thread-safe, bounded LRU cache sharing parsed feed fetches and extracted article bodies across
/// isolated per-user stores.
///
/// The internal [`Mutex`] is never held across `.await` points and recovers cleanly from lock
/// poisoning.
#[derive(Debug)]
pub struct SharedFetchCache {
    default_feed_ttl: Duration,
    article_ttl: Duration,
    max_feeds: usize,
    max_articles: usize,
    state: Mutex<CacheState>,
}

impl Default for SharedFetchCache {
    fn default() -> Self {
        Self::new()
    }
}

impl SharedFetchCache {
    /// Creates a new [`SharedFetchCache`] using default TTLs and entry limits.
    #[must_use]
    pub fn new() -> Self {
        Self::with_limits(
            DEFAULT_FEED_CACHE_TTL,
            DEFAULT_ARTICLE_CACHE_TTL,
            MAX_CACHED_FEEDS,
            MAX_CACHED_ARTICLES,
        )
    }

    /// Creates a new [`SharedFetchCache`] with explicit TTLs and bounded LRU capacities.
    #[must_use]
    pub fn with_limits(
        default_feed_ttl: Duration,
        article_ttl: Duration,
        max_feeds: usize,
        max_articles: usize,
    ) -> Self {
        Self {
            default_feed_ttl,
            article_ttl,
            max_feeds,
            max_articles,
            state: Mutex::new(CacheState::default()),
        }
    }

    /// Returns a fresh cached feed entry for `url`, updating its LRU timestamp on hit.
    ///
    /// Expired entries are evicted lazily and return `None`.
    #[must_use]
    pub fn cached_feed(&self, url: &FeedUrl) -> Option<CachedFeedFetch> {
        let now = Instant::now();
        let key = url.as_str();
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let result = if let Some(entry) = state.feeds.get_mut(key) {
            if now.saturating_duration_since(entry.cached_at) >= entry.ttl {
                state.feeds.remove(key);
                None
            } else {
                entry.last_used = now;
                Some(entry.value.clone())
            }
        } else {
            None
        };
        drop(state);
        result
    }

    /// Stores a parsed feed fetch under `url`, and also aliases it under
    /// `entry.permanent_redirect` when present.
    ///
    /// Skips caching (and drops any prior entry for `url`) when
    /// `entry.cache_max_age == Some(Duration::ZERO)` or feed caching is disabled.
    pub fn insert_feed(&self, url: &FeedUrl, entry: CachedFeedFetch) {
        let Some(ttl) = self.resolve_feed_ttl(entry.cache_max_age) else {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(removed) = state.feeds.remove(url.as_str())
                && let Some(prev_redirect) = removed.value.permanent_redirect
            {
                state.feeds.remove(prev_redirect.as_str());
            }
            if let Some(redirect) = &entry.permanent_redirect {
                state.feeds.remove(redirect.as_str());
            }
            drop(state);
            return;
        };
        if self.max_feeds == 0 {
            return;
        }

        let now = Instant::now();
        let redirect_key = entry
            .permanent_redirect
            .as_ref()
            .map(FeedUrl::as_str)
            .filter(|target| *target != url.as_str())
            .map(str::to_owned);

        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state
            .feeds
            .retain(|_, cached| now.saturating_duration_since(cached.cached_at) < cached.ttl);

        insert_feed_entry(
            &mut state.feeds,
            self.max_feeds,
            url.as_str().to_owned(),
            entry.clone(),
            now,
            ttl,
        );
        if let Some(target_key) = redirect_key {
            insert_feed_entry(
                &mut state.feeds,
                self.max_feeds,
                target_key,
                entry,
                now,
                ttl,
            );
        }
    }

    /// Refreshes HTTP validators and TTL for an existing cached feed entry after `304 Not Modified`.
    ///
    /// If `cache_max_age == Some(Duration::ZERO)`, removes the entry so subsequent callers fetch
    /// fresh content from upstream.
    pub fn touch_feed_validators(
        &self,
        url: &FeedUrl,
        etag: Option<&str>,
        last_modified: Option<&str>,
        cache_max_age: Option<Duration>,
    ) {
        let now = Instant::now();
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);

        if cache_max_age == Some(Duration::ZERO) {
            if let Some(removed) = state.feeds.remove(url.as_str())
                && let Some(redirect) = removed.value.permanent_redirect
            {
                state.feeds.remove(redirect.as_str());
            }
            return;
        }

        let updated_ttl = cache_max_age.and_then(|age| self.resolve_feed_ttl(Some(age)));
        let redirect_key = update_feed_entry_validators(
            &mut state.feeds,
            url.as_str(),
            etag,
            last_modified,
            cache_max_age,
            updated_ttl,
            now,
        );
        if let Some(target) = redirect_key
            && target != url.as_str()
        {
            update_feed_entry_validators(
                &mut state.feeds,
                &target,
                etag,
                last_modified,
                cache_max_age,
                updated_ttl,
                now,
            );
        }
    }

    /// Returns a fresh cached Readability article for `url`, updating its LRU timestamp on hit.
    ///
    /// Expired entries are evicted lazily and return `None`.
    #[must_use]
    pub fn cached_article(&self, url: &ArticleUrl) -> Option<std::sync::Arc<CachedArticle>> {
        let now = Instant::now();
        let key = url.as_str();
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let result = if let Some(entry) = state.articles.get_mut(key) {
            if now.saturating_duration_since(entry.cached_at) >= self.article_ttl {
                state.articles.remove(key);
                None
            } else {
                entry.last_used = now;
                Some(std::sync::Arc::clone(&entry.value))
            }
        } else {
            None
        };
        drop(state);
        result
    }

    /// Stores a Readability-extracted article body under `url`, evicting expired and LRU entries
    /// once capacity is reached.
    pub fn insert_article(&self, url: &ArticleUrl, article: std::sync::Arc<CachedArticle>) {
        if self.max_articles == 0 || self.article_ttl.is_zero() {
            return;
        }
        let now = Instant::now();
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state
            .articles
            .retain(|_, cached| now.saturating_duration_since(cached.cached_at) < self.article_ttl);

        let key = url.as_str();
        if !state.articles.contains_key(key) && state.articles.len() >= self.max_articles {
            let oldest_key = state
                .articles
                .iter()
                .min_by_key(|(_, cached)| cached.last_used)
                .map(|(k, _)| k.clone());
            if let Some(evict) = oldest_key {
                state.articles.remove(&evict);
            }
        }
        state.articles.insert(
            key.to_owned(),
            CachedArticleEntry {
                value: article,
                cached_at: now,
                last_used: now,
            },
        );
    }

    fn resolve_feed_ttl(&self, cache_max_age: Option<Duration>) -> Option<Duration> {
        if self.default_feed_ttl.is_zero() {
            return None;
        }
        match cache_max_age {
            Some(Duration::ZERO) => None,
            Some(max_age) => {
                let min_ttl = self.default_feed_ttl.min(MIN_FEED_CACHE_TTL);
                let max_ttl = self.default_feed_ttl.max(MAX_FEED_CACHE_TTL);
                Some(max_age.clamp(min_ttl, max_ttl))
            }
            None => Some(self.default_feed_ttl),
        }
    }
}

fn insert_feed_entry(
    feeds: &mut HashMap<String, CachedFeedEntry>,
    max_feeds: usize,
    key: String,
    value: CachedFeedFetch,
    now: Instant,
    ttl: Duration,
) {
    if !feeds.contains_key(&key) && feeds.len() >= max_feeds {
        let oldest_key = feeds
            .iter()
            .min_by_key(|(_, cached)| cached.last_used)
            .map(|(k, _)| k.clone());
        if let Some(evict) = oldest_key {
            feeds.remove(&evict);
        }
    }
    feeds.insert(
        key,
        CachedFeedEntry {
            value,
            cached_at: now,
            last_used: now,
            ttl,
        },
    );
}

fn update_feed_entry_validators(
    feeds: &mut HashMap<String, CachedFeedEntry>,
    key: &str,
    etag: Option<&str>,
    last_modified: Option<&str>,
    cache_max_age: Option<Duration>,
    updated_ttl: Option<Duration>,
    now: Instant,
) -> Option<String> {
    let entry = feeds.get_mut(key)?;
    entry.cached_at = now;
    entry.last_used = now;
    if let Some(next_ttl) = updated_ttl {
        entry.ttl = next_ttl;
    }
    if let Some(v) = etag {
        entry.value.etag = Some(v.to_owned());
    }
    if let Some(v) = last_modified {
        entry.value.last_modified = Some(v.to_owned());
    }
    if cache_max_age.is_some() {
        entry.value.cache_max_age = cache_max_age;
    }
    entry
        .value
        .permanent_redirect
        .as_ref()
        .map(|u| u.as_str().to_owned())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::domain::FeedTitle;
    use crate::fetch::FeedFormat;

    fn sample_feed(title: &str) -> Result<Arc<ParsedFeed>, Box<dyn std::error::Error>> {
        Ok(Arc::new(ParsedFeed {
            format: FeedFormat::Rss,
            title: FeedTitle::parse(title)?,
            site_url: None,
            entries: Vec::new(),
        }))
    }

    fn sample_cached_feed(
        title: &str,
        redirect: Option<FeedUrl>,
        etag: Option<&str>,
        cache_max_age: Option<Duration>,
    ) -> Result<CachedFeedFetch, Box<dyn std::error::Error>> {
        Ok(CachedFeedFetch {
            parsed: sample_feed(title)?,
            permanent_redirect: redirect,
            etag: etag.map(str::to_owned),
            last_modified: None,
            cache_max_age,
            fetched_at: UnixMillis::from_millis(1_000),
        })
    }

    #[test]
    fn feed_cache_skips_zero_max_age_and_expires_after_ttl()
    -> Result<(), Box<dyn std::error::Error>> {
        let cache = SharedFetchCache::with_limits(
            Duration::from_millis(40),
            Duration::from_millis(40),
            4,
            4,
        );
        let url = FeedUrl::parse("https://example.com/feed.xml")?;

        cache.insert_feed(
            &url,
            sample_cached_feed("Uncached", None, Some("\"v0\""), Some(Duration::ZERO))?,
        );
        assert!(cache.cached_feed(&url).is_none());

        cache.insert_feed(
            &url,
            sample_cached_feed("Cached", None, Some("\"v1\""), None)?,
        );
        let hit = cache.cached_feed(&url).ok_or("expected cache hit")?;
        assert_eq!(hit.parsed.title.as_str(), "Cached");

        // Replacing an entry with max-age=0 evicts the stale value.
        cache.insert_feed(
            &url,
            sample_cached_feed("Drop", None, Some("\"v2\""), Some(Duration::ZERO))?,
        );
        assert!(cache.cached_feed(&url).is_none());

        cache.insert_feed(&url, sample_cached_feed("Expiring", None, None, None)?);
        assert!(cache.cached_feed(&url).is_some());
        std::thread::sleep(Duration::from_millis(55));
        assert!(cache.cached_feed(&url).is_none());
        Ok(())
    }

    #[test]
    fn feed_cache_evicts_lru_at_capacity() -> Result<(), Box<dyn std::error::Error>> {
        let cache =
            SharedFetchCache::with_limits(Duration::from_secs(60), Duration::from_secs(60), 2, 2);
        let url_a = FeedUrl::parse("https://example.com/a.xml")?;
        let url_b = FeedUrl::parse("https://example.com/b.xml")?;
        let url_c = FeedUrl::parse("https://example.com/c.xml")?;

        cache.insert_feed(&url_a, sample_cached_feed("A", None, None, None)?);
        std::thread::sleep(Duration::from_millis(5));
        cache.insert_feed(&url_b, sample_cached_feed("B", None, None, None)?);
        std::thread::sleep(Duration::from_millis(5));
        // Touch A so B becomes the least-recently-used entry.
        assert!(cache.cached_feed(&url_a).is_some());
        std::thread::sleep(Duration::from_millis(5));
        cache.insert_feed(&url_c, sample_cached_feed("C", None, None, None)?);

        assert!(cache.cached_feed(&url_a).is_some());
        assert!(cache.cached_feed(&url_c).is_some());
        assert!(cache.cached_feed(&url_b).is_none());
        Ok(())
    }

    #[test]
    fn feed_cache_aliases_permanent_redirect_and_touches_validators()
    -> Result<(), Box<dyn std::error::Error>> {
        let cache =
            SharedFetchCache::with_limits(Duration::from_secs(60), Duration::from_secs(60), 4, 4);
        let old_url = FeedUrl::parse("https://example.com/old.xml")?;
        let new_url = FeedUrl::parse("https://example.com/new.xml")?;

        cache.insert_feed(
            &old_url,
            sample_cached_feed("Moved", Some(new_url.clone()), Some("\"v1\""), None)?,
        );

        let via_old = cache
            .cached_feed(&old_url)
            .ok_or("expected old alias hit")?;
        let via_new = cache
            .cached_feed(&new_url)
            .ok_or("expected new alias hit")?;
        assert!(Arc::ptr_eq(&via_old.parsed, &via_new.parsed));

        cache.touch_feed_validators(
            &old_url,
            Some("\"v2\""),
            Some("Tue, 02 Jan 2024 00:00:00 GMT"),
            Some(Duration::from_secs(120)),
        );
        let refreshed_old = cache.cached_feed(&old_url).ok_or("expected old hit")?;
        let refreshed_new = cache.cached_feed(&new_url).ok_or("expected new hit")?;
        assert_eq!(refreshed_old.etag.as_deref(), Some("\"v2\""));
        assert_eq!(
            refreshed_old.last_modified.as_deref(),
            Some("Tue, 02 Jan 2024 00:00:00 GMT")
        );
        assert_eq!(refreshed_old.cache_max_age, Some(Duration::from_secs(120)));
        assert_eq!(refreshed_new.etag.as_deref(), Some("\"v2\""));

        // max-age=0 on 304 invalidates the cached feed and its alias.
        cache.touch_feed_validators(&old_url, None, None, Some(Duration::ZERO));
        assert!(cache.cached_feed(&old_url).is_none());
        assert!(cache.cached_feed(&new_url).is_none());

        // max-age=0 on insert with permanent_redirect=None still evicts the prior redirect alias.
        cache.insert_feed(
            &old_url,
            sample_cached_feed("Moved Again", Some(new_url.clone()), Some("\"v3\""), None)?,
        );
        assert!(cache.cached_feed(&new_url).is_some());
        cache.insert_feed(
            &old_url,
            sample_cached_feed("No Cache", None, None, Some(Duration::ZERO))?,
        );
        assert!(cache.cached_feed(&old_url).is_none());
        assert!(cache.cached_feed(&new_url).is_none());
        Ok(())
    }

    #[test]
    fn article_cache_expires_and_evicts_lru() -> Result<(), Box<dyn std::error::Error>> {
        let cache =
            SharedFetchCache::with_limits(Duration::from_secs(60), Duration::from_millis(50), 2, 2);
        let a1 = ArticleUrl::parse("https://example.com/1")?;
        let a2 = ArticleUrl::parse("https://example.com/2")?;
        let a3 = ArticleUrl::parse("https://example.com/3")?;

        let make_article = |text: &str| {
            Arc::new(CachedArticle {
                html: SanitizedHtml::from_sanitized(format!("<p>{text}</p>")),
                plain_text: text.to_owned(),
            })
        };

        cache.insert_article(&a1, make_article("one"));
        std::thread::sleep(Duration::from_millis(5));
        cache.insert_article(&a2, make_article("two"));
        std::thread::sleep(Duration::from_millis(5));
        assert!(cache.cached_article(&a1).is_some());
        std::thread::sleep(Duration::from_millis(5));
        cache.insert_article(&a3, make_article("three"));

        assert!(cache.cached_article(&a1).is_some());
        assert!(cache.cached_article(&a3).is_some());
        assert!(cache.cached_article(&a2).is_none());

        std::thread::sleep(Duration::from_millis(60));
        assert!(cache.cached_article(&a1).is_none());
        assert!(cache.cached_article(&a3).is_none());
        Ok(())
    }

    #[test]
    fn feed_cache_clamps_positive_max_age() {
        let cache = SharedFetchCache::new();
        assert_eq!(
            cache.resolve_feed_ttl(Some(Duration::from_secs(5))),
            Some(MIN_FEED_CACHE_TTL)
        );
        assert_eq!(
            cache.resolve_feed_ttl(Some(Duration::from_secs(3_600))),
            Some(MAX_FEED_CACHE_TTL)
        );
        assert_eq!(
            cache.resolve_feed_ttl(Some(Duration::from_secs(120))),
            Some(Duration::from_secs(120))
        );
        assert_eq!(cache.resolve_feed_ttl(Some(Duration::ZERO)), None);
        assert_eq!(cache.resolve_feed_ttl(None), Some(DEFAULT_FEED_CACHE_TTL));

        let disabled = SharedFetchCache::with_limits(Duration::ZERO, Duration::ZERO, 4, 4);
        assert_eq!(disabled.resolve_feed_ttl(None), None);
        assert_eq!(
            disabled.resolve_feed_ttl(Some(Duration::from_secs(120))),
            None
        );
    }
}
