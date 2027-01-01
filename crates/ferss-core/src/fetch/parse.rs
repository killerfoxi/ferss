//! Multi-format RSS, Atom, and JSON Feed parsing and entry normalization.

use std::collections::HashSet;
use std::fmt;

use feed_rs::model::{Entry as RawEntry, Feed as RawFeed, FeedType, Link as RawLink};
use feed_rs::parser::{Builder as FeedParserBuilder, ParseFeedError as RawParseFeedError};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use url::Url;

use crate::content::{extract_plain_text, normalize_whitespace, sanitize_html};
use crate::domain::{
    ArticleUrl, EntryIdentity, EntryUid, FeedId, FeedTitle, FeedUrl, NewEntry, SanitizedHtml,
    UnixMillis,
};

/// Normalized syndication feed format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeedFormat {
    /// RSS 0.9x, RSS 1.0/RDF, or RSS 2.0.
    Rss,
    /// Atom 0.3 / 1.0.
    Atom,
    /// JSON Feed 1.0 / 1.1.
    JsonFeed,
}

impl FeedFormat {
    /// Returns a short display label for this feed format.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Rss => "RSS",
            Self::Atom => "Atom",
            Self::JsonFeed => "JSON Feed",
        }
    }

    const fn from_feed_rs(feed_type: &FeedType) -> Self {
        match feed_type {
            FeedType::Atom => Self::Atom,
            FeedType::JSON => Self::JsonFeed,
            FeedType::RSS0 | FeedType::RSS1 | FeedType::RSS2 => Self::Rss,
        }
    }
}

impl fmt::Display for FeedFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A parsed, sanitized feed entry before binding to a database [`FeedId`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedEntry {
    /// Deterministic cross-device entry UID.
    pub entry_uid: EntryUid,
    /// Raw feed-supplied `<guid>` / Atom `<id>` / JSON Feed `id`, if present.
    pub guid: Option<String>,
    /// Canonical article link, if present.
    pub url: Option<ArticleUrl>,
    /// Entry title (may be empty if the feed omitted one).
    pub title: String,
    /// Joined author name(s), if present.
    pub author: Option<String>,
    /// Sanitized summary HTML (omitted when identical to `content_html`).
    pub summary_html: Option<SanitizedHtml>,
    /// Sanitized body content HTML.
    pub content_html: Option<SanitizedHtml>,
    /// Stripped whitespace-normalized plain text for FTS and snippets.
    pub plain_text: String,
    /// Publication timestamp (or `fetched_at` fallback).
    pub published_at: UnixMillis,
    /// First-seen fetch timestamp.
    pub fetched_at: UnixMillis,
}

impl ParsedEntry {
    /// Attaches a database [`FeedId`] to convert this entry into an insertable [`NewEntry`].
    #[must_use]
    pub fn into_new_entry(self, feed_id: FeedId) -> NewEntry {
        NewEntry {
            entry_uid: self.entry_uid,
            feed_id,
            guid: self.guid,
            url: self.url,
            title: self.title,
            author: self.author,
            summary_html: self.summary_html,
            content_html: self.content_html,
            full_text_html: None,
            plain_text: self.plain_text,
            published_at: self.published_at,
            fetched_at: self.fetched_at,
        }
    }

    /// Clones this parsed entry and attaches a database [`FeedId`] so shared cached feeds can
    /// ingest into multiple isolated stores without re-parsing XML.
    #[must_use]
    pub fn to_new_entry(&self, feed_id: FeedId) -> NewEntry {
        NewEntry {
            entry_uid: self.entry_uid.clone(),
            feed_id,
            guid: self.guid.clone(),
            url: self.url.clone(),
            title: self.title.clone(),
            author: self.author.clone(),
            summary_html: self.summary_html.clone(),
            content_html: self.content_html.clone(),
            full_text_html: None,
            plain_text: self.plain_text.clone(),
            published_at: self.published_at,
            fetched_at: self.fetched_at,
        }
    }
}

/// Normalized feed metadata and sanitized entries returned by [`parse_feed`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedFeed {
    /// Detected syndication format.
    pub format: FeedFormat,
    /// Guaranteed non-empty feed title.
    pub title: FeedTitle,
    /// Optional website homepage URL.
    pub site_url: Option<ArticleUrl>,
    /// Normalized, sanitized feed entries.
    pub entries: Vec<ParsedEntry>,
}

/// Error returned when parsing bytes as RSS, Atom, or JSON Feed fails.
#[derive(Debug, Error)]
#[error("failed to parse feed from '{feed_url}': {source}")]
pub struct ParseFeedError {
    /// Feed URL being parsed.
    pub feed_url: String,
    /// Underlying `feed-rs` parser error.
    #[source]
    pub source: RawParseFeedError,
}

/// Parses RSS 2.0, RSS 1.0/RDF, Atom 1.0, or JSON Feed 1.0/1.1 bytes into a normalized [`ParsedFeed`].
///
/// Disables `feed-rs`'s random fallback ID generator so `EntryIdentity::from_parts`
/// produces strictly deterministic cross-device [`EntryUid`] values. All HTML bodies
/// are sanitized with relative links resolved against the entry or site URL, and media
/// enclosures missing from the body are appended safely.
///
/// # Errors
/// Returns [`ParseFeedError`] if `bytes` cannot be parsed as a valid syndication feed.
pub fn parse_feed(
    bytes: &[u8],
    feed_url: &FeedUrl,
    fetched_at: UnixMillis,
) -> Result<ParsedFeed, ParseFeedError> {
    let parser = FeedParserBuilder::new()
        .base_uri(Some(feed_url.as_str()))
        .sanitize_content(false)
        // Return an empty string when no explicit guid/id exists so `EntryIdentity`
        // falls back deterministically to URL or content hash rather than a random UUID.
        .id_generator(|_, _, _| String::new())
        .build();

    let raw = parser.parse(bytes).map_err(|source| ParseFeedError {
        feed_url: feed_url.as_str().to_owned(),
        source,
    })?;

    let format = FeedFormat::from_feed_rs(&raw.feed_type);
    let raw_title = raw.title.as_ref().map(|t| t.content.as_str());
    let title = FeedTitle::from_optional_or_url(raw_title, feed_url);
    let site_url = extract_site_url(&raw, feed_url);
    let entries = raw
        .entries
        .into_iter()
        .map(|entry| normalize_entry(entry, feed_url, site_url.as_ref(), fetched_at))
        .collect();

    Ok(ParsedFeed {
        format,
        title,
        site_url,
        entries,
    })
}

fn extract_site_url(raw: &RawFeed, feed_url: &FeedUrl) -> Option<ArticleUrl> {
    find_primary_link(&raw.links, feed_url.as_url(), Some(feed_url.as_str()))
}

fn normalize_entry(
    entry: RawEntry,
    feed_url: &FeedUrl,
    site_url: Option<&ArticleUrl>,
    fetched_at: UnixMillis,
) -> ParsedEntry {
    let base_url = site_url.map_or_else(|| feed_url.as_url(), ArticleUrl::as_url);
    let url = find_primary_link(&entry.links, base_url, None);
    let resolve_base = url.as_ref().or(site_url);
    let resolve_url = resolve_base.map_or_else(|| feed_url.as_url(), ArticleUrl::as_url);

    let title = entry
        .title
        .as_ref()
        .map_or_default(|t| normalize_whitespace(&t.content));

    let author = {
        let names: Vec<&str> = entry
            .authors
            .iter()
            .filter_map(|p| p.name.as_deref().map(str::trim))
            .filter(|n| !n.is_empty())
            .collect();
        (!names.is_empty()).then(|| names.join(", "))
    };

    let (summary_html, content_html) = extract_sanitized_bodies(&entry, resolve_url, resolve_base);

    let plain_text = content_html
        .as_ref()
        .or(summary_html.as_ref())
        .map(extract_plain_text)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| title.clone());

    let published_at = entry.published.or(entry.updated).map_or(fetched_at, |dt| {
        UnixMillis::from_millis(dt.timestamp().as_millisecond())
    });

    let guid = Some(entry.id.trim())
        .filter(|id| !id.is_empty())
        .map(str::to_owned);

    let identity = EntryIdentity::from_parts(
        guid.as_deref(),
        url.as_ref(),
        &title,
        published_at,
        &plain_text,
    );
    let entry_uid = EntryUid::derive(feed_url, identity);

    ParsedEntry {
        entry_uid,
        guid,
        url,
        title,
        author,
        summary_html,
        content_html,
        plain_text,
        published_at,
        fetched_at,
    }
}

fn extract_sanitized_bodies(
    entry: &RawEntry,
    resolve_url: &Url,
    resolve_base: Option<&ArticleUrl>,
) -> (Option<SanitizedHtml>, Option<SanitizedHtml>) {
    let raw_content = entry
        .content
        .as_ref()
        .and_then(|c| c.body.as_deref().map(|body| (body, &c.content_type)))
        .filter(|(body, _)| !body.trim().is_empty())
        .map(|(body, ct)| {
            if ct.to_string().eq_ignore_ascii_case("text/plain") {
                plain_text_to_html(body)
            } else {
                body.to_owned()
            }
        });

    let raw_summary = entry
        .summary
        .as_ref()
        .map(|s| s.content.as_str())
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned);

    let enclosures_html = build_enclosures_html(
        entry,
        resolve_url,
        raw_content
            .as_deref()
            .or(raw_summary.as_deref())
            .unwrap_or(""),
    );

    let content_html = raw_content.map(|body| {
        let combined = if enclosures_html.is_empty() {
            body
        } else {
            format!("{body}\n{enclosures_html}")
        };
        sanitize_html(&combined, resolve_base)
    });

    let summary_html = raw_summary.and_then(|summary| {
        let combined = if content_html.is_none() && !enclosures_html.is_empty() {
            format!("{summary}\n{enclosures_html}")
        } else {
            summary
        };
        let sanitized = sanitize_html(&combined, resolve_base);
        (content_html.as_ref() != Some(&sanitized) && !sanitized.is_empty()).then_some(sanitized)
    });

    let content_html = match (content_html, enclosures_html.is_empty()) {
        (Some(html), _) => Some(html),
        (None, false) if summary_html.is_none() => {
            Some(sanitize_html(&enclosures_html, resolve_base))
        }
        (None, _) => None,
    };

    (summary_html, content_html)
}

fn find_primary_link(links: &[RawLink], base: &Url, exclude: Option<&str>) -> Option<ArticleUrl> {
    let is_candidate = |link: &&RawLink| !is_enclosure_link(link) && !is_feed_link(link);
    links
        .iter()
        .filter(is_candidate)
        .find_map(|link| {
            let is_alternate = link
                .rel
                .as_deref()
                .is_none_or(|r| r.eq_ignore_ascii_case("alternate"));
            if !is_alternate {
                return None;
            }
            // Skip invalid/non-HTTP links while scanning feed link candidates.
            let resolved = ArticleUrl::resolve_against(base, &link.href).ok()?;
            (exclude != Some(resolved.as_str())).then_some(resolved)
        })
        .or_else(|| {
            links
                .iter()
                .filter(is_candidate)
                // Skip invalid/non-HTTP links while scanning fallback link candidates.
                .find_map(|link| ArticleUrl::resolve_against(base, &link.href).ok())
        })
}

fn is_feed_link(link: &RawLink) -> bool {
    link.media_type.as_deref().is_some_and(|mt| {
        let lower = mt.to_ascii_lowercase();
        lower.contains("rss") || lower.contains("atom") || lower.contains("feed+json")
    }) || link
        .rel
        .as_deref()
        .is_some_and(|r| r.eq_ignore_ascii_case("self"))
}

fn is_enclosure_link(link: &RawLink) -> bool {
    link.rel
        .as_deref()
        .is_some_and(|r| r.eq_ignore_ascii_case("enclosure"))
}

fn build_enclosures_html(entry: &RawEntry, base: &Url, existing_body: &str) -> String {
    let link_enclosures = entry
        .links
        .iter()
        .filter(|l| is_enclosure_link(l))
        .map(|l| {
            (
                l.href.as_str(),
                l.media_type.as_deref().map(str::to_owned),
                l.title.as_deref(),
            )
        });
    let media_enclosures = entry.media.iter().flat_map(|media| {
        let title = media.title.as_ref().map(|t| t.content.as_str());
        media.content.iter().filter_map(move |mc| {
            let url = mc.url.as_ref()?;
            let mime = mc.content_type.as_ref().map(ToString::to_string);
            Some((url.as_str(), mime, title))
        })
    });

    let mut seen_urls = HashSet::new();
    let mut parts = Vec::new();
    for (raw_url, mime, label) in link_enclosures.chain(media_enclosures) {
        // Ignore non-HTTP or malformed enclosure URLs.
        let Ok(resolved) = ArticleUrl::resolve_against(base, raw_url) else {
            continue;
        };
        let url_str = resolved.as_str();
        if existing_body.contains(url_str) || !seen_urls.insert(url_str.to_owned()) {
            continue;
        }
        parts.push(format_enclosure_html(url_str, mime.as_deref(), label));
    }

    parts.join("\n")
}

fn format_enclosure_html(url: &str, mime: Option<&str>, label: Option<&str>) -> String {
    let escaped_url = escape_html_attr(url);
    let escaped_label = escape_html_text(label.unwrap_or("Media attachment"));
    let lower_mime = mime.map_or_default(str::to_ascii_lowercase);

    if lower_mime.starts_with("audio/") {
        format!(
            r#"<figure><audio controls preload="none" src="{escaped_url}"></audio><p><a href="{escaped_url}">{escaped_label}</a></p></figure>"#
        )
    } else if lower_mime.starts_with("video/") {
        format!(
            r#"<figure><video controls preload="none" src="{escaped_url}"></video><p><a href="{escaped_url}">{escaped_label}</a></p></figure>"#
        )
    } else if lower_mime.starts_with("image/") {
        format!(r#"<figure><img src="{escaped_url}" alt="{escaped_label}"></figure>"#)
    } else {
        format!(r#"<p><a href="{escaped_url}">{escaped_label}</a></p>"#)
    }
}

fn plain_text_to_html(text: &str) -> String {
    text.split("\n\n")
        .map(str::trim)
        .filter(|para| !para.is_empty())
        .map(|para| format!("<p>{}</p>", escape_html_text(para).replace('\n', "<br>")))
        .collect::<Vec<_>>()
        .join("\n")
}

fn escape_html_text(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn escape_html_attr(input: &str) -> String {
    escape_html_text(input)
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_rss2_with_content_encoded_and_enclosure() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
        <rss version="2.0" xmlns:content="http://purl.org/rss/1.0/modules/content/">
          <channel>
            <title>Example Blog</title>
            <link>https://blog.example.com/</link>
            <item>
              <guid>post-1</guid>
              <title>  Hello   RSS  </title>
              <link>/posts/hello</link>
              <description>Short summary</description>
              <content:encoded><![CDATA[<p>Full <a href="../about">story</a></p>]]></content:encoded>
              <enclosure url="https://cdn.example.com/ep1.mp3" type="audio/mpeg" length="12345"/>
              <pubDate>Mon, 01 Jan 2024 12:00:00 +0000</pubDate>
            </item>
          </channel>
        </rss>"#;

        let Ok(feed_url) = FeedUrl::parse("https://blog.example.com/feed.xml") else {
            panic!("feed URL should parse");
        };
        let Ok(parsed) = parse_feed(xml.as_bytes(), &feed_url, UnixMillis::from_millis(1000))
        else {
            panic!("RSS feed should parse");
        };

        assert_eq!(parsed.format, FeedFormat::Rss);
        assert_eq!(parsed.title.as_str(), "Example Blog");
        assert_eq!(parsed.entries.len(), 1);

        let entry = &parsed.entries[0];
        assert_eq!(entry.title, "Hello RSS");
        assert_eq!(entry.guid.as_deref(), Some("post-1"));
        assert_eq!(
            entry.url.as_ref().map(ArticleUrl::as_str),
            Some("https://blog.example.com/posts/hello")
        );
        let content = entry
            .content_html
            .as_ref()
            .map_or("", SanitizedHtml::as_str);
        assert!(content.contains("https://blog.example.com/about"));
        assert!(content.contains("<audio"));
        assert!(content.contains("https://cdn.example.com/ep1.mp3"));
        assert!(entry.summary_html.is_some());
        assert!(entry.plain_text.contains("Full story"));
    }

    #[test]
    fn parses_atom_and_json_feed() {
        let atom = r#"<?xml version="1.0" encoding="utf-8"?>
        <feed xmlns="http://www.w3.org/2005/Atom">
          <title>Atom Feed</title>
          <id>urn:uuid:example</id>
          <link href="https://atom.example.com/" rel="alternate"/>
          <entry>
            <id>tag:atom.example.com,2024:1</id>
            <title>Atom Entry</title>
            <link href="https://atom.example.com/1"/>
            <updated>2024-02-01T10:00:00Z</updated>
            <content type="html">&lt;p&gt;Atom body&lt;/p&gt;</content>
          </entry>
        </feed>"#;
        let Ok(atom_url) = FeedUrl::parse("https://atom.example.com/atom.xml") else {
            panic!("atom URL should parse");
        };
        let Ok(parsed_atom) = parse_feed(atom.as_bytes(), &atom_url, UnixMillis::from_millis(0))
        else {
            panic!("atom feed should parse");
        };
        assert_eq!(parsed_atom.format, FeedFormat::Atom);
        assert_eq!(parsed_atom.entries.len(), 1);

        let json = r#"{
          "version": "https://jsonfeed.org/version/1.1",
          "title": "JSON Example",
          "home_page_url": "https://json.example.com/",
          "items": [
            {
              "id": "j-1",
              "url": "https://json.example.com/post-1",
              "title": "JSON Entry",
              "content_html": "<p>JSON body</p>",
              "date_published": "2024-03-01T08:00:00Z"
            }
          ]
        }"#;
        let Ok(json_url) = FeedUrl::parse("https://json.example.com/feed.json") else {
            panic!("json URL should parse");
        };
        let Ok(parsed_json) = parse_feed(json.as_bytes(), &json_url, UnixMillis::from_millis(0))
        else {
            panic!("json feed should parse");
        };
        assert_eq!(parsed_json.format, FeedFormat::JsonFeed);
        assert_eq!(parsed_json.title.as_str(), "JSON Example");
        assert_eq!(parsed_json.entries.len(), 1);
    }

    #[test]
    fn missing_guid_produces_deterministic_uid_across_parses() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
        <rss version="2.0"><channel><title>No Guid</title>
          <item><title>Stable Post</title><link>https://example.com/stable</link></item>
        </channel></rss>"#;
        let Ok(url) = FeedUrl::parse("https://example.com/rss.xml") else {
            panic!("feed URL should parse");
        };
        let Ok(first) = parse_feed(xml.as_bytes(), &url, UnixMillis::from_millis(5000)) else {
            panic!("first parse failed");
        };
        let Ok(second) = parse_feed(xml.as_bytes(), &url, UnixMillis::from_millis(9000)) else {
            panic!("second parse failed");
        };
        assert_eq!(first.entries[0].entry_uid, second.entries[0].entry_uid);
        assert_eq!(first.entries[0].guid, None);
    }
}
