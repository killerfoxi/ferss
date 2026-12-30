//! Shared document shell, top toolbar, collapsible sidebar, modals, and error page.

use ferss_core::{
    ArticleUrl, FeedId, FeedOverview, FolderId, FolderOverview, ReadFilter, ReadingFont,
    SidebarSummary, SortOrder, StreamScope, StreamViewMode, UiPreferences,
};
use maud::{DOCTYPE, Html, html};

use crate::auth::AuthenticatedUser;

use super::{feed_is_failing, monogram, monogram_hue, stream_url};

const THEME_INIT_SCRIPT: &str = r#"(function(){try{var t=localStorage.getItem("ferss-theme");if(t==="dark"||t==="light"){document.documentElement.dataset.theme=t;}else if(window.matchMedia&&window.matchMedia("(prefers-color-scheme:dark)").matches){document.documentElement.dataset.theme="dark";}else{document.documentElement.dataset.theme="light";}}catch(_){document.documentElement.dataset.theme="light";}})();"#;

const DRAG_HANDLE_SVG: &str = r#"<svg width="8" height="12" viewBox="0 0 8 12" fill="currentColor" aria-hidden="true" focusable="false"><circle cx="2" cy="2" r="1.1"/><circle cx="6" cy="2" r="1.1"/><circle cx="2" cy="6" r="1.1"/><circle cx="6" cy="6" r="1.1"/><circle cx="2" cy="10" r="1.1"/><circle cx="6" cy="10" r="1.1"/></svg>"#;

/// Which top-level navigation item is currently active in the sidebar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveNav {
    /// Home / Overview (`/`).
    Overview,
    /// All Items stream (`/stream/all`).
    AllItems,
    /// Filtered audit stream of muted entries (`/stream/filtered`).
    Filtered,
    /// Triage rules management page (`/filters`).
    Filters,
    /// Specific folder stream (`/stream/folder/{id}`).
    Folder(FolderId),
    /// Specific feed stream (`/stream/feed/{id}`).
    Feed(FeedId),
    /// Search results (`/search`).
    Search,
    /// Admin dashboard and user management (`/admin`, `/admin/users/{username}`).
    Admin,
}

/// Toolbar controls shown when viewing a stream page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamControls {
    /// Active stream scope.
    pub scope: StreamScope,
    /// Active display density.
    pub view: StreamViewMode,
    /// Active read filter.
    pub filter: ReadFilter,
    /// Active sort order.
    pub sort: SortOrder,
    /// Optional feed ID when viewing a single feed (scopes Refresh button).
    pub refresh_feed_id: Option<FeedId>,
}

/// Rendering context shared across all full HTML pages.
#[derive(Debug)]
pub struct PageContext<'a> {
    /// Browser `<title>` label (appended with `— ferss`).
    pub title: &'a str,
    /// Active sidebar highlight.
    pub active_nav: ActiveNav,
    /// Live sidebar navigation and unread/new counts.
    pub summary: &'a SidebarSummary,
    /// Persisted UI reading defaults for the settings modal.
    pub preferences: UiPreferences,
    /// Current query value pre-filled in the top-bar search box.
    pub search_query: &'a str,
    /// Stream-specific toolbar controls, if on a stream view.
    pub stream_controls: Option<StreamControls>,
    /// Optional per-session CSRF token emitted when password authentication is active.
    pub csrf_token: Option<&'a str>,
    /// Authenticated reverse-proxy user when trusted-proxy auth is active.
    pub current_user: Option<&'a AuthenticatedUser>,
}

/// Renders the shared `<head>` block including theme initialization and optional CSRF metadata.
#[must_use]
pub fn document_head(title: &str, csrf_token: Option<&str>) -> Html {
    html! {
        head {
            meta charset="utf-8";
            meta name="viewport" content="width=device-width, initial-scale=1";
            @if let Some(token) = csrf_token {
                meta name="csrf-token" content=(token);
            }
            title { (title) " — ferss" }
            // XSS-SAFETY: `THEME_INIT_SCRIPT` is a compile-time constant inline theme bootstrap.
            script { (Html::from_already_escaped_const(THEME_INIT_SCRIPT)) }
            link rel="icon" type="image/svg+xml" href="/assets/favicon.svg";
            link rel="stylesheet" href="/assets/style.css";
        }
    }
}

/// Renders the full HTML document shell wrapping `main_content`.
#[must_use]
pub fn page_shell(ctx: &PageContext<'_>, main_content: &Html) -> Html {
    let active_refresh_feed = ctx
        .stream_controls
        .and_then(|c| c.refresh_feed_id)
        .map(|id| id.to_string());

    html! {
        (DOCTYPE)
        html lang="en" data-reading-font=(ctx.preferences.reading_font.as_str()) {
            (document_head(ctx.title, ctx.csrf_token))
            body {
                div.app-shell {
                    (topbar(ctx, active_refresh_feed.as_deref()))
                    div.app-body {
                        (sidebar(ctx.summary, ctx.active_nav))
                        main #main-content.main-pane tabindex="-1" {
                            (main_content)
                        }
                    }
                }
                (subscribe_modal(ctx.summary))
                (settings_modal(ctx.preferences))
                (help_modal())
                (rename_modal())
                (confirm_modal())
                (sidebar_context_menu())
                div #chord-indicator.chord-indicator hidden aria-live="polite" {}
                div #toast-container.toast-container aria-live="polite" aria-atomic="false" {}
                script src="/assets/app.js" defer {}
            }
        }
    }
}

/// Renders a standalone styled error page when a page route returns an HTTP error.
#[must_use]
pub fn error_page(status: u16, heading: &str, message: &str) -> Html {
    let title = format!("{status} {heading}");
    html! {
        (DOCTYPE)
        html lang="en" {
            (document_head(&title, None))
            body.error-body {
                main.error-card role="alert" {
                    p.error-code { (status) }
                    h1 { (heading) }
                    p.error-message { (message) }
                    div.error-actions {
                        a.btn.btn-primary href="/" { "Back to Home" }
                        a.btn href="/stream/all" { "All Items" }
                    }
                }
            }
        }
    }
}

fn topbar(ctx: &PageContext<'_>, active_refresh_feed: Option<&str>) -> Html {
    html! {
        header.topbar {
            div.topbar-left {
                button #btn-toggle-sidebar.icon-btn
                    type="button"
                    title="Toggle sidebar (u)"
                    aria-label="Toggle sidebar"
                    aria-controls="sidebar"
                    aria-expanded="true"
                {
                    "☰"
                }
                a.brand href="/" {
                    img.brand-mark src="/assets/favicon.svg" alt="" width="26" height="26" aria-hidden="true";
                    span.brand-name { "ferss" }
                }
            }

            form.search-form action="/search" method="get" role="search" {
                input #search-input.search-input
                    type="search"
                    name="q"
                    value=(ctx.search_query)
                    placeholder="Search entries…"
                    aria-label="Search entries"
                    autocomplete="off";
                kbd.search-hint aria-hidden="true" { "/" }
            }

            div.topbar-actions {
                @if let Some(controls) = ctx.stream_controls {
                    (stream_toolbar(controls))
                }
                button #btn-subscribe.btn.btn-primary
                    type="button"
                    title="Subscribe to a feed (a)"
                    data-open-subscribe
                {
                    "+ Subscribe"
                }
                button #btn-refresh.btn
                    type="button"
                    title="Refresh feeds (r)"
                    data-feed-id=[active_refresh_feed]
                {
                    "↻ Refresh"
                }
                button #btn-settings.icon-btn
                    type="button"
                    title="Settings"
                    aria-label="Settings"
                {
                    "⚙"
                }
                button #btn-theme-toggle.icon-btn
                    type="button"
                    title="Toggle light/dark theme"
                    aria-label="Toggle theme"
                {
                    span.theme-icon-light aria-hidden="true" { "☾" }
                    span.theme-icon-dark aria-hidden="true" { "☀" }
                }
                button #btn-help.icon-btn
                    type="button"
                    title="Keyboard shortcuts (?)"
                    aria-label="Keyboard shortcuts"
                {
                    "?"
                }
                @if let Some(user) = ctx.current_user {
                    @if user.is_admin {
                        a #btn-admin.btn.btn-sm.is-active[ctx.active_nav == ActiveNav::Admin]
                            href="/admin"
                            title="Admin dashboard"
                        {
                            "Admin"
                        }
                    }
                    span.user-pill title=(format!("Signed in as {}", user.username.as_str())) {
                        (user.username.as_str())
                    }
                }
                @if let Some(token) = ctx.csrf_token {
                    form.logout-form action="/logout" method="post" {
                        input type="hidden" name="_csrf" value=(token);
                        button #btn-logout.btn type="submit" title="Sign out" { "Sign out" }
                    }
                }
            }
        }
    }
}

fn stream_toolbar(controls: StreamControls) -> Html {
    let expanded_url = stream_url(
        controls.scope,
        StreamViewMode::Expanded,
        controls.filter,
        controls.sort,
    );
    let list_url = stream_url(
        controls.scope,
        StreamViewMode::List,
        controls.filter,
        controls.sort,
    );
    let unread_url = stream_url(
        controls.scope,
        controls.view,
        ReadFilter::UnreadOnly,
        controls.sort,
    );
    let all_url = stream_url(
        controls.scope,
        controls.view,
        ReadFilter::All,
        controls.sort,
    );
    let newest_url = stream_url(
        controls.scope,
        controls.view,
        controls.filter,
        SortOrder::NewestFirst,
    );
    let oldest_url = stream_url(
        controls.scope,
        controls.view,
        controls.filter,
        SortOrder::OldestFirst,
    );

    html! {
        div.toolbar-controls data-current-view=(controls.view.as_str()) data-current-filter=(controls.filter.as_str()) data-current-sort=(controls.sort.as_str()) {
            div.segmented role="group" aria-label="View mode" {
                a.seg-btn.is-active[controls.view == StreamViewMode::Expanded]
                    href=(expanded_url)
                    data-view-link="expanded"
                    title="Expanded view (1)"
                { "Expanded" }
                a.seg-btn.is-active[controls.view == StreamViewMode::List]
                    href=(list_url)
                    data-view-link="list"
                    title="List view (2)"
                { "List" }
            }
            div.segmented role="group" aria-label="Read filter" {
                a.seg-btn.is-active[controls.filter == ReadFilter::UnreadOnly]
                    href=(unread_url)
                    title="Show unread only"
                { "Unread" }
                a.seg-btn.is-active[controls.filter == ReadFilter::All]
                    href=(all_url)
                    title="Show all entries"
                { "All" }
            }
            div.segmented role="group" aria-label="Sort order" {
                a.seg-btn.is-active[controls.sort == SortOrder::NewestFirst]
                    href=(newest_url)
                    title="Newest first"
                { "Newest" }
                a.seg-btn.is-active[controls.sort == SortOrder::OldestFirst]
                    href=(oldest_url)
                    title="Oldest first"
                { "Oldest" }
            }
            button #btn-mark-all-read.btn
                type="button"
                title="Mark all as read (Shift+A)"
            {
                "Mark all read"
            }
        }
    }
}

fn sidebar(summary: &SidebarSummary, active: ActiveNav) -> Html {
    html! {
        aside #sidebar.sidebar aria-label="Feed navigation" {
            nav.sidebar-nav {
                (sidebar_primary(summary, active))

                div.sidebar-controls {
                    button #btn-sidebar-unread-only.sidebar-mini-btn
                        type="button"
                        aria-pressed="false"
                        title="Hide feeds with no unread entries"
                    {
                        "Unread only"
                    }
                    button #btn-new-folder.sidebar-mini-btn
                        type="button"
                        aria-expanded="false"
                        aria-controls="new-folder-form"
                    {
                        "+ Folder"
                    }
                }

                form #new-folder-form.sidebar-folder-form hidden {
                    input #new-folder-name.input-compact
                        type="text"
                        name="name"
                        placeholder="Folder name"
                        maxlength="120"
                        required;
                    button.btn.btn-sm.btn-primary type="submit" { "Add" }
                }

                @if !summary.folders.is_empty() {
                    div.sidebar-section {
                        h2.sidebar-heading { "Folders" }
                        div.sidebar-folder-list data-folder-list {
                            @for folder_ov in &summary.folders {
                                (sidebar_folder(folder_ov, active))
                            }
                        }
                    }
                }

                @if !summary.folders.is_empty() || !summary.uncategorized.is_empty() {
                    div.sidebar-section.sidebar-uncategorized.is-empty[summary.uncategorized.is_empty()]
                        data-drop-folder-id=""
                        data-drop-folder-name="Uncategorized"
                    {
                        h2.sidebar-heading { "Uncategorized" }
                        ul.sidebar-feed-list data-folder-feed-list="" {
                            @for feed_ov in &summary.uncategorized {
                                (sidebar_feed_item(feed_ov, active))
                            }
                        }
                        p.sidebar-drop-hint { "Drop here to remove from folder" }
                    }
                }

                @if summary.folders.is_empty() && summary.uncategorized.is_empty() {
                    p.sidebar-empty { "No feeds yet. Click + Subscribe to add one." }
                }
            }
        }
        div #sidebar-backdrop.sidebar-backdrop hidden {}
    }
}

fn sidebar_primary(summary: &SidebarSummary, active: ActiveNav) -> Html {
    html! {
        ul.sidebar-primary {
            li {
                a.sidebar-link.is-active[active == ActiveNav::Overview] href="/" {
                    span.sidebar-icon aria-hidden="true" { "⌂" }
                    span.sidebar-label { "Home" }
                    @if summary.total_new > 0 {
                        span #sidebar-total-new.sidebar-new-badge title="New since last visit" {
                            "+" (summary.total_new)
                        }
                    }
                }
            }
            li {
                a.sidebar-link.is-active[active == ActiveNav::AllItems] href="/stream/all" {
                    span.sidebar-icon aria-hidden="true" { "▤" }
                    span.sidebar-label { "All Items" }
                    span #sidebar-total-unread.sidebar-count.is-zero[summary.total_unread == 0]
                        data-mark-read-scope="all"
                        title="Click to mark all items as read"
                    {
                        (summary.total_unread)
                    }
                }
            }
            li {
                a.sidebar-link.is-active[active == ActiveNav::Filtered] href="/stream/filtered" {
                    span.sidebar-icon aria-hidden="true" { "⊘" }
                    span.sidebar-label { "Filtered" }
                    span #sidebar-total-filtered.sidebar-count.is-zero[summary.total_filtered == 0]
                        title="Muted entries in Filtered audit stream"
                    {
                        (summary.total_filtered)
                    }
                }
            }
            li {
                a.sidebar-link.is-active[active == ActiveNav::Filters] href="/filters" {
                    span.sidebar-icon aria-hidden="true" { "⚡" }
                    span.sidebar-label { "Filters" }
                }
            }
        }
    }
}

fn sidebar_folder(folder_ov: &FolderOverview, active: ActiveNav) -> Html {
    let folder_id = folder_ov.folder.id;
    html! {
        details.sidebar-folder open
            data-folder-id=(folder_id)
            data-drop-folder-id=(folder_id)
            data-drop-folder-name=(folder_ov.folder.name.as_str())
            data-unread-count=(folder_ov.unread_count)
        {
            summary.sidebar-folder-summary {
                a.sidebar-folder-link.is-active[active == ActiveNav::Folder(folder_id)]
                    href=(format!("/stream/folder/{folder_id}"))
                    draggable="true"
                {
                    span.drag-handle aria-hidden="true" {
                        // XSS-SAFETY: `DRAG_HANDLE_SVG` is a compile-time constant decorative grip icon.
                        (Html::from_already_escaped_const(DRAG_HANDLE_SVG))
                    }
                    span.sidebar-label { (folder_ov.folder.name.as_str()) }
                    span.sidebar-count.is-zero[folder_ov.unread_count == 0]
                        data-folder-unread-id=(folder_id)
                        data-mark-read-scope=(format!("folder:{folder_id}"))
                        title="Click to mark folder as read"
                    {
                        (folder_ov.unread_count)
                    }
                }
            }
            ul.sidebar-feed-list data-folder-feed-list=(folder_id) {
                @for feed_ov in &folder_ov.feeds {
                    (sidebar_feed_item(feed_ov, active))
                }
            }
        }
    }
}

fn sidebar_feed_item(feed_ov: &FeedOverview, active: ActiveNav) -> Html {
    let feed = &feed_ov.feed;
    let title = feed.display_title();
    let is_failing = feed_is_failing(feed);
    let hue = monogram_hue(title);
    let folder_id_attr = feed.folder_id.map_or_else(String::new, |id| id.to_string());

    html! {
        li.sidebar-feed
            data-feed-id=(feed.id)
            data-folder-id=(folder_id_attr)
            data-feed-title=(title)
            data-site-url=[feed.site_url.as_ref().map(ArticleUrl::as_str)]
            data-unread-count=(feed_ov.unread_count)
        {
            a.sidebar-feed-link.is-active[active == ActiveNav::Feed(feed.id)]
                href=(format!("/stream/feed/{}", feed.id))
                title=(title)
                draggable="true"
            {
                span.drag-handle aria-hidden="true" {
                    // XSS-SAFETY: `DRAG_HANDLE_SVG` is a compile-time constant decorative grip icon.
                    (Html::from_already_escaped_const(DRAG_HANDLE_SVG))
                }
                span.monogram.(format!("monogram-{hue}")) aria-hidden="true" {
                    (monogram(title))
                }
                span.sidebar-label { (title) }
                @if is_failing {
                    span.sidebar-warn title=[feed.last_error.as_deref()] aria-label="Fetch error" { "!" }
                }
                span.sidebar-count.is-zero[feed_ov.unread_count == 0]
                    data-feed-unread-id=(feed.id)
                    data-mark-read-scope=(format!("feed:{}", feed.id))
                    title="Click to mark feed as read"
                {
                    (feed_ov.unread_count)
                }
            }
        }
    }
}

fn subscribe_modal(summary: &SidebarSummary) -> Html {
    html! {
        div #subscribe-modal.modal hidden role="dialog" aria-modal="true" aria-labelledby="subscribe-modal-title" {
            div.modal-backdrop data-close-modal {}
            div.modal-card {
                div.modal-header {
                    h2 #subscribe-modal-title { "Subscribe to a feed" }
                    button.icon-btn type="button" data-close-modal aria-label="Close modal" { "×" }
                }

                div #subscribe-step-discover.modal-body {
                    p.modal-hint {
                        "Paste any website, blog, YouTube channel, Reddit, GitHub repo, or direct RSS/Atom/JSON Feed URL."
                    }
                    form #discover-form.stack-form {
                        label.field-label for="subscribe-url-input" { "Website or feed URL" }
                        input #subscribe-url-input.input
                            type="text"
                            inputmode="url"
                            name="url"
                            placeholder="https://example.com or example.com/feed.xml"
                            autocomplete="off"
                            required;
                        div #discover-progress.discover-progress hidden aria-live="polite" {
                            span.css-spinner aria-hidden="true" {}
                            span { "Checking page for RSS, Atom, and JSON feeds…" }
                        }
                        div #subscribe-error.form-error hidden role="alert" {}
                        div.modal-footer {
                            button.btn type="button" data-close-modal { "Cancel" }
                            button #btn-discover.btn.btn-primary type="submit" { "Discover" }
                        }
                    }
                }

                div #subscribe-step-confirm.modal-body hidden {
                    form #subscribe-confirm-form.stack-form {
                        div #subscribe-candidates.candidate-list {}

                        div.field-row {
                            label.field-label for="subscribe-custom-title" { "Custom title (optional, single feed)" }
                            input #subscribe-custom-title.input
                                type="text"
                                name="custom_title"
                                placeholder="Leave blank to use discovered title";
                        }

                        div.field-row {
                            label.field-label for="subscribe-folder" { "Folder" }
                            select #subscribe-folder.select name="folder_id" {
                                option value="" { "Uncategorized" }
                                @for folder_ov in &summary.folders {
                                    option value=(folder_ov.folder.id) { (folder_ov.folder.name.as_str()) }
                                }
                            }
                        }

                        div.field-row {
                            label.field-label for="subscribe-full-text-mode" { "Full-text extraction" }
                            select #subscribe-full-text-mode.select name="full_text_mode" {
                                option value="manual" { "Manual (press f or click Full text)" }
                                option value="on_expand" { "Auto-fetch on expand (when opening an entry)" }
                                option value="on_poll" { "Auto-fetch on poll (background + on expand)" }
                            }
                        }

                        div #subscribe-confirm-error.form-error hidden role="alert" {}

                        div.modal-footer {
                            button #btn-subscribe-back.btn type="button" { "← Back" }
                            button #btn-confirm-subscribe.btn.btn-primary type="submit" { "Subscribe" }
                        }
                    }
                }

                (subscribe_progress_step())
            }
        }
    }
}

fn subscribe_progress_step() -> Html {
    const STAGES: &[(&str, &str)] = &[
        ("saving", "Save subscription"),
        ("fetching", "Fetch feed"),
        ("parsing", "Parse entries"),
        ("classifying", "Apply filter rules"),
        ("saving_entries", "Save entries"),
        ("extracting_full_text", "Extract full articles"),
    ];

    html! {
        div #subscribe-step-progress.modal-body hidden {
            p #subscribe-progress-feed-label.progress-feed-label {}
            div.progress-ring-wrap {
                div #subscribe-progress-ring.progress-ring
                    role="progressbar"
                    aria-valuemin="0"
                    aria-valuemax="100"
                    aria-valuenow="0"
                {
                    div.progress-ring-inner {
                        span #subscribe-progress-percent.progress-ring-percent { "0%" }
                    }
                }
            }
            p #subscribe-progress-detail.progress-detail aria-live="polite" { "Preparing…" }
            ol #subscribe-progress-steps.progress-steps {
                @for (stage, label) in STAGES {
                    li.progress-step.is-pending data-stage=(*stage) {
                        span.progress-step-icon aria-hidden="true" { "○" }
                        span.progress-step-label { (*label) }
                        span.progress-step-count {}
                    }
                }
            }
            div #subscribe-progress-error.form-error hidden role="alert" {}
            div #subscribe-progress-actions.modal-footer hidden {
                button #btn-subscribe-progress-back.btn type="button" { "← Back" }
            }
        }
    }
}

fn settings_modal(preferences: UiPreferences) -> Html {
    html! {
        div #settings-modal.modal hidden role="dialog" aria-modal="true" aria-labelledby="settings-modal-title" {
            div.modal-backdrop data-close-modal {}
            div.modal-card {
                div.modal-header {
                    h2 #settings-modal-title { "Settings" }
                    button.icon-btn type="button" data-close-modal aria-label="Close settings" { "×" }
                }
                div.modal-body {
                    p.modal-hint {
                        "Choose default stream options used when no view, filter, or sort URL override is present."
                    }
                    form #settings-form.stack-form {
                        div.field-row {
                            label.field-label for="settings-default-view" { "Default view" }
                            select #settings-default-view.select name="default_view" {
                                option value="expanded" selected[preferences.default_view == StreamViewMode::Expanded] {
                                    "Expanded (full entries)"
                                }
                                option value="list" selected[preferences.default_view == StreamViewMode::List] {
                                    "List (collapsed headlines)"
                                }
                            }
                        }

                        div.field-row {
                            label.field-label for="settings-default-filter" { "Default filter" }
                            select #settings-default-filter.select name="default_filter" {
                                option value="unread" selected[preferences.default_filter == ReadFilter::UnreadOnly] {
                                    "Unread only"
                                }
                                option value="all" selected[preferences.default_filter == ReadFilter::All] {
                                    "All entries"
                                }
                            }
                        }

                        div.field-row {
                            label.field-label for="settings-default-sort" { "Default sort" }
                            select #settings-default-sort.select name="default_sort" {
                                option value="newest" selected[preferences.default_sort == SortOrder::NewestFirst] {
                                    "Newest first"
                                }
                                option value="oldest" selected[preferences.default_sort == SortOrder::OldestFirst] {
                                    "Oldest first"
                                }
                            }
                        }

                        div.field-row {
                            label.field-label for="settings-reading-font" { "Reading font" }
                            select #settings-reading-font.select name="reading_font" {
                                option value="sans" selected[preferences.reading_font == ReadingFont::Sans] {
                                    "IBM Plex Sans"
                                }
                                option value="serif" selected[preferences.reading_font == ReadingFont::Serif] {
                                    "Literata (editorial serif)"
                                }
                                option value="system" selected[preferences.reading_font == ReadingFont::System] {
                                    "System UI"
                                }
                            }
                        }

                        div #settings-error.form-error hidden role="alert" {}

                        p.settings-link-row {
                            a.muted-link href="/filters" { "Manage filter rules →" }
                        }

                        div.modal-footer {
                            button.btn type="button" data-close-modal { "Cancel" }
                            button #btn-save-settings.btn.btn-primary type="submit" { "Save settings" }
                        }
                    }
                }
            }
        }
    }
}

fn help_modal() -> Html {
    const SHORTCUTS: &[(&str, &str)] = &[
        ("j", "Next entry (expands in List view, marks read)"),
        ("k", "Previous entry (expands in List view, marks read)"),
        (
            "Space",
            "Scroll down within active entry; at bottom, advance",
        ),
        (
            "Shift+Space",
            "Scroll up within active entry; at top, go previous",
        ),
        ("n / p", "Scan next / previous headline without expanding"),
        ("o / Enter", "Expand / collapse active entry in List view"),
        ("m", "Toggle active entry Read / Unread (Keep Unread)"),
        ("v", "Open active entry's original URL in a new tab"),
        ("f", "Fetch / toggle full-article Readability extraction"),
        ("Shift+A", "Mark all entries in current view as read (Undo)"),
        ("r", "Refresh current feed (or all feeds)"),
        ("1 / 2", "Switch to Expanded view / List view"),
        ("u", "Toggle left sidebar visibility"),
        ("a", "Open Subscribe modal"),
        ("/", "Focus full-text search input"),
        ("g then h", "Go to Home Overview"),
        ("g then a", "Go to All Items"),
        ("?", "Toggle this keyboard shortcuts overlay"),
        ("Esc", "Close active modal or blur search input"),
    ];

    html! {
        div #help-modal.modal hidden role="dialog" aria-modal="true" aria-labelledby="help-modal-title" {
            div.modal-backdrop data-close-modal {}
            div.modal-card.modal-card-wide {
                div.modal-header {
                    h2 #help-modal-title { "Keyboard shortcuts" }
                    button.icon-btn type="button" data-close-modal aria-label="Close shortcuts help" { "×" }
                }
                div.modal-body {
                    table.shortcut-table {
                        tbody {
                            @for (key, desc) in SHORTCUTS {
                                tr {
                                    td.shortcut-key { kbd { (*key) } }
                                    td.shortcut-desc { (*desc) }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

const fn sidebar_context_menu() -> Html {
    html! {
        div #sidebar-context-menu.context-menu
            hidden
            role="menu"
            aria-label="Sidebar actions"
        {}
    }
}

const fn rename_modal() -> Html {
    html! {
        div #rename-modal.modal hidden role="dialog" aria-modal="true" aria-labelledby="rename-modal-title" {
            div.modal-backdrop data-close-modal {}
            div.modal-card {
                div.modal-header {
                    h2 #rename-modal-title { "Rename" }
                    button.icon-btn type="button" data-close-modal aria-label="Close modal" { "×" }
                }
                div.modal-body {
                    form #rename-form.stack-form {
                        div.field-row {
                            label #rename-label.field-label for="rename-input" { "Name" }
                            input #rename-input.input
                                type="text"
                                name="name"
                                maxlength="120"
                                autocomplete="off";
                        }
                        p #rename-hint.modal-hint hidden {}
                        div #rename-error.form-error hidden role="alert" {}
                        div.modal-footer {
                            button.btn type="button" data-close-modal { "Cancel" }
                            button #btn-rename-submit.btn.btn-primary type="submit" { "Save" }
                        }
                    }
                }
            }
        }
    }
}

const fn confirm_modal() -> Html {
    html! {
        div #confirm-modal.modal hidden role="dialog" aria-modal="true" aria-labelledby="confirm-modal-title" {
            div.modal-backdrop data-close-modal {}
            div.modal-card {
                div.modal-header {
                    h2 #confirm-modal-title { "Confirm" }
                    button.icon-btn type="button" data-close-modal aria-label="Close modal" { "×" }
                }
                div.modal-body {
                    p #confirm-modal-message.modal-hint {}
                    div #confirm-error.form-error hidden role="alert" {}
                    div.modal-footer {
                        button.btn type="button" data-close-modal { "Cancel" }
                        button #btn-confirm-submit.btn.btn-danger type="button" { "Confirm" }
                    }
                }
            }
        }
    }
}
