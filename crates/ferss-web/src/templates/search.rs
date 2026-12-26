//! Full-text Tantivy search results view template.

use ferss_core::{ReadFilter, SearchHit, SidebarSummary, UnixMillis};
use maud::{Html, html};

use super::{RawHtml, entry_display_title, entry_header, filter_param, format_relative_time};

const HEX_DIGITS: &[u8; 16] = b"0123456789ABCDEF";

/// Parameters for rendering the search page.
#[derive(Debug)]
pub struct SearchPage<'a> {
    /// Raw query string entered by the user.
    pub query: &'a str,
    /// Selected scope token (`"all"`, `"folder:<id>"`, or `"feed:<id>"`).
    pub scope_spec: &'a str,
    /// Active read filter.
    pub filter: ReadFilter,
    /// Sidebar summary used to populate scope dropdown options.
    pub summary: &'a SidebarSummary,
    /// Ranked search hits (empty when query is blank or nothing matched).
    pub hits: &'a [SearchHit],
    /// Current timestamp for relative dates.
    pub now: UnixMillis,
}

/// Renders the full-text search main pane content.
#[must_use]
pub fn render(page: &SearchPage<'_>) -> Html {
    let trimmed_query = page.query.trim();

    html! {
        section.search-page {
            header.stream-header {
                h1.page-title { "Search" }
                (render_search_form(page))
            }

            @if trimmed_query.is_empty() {
                div.empty-state {
                    h2 { "Search your subscriptions" }
                    p { "Type keywords above or press / anywhere to jump to search." }
                }
            } @else if page.hits.is_empty() {
                div.empty-state {
                    h2 { "No matching entries" }
                    p {
                        "No results found for “" (trimmed_query) "”"
                        @if page.filter == ReadFilter::UnreadOnly {
                            " in unread entries."
                        } @else {
                            "."
                        }
                    }
                    @if page.filter == ReadFilter::UnreadOnly {
                        a.btn href=(format!("/search?q={}&scope={}&filter={}", url_encode_query(trimmed_query), page.scope_spec, filter_param(ReadFilter::All))) {
                            "Search all entries"
                        }
                    }
                }
            } @else {
                p.search-count {
                    (page.hits.len())
                    @if page.hits.len() == 1 { " result" } @else { " results" }
                    " for “" (trimmed_query) "”"
                }

                div.search-results {
                    @for hit in page.hits {
                        (render_hit(hit, page.now))
                    }
                }
            }
        }
    }
}

fn render_search_form(page: &SearchPage<'_>) -> Html {
    html! {
        form.search-controls action="/search" method="get" {
            input.input.search-controls-input
                type="search"
                name="q"
                value=(page.query)
                placeholder="Search titles, authors, and article text…";
            select.select name="scope" aria-label="Search scope" {
                option value="all" selected[page.scope_spec == "all"] { "All feeds" }
                @for folder_ov in &page.summary.folders {
                    @let val = format!("folder:{}", folder_ov.folder.id);
                    option value=(val) selected[page.scope_spec == val] {
                        "Folder: " (folder_ov.folder.name.as_str())
                    }
                }
                @for folder_ov in &page.summary.folders {
                    @for feed_ov in &folder_ov.feeds {
                        @let val = format!("feed:{}", feed_ov.feed.id);
                        option value=(val) selected[page.scope_spec == val] {
                            (feed_ov.feed.display_title())
                        }
                    }
                }
                @for feed_ov in &page.summary.uncategorized {
                    @let val = format!("feed:{}", feed_ov.feed.id);
                    option value=(val) selected[page.scope_spec == val] {
                        (feed_ov.feed.display_title())
                    }
                }
            }
            select.select name="filter" aria-label="Read filter" {
                option value="all" selected[page.filter == ReadFilter::All] { "All entries" }
                option value="unread" selected[page.filter == ReadFilter::UnreadOnly] { "Unread only" }
            }
            button.btn.btn-primary type="submit" { "Search" }
        }
    }
}

fn render_hit(hit: &SearchHit, now: UnixMillis) -> Html {
    let entry = &hit.entry;
    let is_read = entry.read_state.is_read();
    let title = entry_display_title(&entry.title);
    let rel_time = format_relative_time(entry.published_at, now);

    html! {
        article.entry.search-hit.(if is_read { "is-read" } else { "is-unread" })
            data-entry-id=(entry.id)
            data-feed-id=(entry.feed_id)
            data-read=(is_read)
            data-url=[entry.url.as_ref().map(AsRef::as_ref)]
        {
            (entry_header(entry, title, &rel_time))

            @if !hit.snippet_html.trim().is_empty() {
                // XSS-SAFETY: Tantivy `SnippetGenerator` HTML-escapes text and wraps matches in `<mark>`.
                p.search-snippet { (RawHtml::from_search_snippet(hit)) }
            }

            details.search-expand {
                summary.btn.btn-sm { "Show full entry" }
                div.entry-body {
                    @if let Some(body) = entry.preferred_body_html() {
                        // XSS-SAFETY: `SanitizedHtml` witness guarantees allowlist sanitization via `ammonia`.
                        (RawHtml::from_sanitized(body))
                    } @else if !entry.plain_text.trim().is_empty() {
                        p { (entry.plain_text.trim()) }
                    }
                }
            }

            footer.entry-actions {
                button.btn.btn-sm.entry-action-read
                    type="button"
                    data-action="toggle-read"
                {
                    @if is_read { "Keep unread" } @else { "Mark read" }
                }
                @if let Some(url) = &entry.url {
                    a.btn.btn-sm href=(url.as_str()) target="_blank" rel="noopener noreferrer" {
                        "Open original ↗"
                    }
                }
            }
        }
    }
}

fn url_encode_query(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(char::from(byte));
            }
            b' ' => out.push('+'),
            other => {
                out.push('%');
                let hi = HEX_DIGITS[usize::from(other >> 4)];
                let lo = HEX_DIGITS[usize::from(other & 0x0f)];
                out.push(char::from(hi));
                out.push(char::from(lo));
            }
        }
    }
    out
}
