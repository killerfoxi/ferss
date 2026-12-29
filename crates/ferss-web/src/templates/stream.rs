//! Stream view templates for All Items, Folder, and Feed views (Expanded & List modes).

use ferss_core::{
    Feed, FilterState, Folder, FullTextMode, ReadFilter, SidebarSummary, SortOrder, StreamEntry,
    StreamScope, StreamViewMode, UnixMillis,
};
use maud::{Html, html};

use super::{
    RawHtml, entry_display_title, entry_header, format_relative_time, list_snippet, scope_kind,
    stream_url, triage_badge,
};

/// Context describing which stream scope header to render.
#[derive(Debug)]
pub enum StreamHeader<'a> {
    /// All Items aggregate stream.
    All {
        /// Total unread count across all feeds.
        total_unread: u64,
    },
    /// Filtered audit stream listing muted entries.
    Filtered {
        /// Total muted count across all feeds.
        total_filtered: u64,
    },
    /// Single folder stream with inline rename/delete controls.
    Folder {
        /// Folder metadata.
        folder: &'a Folder,
        /// Unread count across feeds in this folder.
        unread_count: u64,
    },
    /// Single feed stream with error banner and inline settings popover.
    Feed {
        /// Feed metadata.
        feed: &'a Feed,
        /// Unread count for this feed.
        unread_count: u64,
        /// Available folders for the "Move to folder" selector.
        summary: &'a SidebarSummary,
    },
}

impl StreamHeader<'_> {
    /// Returns the canonical [`StreamScope`] implied by this header variant.
    #[must_use]
    pub const fn scope(&self) -> StreamScope {
        match self {
            Self::All { .. } => StreamScope::All,
            Self::Filtered { .. } => StreamScope::Filtered,
            Self::Folder { folder, .. } => StreamScope::Folder(folder.id),
            Self::Feed { feed, .. } => StreamScope::Feed(feed.id),
        }
    }
}

/// Parameters for rendering a full stream page.
#[derive(Debug)]
pub struct StreamPage<'a> {
    /// Scope-specific header details (also encodes the [`StreamScope`]).
    pub header: StreamHeader<'a>,
    /// Loaded entries for this page.
    pub entries: &'a [StreamEntry],
    /// Display mode (`Expanded` or `List`).
    pub view: StreamViewMode,
    /// Active read filter.
    pub filter: ReadFilter,
    /// Active sort order.
    pub sort: SortOrder,
    /// Snapshot timestamp bounding `Shift+A` Mark All Read.
    pub snapshot_at: UnixMillis,
    /// Whether additional entries exist beyond this page.
    pub has_more: bool,
    /// Next offset to request when clicking "Load more".
    pub next_offset: u32,
}

/// Renders the full stream main pane content.
#[must_use]
pub fn render(page: &StreamPage<'_>) -> Html {
    let scope = page.header.scope();
    let scope_id = match scope {
        StreamScope::All | StreamScope::Filtered => String::new(),
        StreamScope::Folder(id) => id.to_string(),
        StreamScope::Feed(id) => id.to_string(),
    };

    html! {
        section #stream-container.stream-page
            data-scope=(scope_kind(scope))
            data-scope-id=(scope_id)
            data-view=(page.view.as_str())
            data-filter=(page.filter.as_str())
            data-sort=(page.sort.as_str())
            data-snapshot-at=(page.snapshot_at.as_millis())
        {
            (render_scope_header(&page.header))

            @if page.entries.is_empty() {
                div.empty-state {
                    @if scope == StreamScope::Filtered {
                        h2 { "No muted entries" }
                        p { "Entries muted by your triage rules appear here so you can audit or unmute them." }
                        a.btn href="/filters" { "Manage filter rules" }
                    } @else if page.filter == ReadFilter::UnreadOnly {
                        h2 { "All caught up" }
                        p { "No unread entries in this view." }
                        a.btn href=(stream_url(scope, page.view, ReadFilter::All, page.sort)) {
                            "Show all entries"
                        }
                    } @else {
                        h2 { "No entries yet" }
                        p { "Try refreshing to fetch the latest posts." }
                    }
                }
            } @else {
                div #entries-list.entries-list.(view_class(page.view)) {
                    @for (idx, entry) in page.entries.iter().enumerate() {
                        (render_entry(entry, page.view, page.snapshot_at, idx == 0))
                    }
                }

                @if page.has_more {
                    div.load-more-wrap {
                        button #btn-load-more.btn
                            type="button"
                            data-next-offset=(page.next_offset)
                        {
                            "Load more entries"
                        }
                    }
                }
            }
        }
    }
}

/// Renders a batch of entry cards as an HTML fragment for pagination (`GET /api/stream/entries`).
#[must_use]
pub fn render_entries_fragment(
    entries: &[StreamEntry],
    view: StreamViewMode,
    now: UnixMillis,
) -> Html {
    html! {
        @for entry in entries {
            (render_entry(entry, view, now, false))
        }
    }
}

fn render_scope_header(header: &StreamHeader<'_>) -> Html {
    match header {
        StreamHeader::All { total_unread } => html! {
            header.stream-header {
                div.stream-title-row {
                    h1.page-title { "All Items" }
                    span.header-count { (total_unread) " unread" }
                }
            }
        },
        StreamHeader::Filtered { total_filtered } => html! {
            header.stream-header {
                div.stream-title-row {
                    div.stream-title-group {
                        h1.page-title { "Filtered" }
                        span.header-count { (total_filtered) " muted" }
                    }
                    a.btn.btn-sm href="/filters" { "Manage rules →" }
                }
            }
        },
        StreamHeader::Folder {
            folder,
            unread_count,
        } => render_folder_header(folder, *unread_count),
        StreamHeader::Feed {
            feed,
            unread_count,
            summary,
        } => render_feed_header(feed, *unread_count, summary),
    }
}

fn render_folder_header(folder: &Folder, unread_count: u64) -> Html {
    html! {
        header.stream-header {
            div.stream-title-row {
                div.stream-title-group {
                    h1.page-title { (folder.name.as_str()) }
                    span.header-count { (unread_count) " unread" }
                }
                details.settings-popover.folder-settings {
                    summary.btn.btn-sm { "Folder settings" }
                    div.settings-panel {
                        form #folder-rename-form.stack-form data-folder-id=(folder.id) {
                            label.field-label for="folder-rename-input" { "Rename folder" }
                            input #folder-rename-input.input
                                type="text"
                                name="name"
                                value=(folder.name.as_str())
                                maxlength="120"
                                required;
                            div.settings-actions {
                                button.btn.btn-sm.btn-primary type="submit" { "Save" }
                                button #btn-delete-folder.btn.btn-sm.btn-danger
                                    type="button"
                                    data-folder-id=(folder.id)
                                {
                                    "Delete folder"
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

fn render_feed_header(feed: &Feed, unread_count: u64, summary: &SidebarSummary) -> Html {
    html! {
        header.stream-header {
            div.stream-title-row {
                div.stream-title-group {
                    h1.page-title { (feed.display_title()) }
                    span.header-count { (unread_count) " unread" }
                    @if let Some(site_url) = &feed.site_url {
                        a.site-link href=(site_url.as_str()) target="_blank" rel="noopener noreferrer" {
                            "Website ↗"
                        }
                    }
                }
                (render_feed_settings_popover(feed, summary))
            }

            @if let Some(error) = &feed.last_error {
                div.error-banner role="alert" {
                    strong { "Last fetch failed" }
                    @if feed.consecutive_failures > 0 {
                        " (" (feed.consecutive_failures) " consecutive): "
                    } @else {
                        ": "
                    }
                    (error)
                }
            }
        }
    }
}

fn render_feed_settings_popover(feed: &Feed, summary: &SidebarSummary) -> Html {
    html! {
        details.settings-popover.feed-settings {
            summary.btn.btn-sm { "Feed settings" }
            div.settings-panel {
                form #feed-settings-form.stack-form data-feed-id=(feed.id) {
                    label.field-label for="feed-custom-title" { "Display title override" }
                    input #feed-custom-title.input
                        type="text"
                        name="custom_title"
                        value=[feed.custom_title.as_ref().map(AsRef::as_ref)]
                        placeholder=(feed.title.as_str());

                    label.field-label for="feed-folder-select" { "Folder" }
                    select #feed-folder-select.select name="folder_id" {
                        option value="" selected[feed.folder_id.is_none()] { "Uncategorized" }
                        @for folder_ov in &summary.folders {
                            option
                                value=(folder_ov.folder.id)
                                selected[feed.folder_id == Some(folder_ov.folder.id)]
                            {
                                (folder_ov.folder.name.as_str())
                            }
                        }
                    }

                    label.field-label for="feed-full-text-mode" { "Full-text extraction" }
                    select #feed-full-text-mode.select name="full_text_mode" {
                        option value="manual" selected[feed.full_text_mode == FullTextMode::Manual] {
                            "Manual (press f or click Full text)"
                        }
                        option value="on_expand" selected[feed.full_text_mode == FullTextMode::OnExpand] {
                            "Auto-fetch on expand (when opening an entry)"
                        }
                        option value="on_poll" selected[feed.full_text_mode == FullTextMode::OnPoll] {
                            "Auto-fetch on poll (background + on expand)"
                        }
                    }

                    p.settings-meta {
                        "Feed URL: "
                        a.muted-link href=(feed.feed_url.as_str()) target="_blank" rel="noopener noreferrer" {
                            (feed.feed_url.as_str())
                        }
                    }

                    p.settings-meta {
                        a.muted-link href=(format!("/filters?feed={}", feed.id)) {
                            "Filter rules for this feed →"
                        }
                    }

                    div.settings-actions {
                        button.btn.btn-sm.btn-primary type="submit" { "Save" }
                        button #btn-feed-refresh.btn.btn-sm
                            type="button"
                            data-feed-id=(feed.id)
                        {
                            "Refresh"
                        }
                        button #btn-unsubscribe-feed.btn.btn-sm.btn-danger
                            type="button"
                            data-feed-id=(feed.id)
                        {
                            "Unsubscribe"
                        }
                    }
                }
            }
        }
    }
}

fn render_entry(entry: &StreamEntry, view: StreamViewMode, now: UnixMillis, active: bool) -> Html {
    let is_read = entry.read_state.is_read();
    let is_expanded = view == StreamViewMode::Expanded;
    let has_full_text = entry.full_text_html.is_some();
    let title = entry_display_title(&entry.title);
    let rel_time = format_relative_time(entry.published_at, now);

    let is_highlighted = entry.filter_state == FilterState::Highlighted;
    let is_muted = entry.filter_state == FilterState::Muted;

    html! {
        article.entry
            .is-read[is_read]
            .is-unread[!is_read]
            .is-new[entry.is_new]
            .is-expanded[is_expanded]
            .is-collapsed[!is_expanded]
            .is-active[active]
            .is-showing-full-text[has_full_text]
            .is-highlighted[is_highlighted]
            .is-muted[is_muted]
            id=(format!("entry-{}", entry.id))
            data-entry-id=(entry.id)
            data-feed-id=(entry.feed_id)
            data-read=(is_read)
            data-new=(entry.is_new)
            data-filter-state=(entry.filter_state.as_str())
            data-url=[entry.url.as_ref().map(AsRef::as_ref)]
            data-fetched-at=(entry.fetched_at.as_millis())
            data-has-full-text=(has_full_text)
            data-auto-full-text=(entry.full_text_mode.fetches_on_expand())
            data-body-mode=(if has_full_text { "full" } else { "feed" })
            data-expanded=(is_expanded)
        {
            @if view == StreamViewMode::List {
                (render_entry_row(entry, title, &rel_time))
            }
            (render_entry_expandable(entry, title, &rel_time, is_read, is_expanded, has_full_text))
        }
    }
}

fn render_entry_row(entry: &StreamEntry, title: &str, rel_time: &str) -> Html {
    let snippet = list_snippet(&entry.plain_text);
    let is_muted = entry.filter_state == FilterState::Muted;
    html! {
        div.entry-row.has-unmute[is_muted] data-toggle-expand {
            span.entry-row-feed {
                @if entry.is_new {
                    span.new-dot title="New since last visit" aria-label="New" {}
                }
                (entry.feed_title.as_str())
            }
            span.entry-row-main {
                (triage_badge(entry))
                span.entry-row-title { (title) }
                @if !snippet.is_empty() {
                    span.entry-row-snippet { " — " (snippet) }
                }
            }
            @if is_muted {
                button.btn.btn-sm.entry-action-unmute.entry-row-unmute
                    type="button"
                    data-action="unmute"
                    data-unmute-entry-id=(entry.id)
                    title="Unmute and restore to unread"
                {
                    "Unmute"
                }
            }
            time.entry-row-time datetime=(entry.published_at.as_millis()) { (rel_time) }
        }
    }
}

fn render_entry_expandable(
    entry: &StreamEntry,
    title: &str,
    rel_time: &str,
    is_read: bool,
    is_expanded: bool,
    has_full_text: bool,
) -> Html {
    html! {
        div.entry-expandable hidden[!is_expanded] {
            (entry_header(entry, title, rel_time))

            span.full-text-badge { "Full article" }

            div.entry-body {
                @if let Some(sanitized) = entry.preferred_body_html() {
                    // XSS-SAFETY: `SanitizedHtml` witness guarantees allowlist sanitization via `ammonia`.
                    (RawHtml::from_sanitized(sanitized))
                } @else if !entry.plain_text.trim().is_empty() {
                    p { (entry.plain_text.trim()) }
                } @else {
                    p.muted { "No preview content provided by feed." }
                }
            }

            footer.entry-actions {
                @if entry.filter_state == FilterState::Muted {
                    button.btn.btn-sm.entry-action-unmute
                        type="button"
                        data-action="unmute"
                        data-unmute-entry-id=(entry.id)
                        title="Unmute and restore to unread"
                    {
                        "Unmute"
                    }
                }
                button.btn.btn-sm.entry-action-read
                    type="button"
                    data-action="toggle-read"
                    title="Toggle read / unread (m)"
                {
                    @if is_read { "Keep unread" } @else { "Mark read" }
                }
                @if let Some(url) = &entry.url {
                    button.btn.btn-sm.entry-action-full-text
                        .is-active[has_full_text]
                        type="button"
                        data-action="full-text"
                        title=(if has_full_text { "Full article already loaded (f)" } else { "Fetch full article text (f)" })
                    {
                        @if has_full_text { "Full text loaded" } @else { "Full text" }
                    }
                    a.btn.btn-sm.entry-action-open
                        href=(url.as_str())
                        target="_blank"
                        rel="noopener noreferrer"
                        title="Open original article (v)"
                    {
                        "Open original ↗"
                    }
                }
            }
        }
    }
}

const fn view_class(view: StreamViewMode) -> &'static str {
    match view {
        StreamViewMode::Expanded => "view-expanded",
        StreamViewMode::List => "view-list",
    }
}
