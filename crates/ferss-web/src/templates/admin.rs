//! Admin dashboard and per-user content management HTML templates.

use ferss_core::{FeedOverview, Folder, SidebarSummary, UnixMillis, Username};
use maud::{Html, html};

use crate::users::{UserDetail, UserSummary};

use super::{feed_is_failing, format_relative_time, monogram, monogram_hue, truncate_text};

const KIB: u64 = 1024;
const MIB: u64 = 1024 * KIB;
const GIB: u64 = 1024 * MIB;
const ERROR_PREVIEW_MAX_CHARS: usize = 64;

struct AdminFeedRow<'a> {
    overview: &'a FeedOverview,
    folder: Option<&'a Folder>,
}

/// Formats a byte count using binary IEC units (`B`, `KiB`, `MiB`, `GiB`).
#[must_use]
pub fn format_bytes(bytes: u64) -> String {
    if bytes < KIB {
        format!("{bytes} B")
    } else if bytes < MIB {
        format_scaled(bytes, KIB, "KiB")
    } else if bytes < GIB {
        format_scaled(bytes, MIB, "MiB")
    } else {
        format_scaled(bytes, GIB, "GiB")
    }
}

fn format_scaled(bytes: u64, unit: u64, label: &str) -> String {
    // Pure integer arithmetic rounded to one decimal place (avoids float casts).
    let tenths = (u128::from(bytes) * 10 + u128::from(unit) / 2) / u128::from(unit);
    let whole = tenths / 10;
    let frac = tenths % 10;
    format!("{whole}.{frac} {label}")
}

/// Renders the admin dashboard summarizing all isolated user stores (`GET /admin`).
#[must_use]
pub fn render_dashboard(users: &[UserSummary], current_admin: &Username) -> Html {
    let total_feeds = users
        .iter()
        .fold(0u64, |acc, u| acc.saturating_add(u.stats.feed_count));
    let total_entries = users
        .iter()
        .fold(0u64, |acc, u| acc.saturating_add(u.stats.entry_count));
    let total_bytes = users
        .iter()
        .fold(0u64, |acc, u| acc.saturating_add(u.disk_bytes));

    html! {
        section.admin-page {
            div.page-header {
                h1.page-title { "Admin Dashboard" }
            }

            div.stat-strip {
                div.stat-card {
                    span.stat-label { "Total Users" }
                    span.stat-value { (users.len()) }
                }
                div.stat-card {
                    span.stat-label { "Total Feeds" }
                    span.stat-value { (total_feeds) }
                }
                div.stat-card {
                    span.stat-label { "Total Entries" }
                    span.stat-value { (total_entries) }
                }
                div.stat-card {
                    span.stat-label { "Total Storage" }
                    span.stat-value { (format_bytes(total_bytes)) }
                }
            }

            @if users.is_empty() {
                div.empty-state {
                    h2 { "No users found" }
                    p { "User stores will appear here once accounts sign in through the proxy." }
                }
            } @else {
                div.table-wrap {
                    table.overview-table {
                        thead {
                            tr {
                                th { "User" }
                                th.num { "Feeds" }
                                th.num { "Folders" }
                                th.num { "Entries" }
                                th.num { "Unread" }
                                th.num { "Storage" }
                                th { "Actions" }
                            }
                        }
                        tbody {
                            @for user in users {
                                (render_user_row(user, current_admin))
                            }
                        }
                    }
                }
            }
        }
    }
}

fn render_user_row(user: &UserSummary, current_admin: &Username) -> Html {
    let username = user.username.as_str();
    let is_self = &user.username == current_admin;

    html! {
        tr.overview-row data-admin-user-row=(username) {
            td {
                div.admin-user-cell {
                    a.feed-link href=(format!("/admin/users/{username}")) {
                        (username)
                    }
                    @if user.is_admin {
                        span.admin-badge { "Admin" }
                    }
                }
            }
            td.num { (user.stats.feed_count) }
            td.num { (user.stats.folder_count) }
            td.num { (user.stats.entry_count) }
            td.num { (user.stats.unread_count) }
            td.num.admin-storage-cell { (format_bytes(user.disk_bytes)) }
            td {
                div.admin-actions {
                    a.btn.btn-sm href=(format!("/admin/users/{username}")) { "Manage" }
                    button.btn.btn-sm.btn-danger
                        type="button"
                        data-admin-clear-entries=(username)
                        disabled[user.stats.entry_count == 0]
                    {
                        "Clear entries"
                    }
                    @if !is_self {
                        button.btn.btn-sm.btn-danger
                            type="button"
                            data-admin-delete-user=(username)
                        {
                            "Delete user"
                        }
                    }
                }
            }
        }
    }
}

/// Renders the per-user admin detail page with feed list and destructive cleanup actions
/// (`GET /admin/users/{username}`).
#[must_use]
pub fn render_user_detail(detail: &UserDetail, current_admin: &Username, now: UnixMillis) -> Html {
    let summary = &detail.summary;
    let username = summary.username.as_str();
    let is_self = &summary.username == current_admin;
    let rows = collect_sorted_feed_rows(&detail.sidebar);

    html! {
        section.admin-page {
            a.admin-back-link href="/admin" { "← Back to Admin" }

            div.page-header {
                div.admin-heading-group {
                    h1.page-title { (username) }
                    @if summary.is_admin {
                        span.admin-badge { "Admin" }
                    }
                }
                div.page-actions {
                    button.btn.btn-danger
                        type="button"
                        data-admin-clear-entries=(username)
                        disabled[summary.stats.entry_count == 0]
                    {
                        "Clear all entries"
                    }
                    @if !is_self {
                        button.btn.btn-danger
                            type="button"
                            data-admin-delete-user=(username)
                        {
                            "Delete user"
                        }
                    }
                }
            }

            div.stat-strip {
                div.stat-card {
                    span.stat-label { "Feeds" }
                    span.stat-value { (summary.stats.feed_count) }
                }
                div.stat-card {
                    span.stat-label { "Entries" }
                    span.stat-value { (summary.stats.entry_count) }
                }
                div.stat-card {
                    span.stat-label { "Unread" }
                    span.stat-value { (summary.stats.unread_count) }
                }
                div.stat-card {
                    span.stat-label { "Storage" }
                    span.stat-value { (format_bytes(summary.disk_bytes)) }
                }
            }

            @if rows.is_empty() {
                div.empty-state {
                    h2 { "No subscribed feeds" }
                    p { "This user does not currently have any active feed subscriptions." }
                }
            } @else {
                div.table-wrap {
                    table.overview-table {
                        thead {
                            tr {
                                th { "Feed" }
                                th { "Folder" }
                                th.num { "Entries" }
                                th.num { "Unread" }
                                th { "Last Fetched" }
                                th { "Health" }
                                th { "Action" }
                            }
                        }
                        tbody {
                            @for row in &rows {
                                (render_feed_row(row, username, now))
                            }
                        }
                    }
                }
            }
        }
    }
}

fn collect_sorted_feed_rows(sidebar: &SidebarSummary) -> Vec<AdminFeedRow<'_>> {
    let mut rows: Vec<AdminFeedRow<'_>> = sidebar
        .folders
        .iter()
        .flat_map(|folder_ov| {
            folder_ov.feeds.iter().map(move |overview| AdminFeedRow {
                overview,
                folder: Some(&folder_ov.folder),
            })
        })
        .chain(sidebar.uncategorized.iter().map(|overview| AdminFeedRow {
            overview,
            folder: None,
        }))
        .collect();

    rows.sort_by(|a, b| {
        let folder_cmp = match (a.folder, b.folder) {
            (Some(fa), Some(fb)) => fa
                .name
                .as_str()
                .bytes()
                .map(|c| c.to_ascii_lowercase())
                .cmp(fb.name.as_str().bytes().map(|c| c.to_ascii_lowercase())),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => std::cmp::Ordering::Equal,
        };
        folder_cmp.then_with(|| {
            a.overview
                .feed
                .display_title()
                .bytes()
                .map(|c| c.to_ascii_lowercase())
                .cmp(
                    b.overview
                        .feed
                        .display_title()
                        .bytes()
                        .map(|c| c.to_ascii_lowercase()),
                )
        })
    });
    rows
}

fn render_feed_row(row: &AdminFeedRow<'_>, username: &str, now: UnixMillis) -> Html {
    let feed = &row.overview.feed;
    let title = feed.display_title();
    let hue = monogram_hue(title);
    let last_fetched = feed
        .last_fetched_at
        .map_or_else(|| "never".to_owned(), |ts| format_relative_time(ts, now));
    let is_failing = feed_is_failing(feed);

    html! {
        tr.overview-row.is-failing[is_failing]
            data-admin-feed-row=(feed.id)
        {
            td.feed-cell {
                div.admin-feed-cell {
                    span.monogram.(format!("monogram-{hue}")) aria-hidden="true" {
                        (monogram(title))
                    }
                    div.admin-feed-meta {
                        span.feed-link-title { (title) }
                        span.admin-feed-url title=(feed.feed_url.as_str()) {
                            (feed.feed_url.as_str())
                        }
                    }
                }
            }
            td.folder-cell {
                @if let Some(folder) = row.folder {
                    (folder.name.as_str())
                } @else {
                    span.muted { "Uncategorized" }
                }
            }
            td.num { (row.overview.total_count) }
            td.num { (row.overview.unread_count) }
            td.muted { (last_fetched) }
            td.health-cell {
                @if is_failing {
                    span.health-badge.health-error title=[feed.last_error.as_deref()] {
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
            td {
                button.btn.btn-sm.btn-danger
                    type="button"
                    data-admin-purge-feed=(feed.id)
                    data-admin-username=(username)
                    data-feed-title=(title)
                {
                    "Delete feed & entries"
                }
            }
        }
    }
}
