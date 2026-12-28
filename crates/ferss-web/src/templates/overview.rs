//! Home / Overview page template summarizing feeds, unread/new counts, and fetch health.

use ferss_core::{FeedOverview, Folder, SidebarSummary, UnixMillis};
use maud::{Html, html};

use super::{feed_is_failing, format_relative_time, monogram, monogram_hue, truncate_text};

const ERROR_PREVIEW_MAX_CHARS: usize = 64;

struct FlatFeedRow<'a> {
    overview: &'a FeedOverview,
    folder: Option<&'a Folder>,
}

/// Renders the Home Overview main pane content.
#[must_use]
pub fn render(summary: &SidebarSummary, now: UnixMillis) -> Html {
    let rows = collect_sorted_rows(summary);
    let total_feeds = rows.len();
    let failing_feeds = rows
        .iter()
        .filter(|r| feed_is_failing(&r.overview.feed))
        .count();

    html! {
        section.overview-page {
            div.page-header {
                h1.page-title { "Home Overview" }
                div.page-actions {
                    a.btn.btn-primary href="/stream/all?filter=unread" { "Read all unread" }
                    button #btn-clear-new.btn type="button" { "Clear new markers" }
                    button #btn-refresh-all.btn type="button" { "Refresh all" }
                    button.btn type="button" data-open-subscribe { "+ Subscribe" }
                }
            }

            (render_stat_strip(summary, total_feeds, failing_feeds))

            @if rows.is_empty() {
                div.empty-state {
                    img.empty-logo src="/assets/logo.svg" alt="ferss logo" width="88" height="88";
                    h2 { "Your reader is empty" }
                    p {
                        "Paste any website, blog, YouTube channel, Reddit, GitHub repo, or direct feed URL to start reading."
                    }
                    button.btn.btn-primary type="button" data-open-subscribe { "+ Subscribe to a feed" }
                }
            } @else {
                div.table-wrap {
                    table.overview-table {
                        thead {
                            tr {
                                th { "Feed" }
                                th { "Folder" }
                                th.num { "Unread" }
                                th.num { "New" }
                                th { "Last Fetched" }
                                th { "Health" }
                            }
                        }
                        tbody {
                            @for row in &rows {
                                (render_feed_row(row, now))
                            }
                        }
                    }
                }
            }
        }
    }
}

fn collect_sorted_rows(summary: &SidebarSummary) -> Vec<FlatFeedRow<'_>> {
    let mut rows: Vec<FlatFeedRow<'_>> = summary
        .folders
        .iter()
        .flat_map(|folder_ov| {
            folder_ov.feeds.iter().map(move |overview| FlatFeedRow {
                overview,
                folder: Some(&folder_ov.folder),
            })
        })
        .chain(summary.uncategorized.iter().map(|overview| FlatFeedRow {
            overview,
            folder: None,
        }))
        .collect();

    rows.sort_by(|a, b| {
        b.overview
            .unread_count
            .cmp(&a.overview.unread_count)
            .then_with(|| {
                let left = a.overview.feed.display_title().bytes();
                let right = b.overview.feed.display_title().bytes();
                left.map(|ch| ch.to_ascii_lowercase())
                    .cmp(right.map(|ch| ch.to_ascii_lowercase()))
            })
    });
    rows
}

fn render_stat_strip(summary: &SidebarSummary, total_feeds: usize, failing_feeds: usize) -> Html {
    html! {
        div.stat-strip {
            div.stat-card {
                span.stat-label { "Total Unread" }
                span #overview-total-unread.stat-value { (summary.total_unread) }
            }
            div.stat-card {
                span.stat-label { "New Since Last Visit" }
                span #overview-total-new.stat-value.stat-value-accent {
                    @if summary.total_new > 0 {
                        span.new-dot aria-hidden="true" {}
                        " "
                    }
                    (summary.total_new)
                }
            }
            div.stat-card {
                span.stat-label { "Subscribed Feeds" }
                span.stat-value { (total_feeds) }
            }
            @if failing_feeds > 0 {
                div.stat-card.stat-card-warn {
                    span.stat-label { "Failing Feeds" }
                    span.stat-value { (failing_feeds) }
                }
            }
        }
    }
}

fn render_feed_row(row: &FlatFeedRow<'_>, now: UnixMillis) -> Html {
    let feed = &row.overview.feed;
    let title = feed.display_title();
    let hue = monogram_hue(title);
    let last_fetched = feed
        .last_fetched_at
        .map_or_else(|| "never".to_owned(), |ts| format_relative_time(ts, now));
    let is_failing = feed_is_failing(feed);

    html! {
        tr.overview-row.is-failing[is_failing]
            data-feed-id=(feed.id)
        {
            td.feed-cell {
                a.feed-link href=(format!("/stream/feed/{}", feed.id)) {
                    span.monogram.(format!("monogram-{hue}")) aria-hidden="true" {
                        (monogram(title))
                    }
                    span.feed-link-title { (title) }
                }
            }
            td.folder-cell {
                @if let Some(folder) = row.folder {
                    a.muted-link href=(format!("/stream/folder/{}", folder.id)) {
                        (folder.name.as_str())
                    }
                } @else {
                    span.muted { "Uncategorized" }
                }
            }
            td.num {
                button.overview-unread-btn.is-zero[row.overview.unread_count == 0]
                    type="button"
                    data-mark-read-scope=(format!("feed:{}", feed.id))
                    data-overview-feed-unread=(feed.id)
                    disabled[row.overview.unread_count == 0]
                    title="Click to mark feed as read"
                {
                    (row.overview.unread_count)
                }
            }
            td.num data-overview-feed-new=(feed.id) {
                @if row.overview.new_count > 0 {
                    span.new-pill {
                        span.new-dot aria-hidden="true" {}
                        (row.overview.new_count)
                    }
                } @else {
                    span.muted { "0" }
                }
            }
            td.muted { (last_fetched) }
            td.health-cell {
                @if is_failing {
                    span.health-badge.health-error
                        title=[feed.last_error.as_deref()]
                    {
                        @if let Some(err) = feed.last_error.as_deref() {
                            "Error (" (feed.consecutive_failures) "): " (truncate_text(err, ERROR_PREVIEW_MAX_CHARS))
                        } @else {
                            "Failing (" (feed.consecutive_failures) ")"
                        }
                    }
                } @else {
                    span.health-badge.health-ok { "OK" }
                }
            }
        }
    }
}
