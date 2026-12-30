//! Server-rendered Maud HTML templates and shared view formatting helpers.

pub mod admin;
pub mod layout;
pub mod login;
pub mod overview;
pub mod search;
pub mod stream;
pub mod triage;

use ferss_core::{
    Feed, FilterState, ReadFilter, SortOrder, StreamEntry, StreamScope, StreamViewMode, UnixMillis,
};
use maud::{Html, html};

const SNIPPET_MAX_CHARS: usize = 160;
const MS_PER_MIN: u64 = 60_000;
const MS_PER_HOUR: u64 = 3_600_000;
const MS_PER_DAY: u64 = 86_400_000;

/// Returns the base path for a [`StreamScope`].
#[must_use]
pub fn scope_path(scope: StreamScope) -> String {
    match scope {
        StreamScope::All => "/stream/all".to_owned(),
        StreamScope::Folder(id) => format!("/stream/folder/{id}"),
        StreamScope::Feed(id) => format!("/stream/feed/{id}"),
        StreamScope::Filtered => "/stream/filtered".to_owned(),
    }
}

/// Builds a stream URL preserving view, filter, and sort query parameters.
#[must_use]
pub fn stream_url(
    scope: StreamScope,
    view: StreamViewMode,
    filter: ReadFilter,
    sort: SortOrder,
) -> String {
    format!(
        "{}?view={}&filter={}&sort={}",
        scope_path(scope),
        view.as_str(),
        filter.as_str(),
        sort.as_str()
    )
}

/// Returns the short `scope` token used in search forms and `data-scope` attributes.
#[must_use]
pub const fn scope_kind(scope: StreamScope) -> &'static str {
    match scope {
        StreamScope::All => "all",
        StreamScope::Folder(_) => "folder",
        StreamScope::Feed(_) => "feed",
        StreamScope::Filtered => "filtered",
    }
}

/// Returns the serialized `scope` specifier (`"all"`, `"filtered"`, `"folder:<id>"`, or `"feed:<id>"`).
#[must_use]
pub fn scope_spec(scope: StreamScope) -> String {
    match scope {
        StreamScope::All => "all".to_owned(),
        StreamScope::Folder(id) => format!("folder:{id}"),
        StreamScope::Feed(id) => format!("feed:{id}"),
        StreamScope::Filtered => "filtered".to_owned(),
    }
}

mod raw_html {
    use ferss_core::{SanitizedHtml, SearchHit};

    /// Zero-allocation wrapper for trusted pre-sanitized or HTML-escaped slices rendered in Maud templates.
    pub(super) struct RawHtml<'a>(&'a str);

    impl<'a> RawHtml<'a> {
        /// Wraps `ammonia`-sanitized feed or article HTML.
        pub(super) fn from_sanitized(html: &'a SanitizedHtml) -> Self {
            Self(html.as_str())
        }

        /// Wraps a Tantivy `SnippetGenerator` HTML snippet (escaped text with `<mark>` tags).
        pub(super) fn from_search_snippet(hit: &'a SearchHit) -> Self {
            Self(&hit.snippet_html)
        }
    }

    impl maud::ToHtml for RawHtml<'_> {
        fn append_html_to(&self, output: &mut maud::Output) {
            output.push_already_escaped(self.0);
        }
    }
}

use raw_html::RawHtml;

/// Returns `true` if a feed currently exhibits a recorded fetch error.
#[must_use]
pub const fn feed_is_failing(feed: &Feed) -> bool {
    feed.consecutive_failures > 0 || feed.last_error.is_some()
}

/// Formats a concise uppercase monogram initial from a feed title.
#[must_use]
pub fn monogram(title: &str) -> String {
    title
        .chars()
        .find(|c| c.is_alphanumeric())
        .map_or_else(|| "?".to_owned(), |c| c.to_uppercase().collect())
}

/// Formats a deterministic muted hue index (`0..8`) for a feed's monogram badge.
#[must_use]
pub fn monogram_hue(title: &str) -> u8 {
    let hash = title.bytes().fold(0u32, |acc, b| {
        acc.wrapping_mul(31).wrapping_add(u32::from(b))
    });
    u8::try_from(hash % 8).unwrap_or(0)
}

/// Formats a compact human-readable relative timestamp (`"just now"`, `"5m ago"`, `"3h ago"`, `"2d ago"`).
#[must_use]
pub fn format_relative_time(timestamp: UnixMillis, now: UnixMillis) -> String {
    if timestamp <= UnixMillis::EPOCH {
        return "never".to_owned();
    }
    let elapsed_ms = now.millis_since(timestamp);
    if elapsed_ms < MS_PER_MIN {
        return "just now".to_owned();
    }
    if elapsed_ms < MS_PER_HOUR {
        return format!("{}m ago", elapsed_ms / MS_PER_MIN);
    }
    if elapsed_ms < MS_PER_DAY {
        return format!("{}h ago", elapsed_ms / MS_PER_HOUR);
    }
    let days = elapsed_ms / MS_PER_DAY;
    if days < 30 {
        return format!("{days}d ago");
    }
    if days < 365 {
        return format!("{}mo ago", days / 30);
    }
    format!("{}y ago", days / 365)
}

/// Truncates `text` to at most `max_chars` Unicode scalar values, appending `…` if truncated.
#[must_use]
pub fn truncate_text(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let mut chars = trimmed.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

/// Produces a concise plain-text snippet suitable for dense List view rows.
#[must_use]
pub fn list_snippet(plain_text: &str) -> String {
    truncate_text(plain_text, SNIPPET_MAX_CHARS)
}

/// Renders the metadata line and linked headline shared by stream entries and search hits.
fn entry_header(entry: &StreamEntry, title: &str, rel_time: &str) -> Html {
    html! {
        header.entry-header {
            div.entry-meta {
                @if entry.is_new {
                    span.new-dot title="New since last visit" aria-label="New" {}
                }
                a.entry-feed-link href=(format!("/stream/feed/{}", entry.feed_id)) {
                    (entry.feed_title.as_str())
                }
                @if let Some(author) = entry.author.as_deref().filter(|a| !a.trim().is_empty()) {
                    span.entry-sep aria-hidden="true" { "·" }
                    span.entry-author { (author) }
                }
                span.entry-sep aria-hidden="true" { "·" }
                time.entry-time datetime=(entry.published_at.as_millis()) { (rel_time) }
                (triage_badge(entry))
            }
            h2.entry-title {
                @if let Some(url) = &entry.url {
                    a href=(url.as_str()) target="_blank" rel="noopener noreferrer" { (title) }
                } @else {
                    (title)
                }
            }
        }
    }
}

/// Extracts the concise matched rule/topic label from a persisted `filter_reason` string.
#[must_use]
pub fn triage_reason_label(reason: Option<&str>) -> Option<&str> {
    let trimmed = reason?.trim();
    let stripped = trimmed
        .strip_prefix("Rule: ")
        .or_else(|| trimmed.strip_prefix("Topic: "))
        .unwrap_or(trimmed)
        .trim();
    (!stripped.is_empty()).then_some(stripped)
}

/// Renders a Highlighted or Muted status pill for triaged entries, including the matched filter name.
#[must_use]
pub fn triage_badge(entry: &StreamEntry) -> Html {
    let raw_reason = entry
        .filter_reason
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let reason_label = triage_reason_label(raw_reason);

    match entry.filter_state {
        FilterState::Normal => html! {},
        FilterState::Highlighted => {
            let tooltip = raw_reason.map_or_else(
                || "Highlighted".to_owned(),
                |r| format!("Highlighted — {r}"),
            );
            html! {
                span.triage-badge.triage-badge-highlight title=(tooltip) {
                    @if let Some(label) = reason_label {
                        "★ "
                        span.triage-badge-label { (label) }
                    } @else {
                        "★ Highlighted"
                    }
                }
            }
        }
        FilterState::Muted => {
            let tooltip = raw_reason.map_or_else(|| "Muted".to_owned(), |r| format!("Muted — {r}"));
            html! {
                span.triage-badge.triage-badge-muted title=(tooltip) {
                    @if let Some(label) = reason_label {
                        "Muted · "
                        span.triage-badge-label { (label) }
                    } @else {
                        "Muted"
                    }
                }
            }
        }
    }
}

/// Returns the non-empty display title for an entry, falling back to `"(untitled)"`.
#[must_use]
pub fn entry_display_title(title: &str) -> &str {
    let trimmed = title.trim();
    if trimmed.is_empty() {
        "(untitled)"
    } else {
        trimmed
    }
}

/// Percent-encodes a query-parameter value using RFC 3986 unreserved characters.
#[must_use]
pub fn percent_encode_query(raw: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(raw.len());
    for byte in raw.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(byte));
        } else {
            out.push('%');
            out.push(char::from(HEX[usize::from(byte >> 4)]));
            out.push(char::from(HEX[usize::from(byte & 0x0F)]));
        }
    }
    out
}
