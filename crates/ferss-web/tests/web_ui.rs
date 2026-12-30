//! Integration tests for `ferss-web` HTML pages, static assets, and JSON/fragment APIs.

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use ferss_core::{
    FeedHttpClient, FeedHttpClientConfig, PollerConfig, ReaderService, RetentionPolicy, Store,
    UnixMillis,
};
use ferss_web::{AuthMode, WebConfig, WebState, router};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::watch;
use tower::ServiceExt;

struct MockServer {
    base_url: String,
    shutdown: watch::Sender<bool>,
}

impl MockServer {
    async fn start<F>(handler: F) -> Self
    where
        F: Fn(&str) -> (&'static str, &'static str, String) + Send + Sync + 'static,
    {
        let Ok(listener) = TcpListener::bind("127.0.0.1:0").await else {
            panic!("failed to bind mock listener");
        };
        let Ok(addr) = listener.local_addr() else {
            panic!("failed to read mock listener addr");
        };
        let handler = Arc::new(handler);
        let (tx, mut rx) = watch::channel(false);

        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = rx.changed() => break,
                    accepted = listener.accept() => {
                        let Ok((mut socket, _)) = accepted else { break };
                        let handler = Arc::clone(&handler);
                        tokio::spawn(async move {
                            let mut buf = [0u8; 4096];
                            let Ok(n) = socket.read(&mut buf).await else { return };
                            if n == 0 { return; }
                            let raw = String::from_utf8_lossy(&buf[..n]);
                            let path = raw
                                .lines()
                                .next()
                                .and_then(|l| l.split_whitespace().nth(1))
                                .unwrap_or("/");
                            let (status, content_type, body) = handler(path);
                            let resp = format!(
                                "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            );
                            let _ = socket.write_all(resp.as_bytes()).await;
                        });
                    }
                }
            }
        });

        Self {
            base_url: format!("http://{addr}"),
            shutdown: tx,
        }
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        let _ = self.shutdown.send(true);
    }
}

async fn test_state(page_size: u32) -> Arc<WebState> {
    let Ok(store) = Store::open_in_memory().await else {
        panic!("in-memory store should open");
    };
    let store = Arc::new(store);
    let Ok(client) = FeedHttpClient::new(FeedHttpClientConfig {
        timeout: Duration::from_secs(5),
        max_body_bytes: 2 * 1024 * 1024,
        ..FeedHttpClientConfig::default()
    }) else {
        panic!("HTTP client should build");
    };
    let service = Arc::new(ReaderService::new(
        store,
        client,
        PollerConfig::default(),
        RetentionPolicy::default(),
    ));
    Arc::new(WebState::new(
        service,
        WebConfig {
            session_gap: Duration::from_mins(30),
            page_size,
            auth: AuthMode::None,
        },
    ))
}

async fn send_bytes(
    app: axum::Router,
    method: Method,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let req_result = match body {
        Some(value) => {
            let Ok(encoded) = serde_json::to_vec(&value) else {
                panic!("request JSON should serialize");
            };
            Request::builder()
                .method(method)
                .uri(uri)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(encoded))
        }
        None => Request::builder()
            .method(method)
            .uri(uri)
            .body(Body::empty()),
    };
    let Ok(req) = req_result else {
        panic!("request should build");
    };
    let Ok(resp) = app.oneshot(req).await;
    let status = resp.status();
    let headers = resp.headers().clone();
    let Ok(collected) = resp.into_body().collect().await else {
        panic!("response body should collect");
    };
    (status, headers, collected.to_bytes().to_vec())
}

async fn send(
    app: axum::Router,
    method: Method,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, String, String) {
    let (status, headers, bytes) = send_bytes(app, method, uri, body).await;
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_owned();
    let text = String::from_utf8_lossy(&bytes).into_owned();
    (status, content_type, text)
}

fn parse_json(raw: &str) -> Value {
    match serde_json::from_str(raw) {
        Ok(value) => value,
        Err(err) => panic!("expected valid JSON, got error {err}: {raw}"),
    }
}

fn rss_fixture(base: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:content="http://purl.org/rss/1.0/modules/content/">
  <channel>
    <title>Mock Engineering Blog</title>
    <link>{base}/</link>
    <description>Unit test feed</description>
    <item>
      <guid>entry-older</guid>
      <title>Older Dispatch</title>
      <link>{base}/articles/older</link>
      <author>Ada Lovelace</author>
      <pubDate>Mon, 01 Jan 2024 10:00:00 GMT</pubDate>
      <description><![CDATA[<p>Old summary text.</p><script>alert('xss')</script>]]></description>
    </item>
    <item>
      <guid>entry-middle</guid>
      <title>Middle Dispatch</title>
      <link>{base}/articles/middle</link>
      <pubDate>Tue, 02 Jan 2024 10:00:00 GMT</pubDate>
      <description><![CDATA[<p>Middle summary preview.</p>]]></description>
    </item>
    <item>
      <guid>entry-newest</guid>
      <title>Newest Dispatch</title>
      <link>{base}/articles/newest</link>
      <pubDate>Wed, 03 Jan 2024 10:00:00 GMT</pubDate>
      <content:encoded><![CDATA[<p>Short teaser for full text extraction.</p>]]></content:encoded>
    </item>
  </channel>
</rss>"#
    )
}

const ARTICLE_HTML: &str = r"<!DOCTYPE html>
<html>
  <head><title>Newest Dispatch</title></head>
  <body>
    <nav>Skip navigation chrome</nav>
    <article>
      <h1>Newest Dispatch</h1>
      <p>Readability extracted paragraph containing the distinctive keyword zebraquartz for search testing.</p>
      <p>Second substantial paragraph ensuring the Readability scorer keeps the main article body cleanly intact.</p>
    </article>
    <footer>Copyright 2024</footer>
  </body>
</html>";

#[tokio::test]
async fn static_assets_and_empty_overview_render() {
    let state = test_state(50).await;
    let app = router(state);

    let (status, ct, css) = send(app.clone(), Method::GET, "/assets/style.css", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(ct.contains("text/css"), "unexpected CSS content-type: {ct}");
    assert!(css.contains(".entry.is-active"));
    assert!(css.contains("scroll-margin-top"));
    assert!(css.contains(".chord-indicator"));
    assert!(css.contains(".full-text-badge"));
    assert!(css.contains(".is-keep-unread"));
    assert!(css.contains(".overview-unread-btn"));
    assert!(css.contains(".sidebar-count[data-mark-read-scope]:not(.is-zero)"));

    let (status, ct, js) = send(app.clone(), Method::GET, "/assets/app.js", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        ct.contains("javascript"),
        "unexpected JS content-type: {ct}"
    );
    assert!(js.contains("window.Ferss"));
    assert!(js.contains("IntersectionObserver"));
    assert!(js.contains("keepalive"));
    assert!(js.contains("keepUnread"));
    assert!(js.contains("entryBodyCache"));
    assert!(js.contains("handleKeydown"));
    assert!(js.contains("queueMarkRead"));
    assert!(js.contains("flushPendingReads"));
    assert!(js.contains("spaceScroll"));
    assert!(js.contains("suppressNextShortcutChar"));
    assert!(js.contains("initSidebarDragDrop"));
    assert!(js.contains("initSidebarContextMenu"));
    assert!(js.contains("markScopeRead"));
    assert!(js.contains("scopesMarkingRead"));
    assert!(js.contains("initUnreadCountClickToMarkRead"));

    let (status, ct, logo) = send(app.clone(), Method::GET, "/assets/logo.svg", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        ct.contains("image/svg+xml"),
        "unexpected logo SVG content-type: {ct}"
    );
    assert!(logo.contains("viewBox=\"0 0 256 256\""));
    assert!(logo.contains("#1E252B"));
    assert!(logo.contains("#B55A3C"));

    let (status, ct, favicon) = send(app.clone(), Method::GET, "/assets/favicon.svg", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        ct.contains("image/svg+xml"),
        "unexpected favicon SVG content-type: {ct}"
    );
    assert!(favicon.contains("viewBox=\"0 0 64 64\""));
    assert!(favicon.contains("#1E252B"));
    assert!(favicon.contains("#B55A3C"));

    for font_path in [
        "/assets/fonts/ibm-plex-sans-latin.woff2",
        "/assets/fonts/literata-latin.woff2",
        "/assets/fonts/ibm-plex-mono-latin-400.woff2",
        "/assets/fonts/ibm-plex-mono-latin-600.woff2",
    ] {
        let (status, headers, bytes) = send_bytes(app.clone(), Method::GET, font_path, None).await;
        assert_eq!(status, StatusCode::OK, "expected font asset {font_path}");
        let ct = headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        assert_eq!(ct, "font/woff2", "unexpected Content-Type for {font_path}");
        let cache = headers
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        assert_eq!(
            cache, "public, max-age=31536000, immutable",
            "unexpected Cache-Control for {font_path}"
        );
        assert!(
            bytes.starts_with(b"wOF2"),
            "font {font_path} missing wOF2 signature"
        );
    }

    let (status, ct, html) = send(app, Method::GET, "/", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(ct.contains("text/html"));
    assert!(html.contains("data-reading-font=\"sans\""));
    assert!(html.contains("id=\"settings-reading-font\""));
    assert!(html.contains("<option value=\"sans\" selected>"));
    assert!(html.contains("href=\"/assets/favicon.svg\""));
    assert!(html.contains("src=\"/assets/favicon.svg\""));
    assert!(html.contains("src=\"/assets/logo.svg\""));
    assert!(html.contains("Your reader is empty"));
    assert!(html.contains("ferss-theme"));
    assert!(html.contains("id=\"sidebar\""));
    assert!(html.contains("id=\"search-input\""));
    assert!(html.contains("id=\"subscribe-modal\""));
    assert!(html.contains("id=\"settings-modal\""));
    assert!(html.contains("id=\"btn-settings\""));
    assert!(html.contains("id=\"help-modal\""));
    assert!(html.contains("id=\"sidebar-context-menu\""));
    assert!(html.contains("id=\"rename-modal\""));
    assert!(html.contains("id=\"confirm-modal\""));
    assert!(html.contains("id=\"chord-indicator\""));
    assert!(html.contains("id=\"toast-container\""));
}

async fn setup_mock_and_seed(app: &axum::Router, base_url: &str) -> (String, String, String) {
    let (status, _, body) = send(
        app.clone(),
        Method::POST,
        "/api/folders",
        Some(json!({ "name": "Engineering" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let folder_id = parse_json(&body)["folder"]["id"]
        .as_str()
        .unwrap_or("")
        .to_owned();
    assert_ne!(folder_id, "");

    // Duplicate folder returns 409 Conflict.
    let (status, _, _) = send(
        app.clone(),
        Method::POST,
        "/api/folders",
        Some(json!({ "name": "Engineering" })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    // Discover feed from website root HTML <link>.
    let (status, _, body) = send(
        app.clone(),
        Method::POST,
        "/api/discover",
        Some(json!({ "url": base_url })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let discovered = parse_json(&body);
    let feed_url = discovered["candidates"][0]["url"]
        .as_str()
        .unwrap_or("")
        .to_owned();
    assert_eq!(feed_url, format!("{base_url}/feed.xml"));
    assert_eq!(discovered["candidates"][0]["format"], "RSS");

    // Subscribe to the discovered feed inside the folder.
    let (status, _, body) = send(
        app.clone(),
        Method::POST,
        "/api/feeds",
        Some(json!({
            "url": feed_url,
            "folder_id": folder_id,
            "fetch_full_text": false
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let sub_json = parse_json(&body);
    assert_eq!(sub_json["entries_added"], 3);
    let feed_id = sub_json["feed"]["id"].as_str().unwrap_or("").to_owned();
    assert_eq!(sub_json["redirect_url"], format!("/stream/feed/{feed_id}"));

    // Record a fetch failure on a second feed so overview shows health error state.
    let (status, _, body) = send(
        app.clone(),
        Method::POST,
        "/api/feeds",
        Some(json!({ "url": format!("{base_url}/missing.xml") })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let failing_feed_id = parse_json(&body)["feed"]["id"]
        .as_str()
        .unwrap_or("")
        .to_owned();

    (folder_id, feed_id, failing_feed_id)
}

fn assert_stream_classes(stream_html: &str) {
    assert!(stream_html.contains("class=\"entry is-unread is-new is-expanded is-active\""));
    assert!(stream_html.contains("class=\"entry is-unread is-new is-expanded\""));
    assert!(!stream_html.contains("class=\"entry\""));
    assert!(!stream_html.contains("class=\" "));
    assert!(stream_html.contains("class=\"btn btn-sm entry-action-full-text\""));
    assert!(stream_html.contains("class=\"seg-btn is-active\""));
    assert!(stream_html.contains("class=\"seg-btn\""));
    assert!(!stream_html.contains("class=\"seg-btn \""));
    assert!(stream_html.contains("class=\"sidebar-link is-active\""));
    assert!(stream_html.contains("class=\"sidebar-link\""));
    assert!(!stream_html.contains("class=\"sidebar-link \""));
}

fn assert_overview_mark_read_badges(overview_html: &str, folder_id: &str, feed_id: &str) {
    assert!(overview_html.contains("data-mark-read-scope=\"all\""));
    assert!(overview_html.contains("title=\"Click to mark all items as read\""));
    assert!(overview_html.contains(&format!("data-mark-read-scope=\"folder:{folder_id}\"")));
    assert!(overview_html.contains("title=\"Click to mark folder as read\""));
    assert!(overview_html.contains(&format!("data-mark-read-scope=\"feed:{feed_id}\"")));
    assert!(overview_html.contains("title=\"Click to mark feed as read\""));
    assert!(overview_html.contains(&format!("data-overview-feed-unread=\"{feed_id}\"")));
    assert!(overview_html.contains(&format!("data-overview-feed-new=\"{feed_id}\"")));
    assert!(overview_html.contains(&format!(
        "<button class=\"overview-unread-btn\" type=\"button\" data-mark-read-scope=\"feed:{feed_id}\" data-overview-feed-unread=\"{feed_id}\" title=\"Click to mark feed as read\">3</button>"
    )));
    let zero_needle = "<button class=\"overview-unread-btn is-zero\"";
    let Some(zero_start) = overview_html.find(zero_needle) else {
        panic!("expected zero-unread overview button");
    };
    let zero_end = overview_html[zero_start..]
        .find('>')
        .map_or(overview_html.len(), |offset| zero_start + offset);
    let zero_tag = &overview_html[zero_start..zero_end];
    assert!(
        zero_tag.contains("disabled"),
        "zero button must be disabled: {zero_tag}"
    );
    assert!(
        zero_tag.contains("data-mark-read-scope=\"feed:"),
        "zero button missing feed scope: {zero_tag}"
    );
}

async fn assert_overview_and_streams(app: &axum::Router, folder_id: &str, feed_id: &str) {
    let (status, _, overview_html) = send(app.clone(), Method::GET, "/", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(overview_html.contains("Mock Engineering Blog"));
    assert!(overview_html.contains("Engineering"));
    assert!(overview_html.contains("Failing Feeds"));
    assert!(overview_html.contains("health-error"));
    assert!(overview_html.contains("class=\"overview-row is-failing\""));
    assert!(overview_html.contains("class=\"overview-row\""));
    assert!(overview_html.contains("class=\"sidebar-link is-active\""));
    assert_overview_mark_read_badges(&overview_html, folder_id, feed_id);
    assert!(!overview_html.contains("class=\" "));
    assert!(!overview_html.contains("class=\"overview-row \""));

    // All Items Expanded view (newest first, page_size = 2).
    let (status, _, stream_html) = send(
        app.clone(),
        Method::GET,
        "/stream/all?view=expanded&filter=unread&sort=newest",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(stream_html.contains("Newest Dispatch"));
    assert!(stream_html.contains("Middle Dispatch"));
    assert!(!stream_html.contains("Older Dispatch"));
    assert!(stream_html.contains("id=\"btn-load-more\""));
    assert!(stream_html.contains("data-snapshot-at="));
    assert_stream_classes(&stream_html);
    for attr in [
        "data-entry-id=",
        "data-feed-id=",
        "data-read=",
        "data-new=",
        "data-url=",
        "data-fetched-at=",
        "data-has-full-text=",
        "data-body-mode=",
        "data-expanded=",
        "full-text-badge",
        "id=\"sidebar\"",
        "id=\"search-input\"",
        "id=\"subscribe-modal\"",
        "id=\"help-modal\"",
        "id=\"chord-indicator\"",
        "id=\"toast-container\"",
    ] {
        assert!(
            stream_html.contains(attr),
            "missing expected keyboard/scroll DOM hook: {attr}"
        );
    }
    assert!(!stream_html.contains("<script>alert"));

    // List view & oldest-first sorting verifies XSS stripping on Older Dispatch.
    let (status, _, list_html) = send(
        app.clone(),
        Method::GET,
        &format!("/stream/feed/{feed_id}?view=list&filter=unread&sort=oldest"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(list_html.contains("view-list"));
    assert!(list_html.contains("Older Dispatch"));
    assert!(list_html.contains("class=\"entry is-unread is-new is-collapsed is-active\""));
    assert!(list_html.contains("class=\"entry is-unread is-new is-collapsed\""));
    assert!(list_html.contains("class=\"sidebar-feed-link is-active\""));
    assert!(!list_html.contains("class=\"entry\""));
    assert!(!list_html.contains("<script>alert"));
    let older_pos = list_html.find("Older Dispatch").unwrap_or(usize::MAX);
    let middle_pos = list_html.find("Middle Dispatch").unwrap_or(0);
    assert!(older_pos < middle_pos);

    let (status, _, folder_html) = send(
        app.clone(),
        Method::GET,
        &format!("/stream/folder/{folder_id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(folder_html.contains("Engineering"));
    assert!(folder_html.contains("Newest Dispatch"));
    assert!(folder_html.contains("class=\"sidebar-folder-link is-active\""));

    // Fragment pagination API fetches the third entry (offset=2).
    let (status, _, page2_body) = send(
        app.clone(),
        Method::GET,
        "/api/stream/entries?scope=all&view=expanded&filter=unread&sort=newest&offset=2",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let page2 = parse_json(&page2_body);
    assert_eq!(page2["count"], 1);
    assert_eq!(page2["has_more"], false);
    assert!(
        page2["html"]
            .as_str()
            .unwrap_or("")
            .contains("Older Dispatch")
    );
}

async fn assert_full_text_and_search(app: &axum::Router, newest_id: ferss_core::EntryId) {
    let (status, _, ft_body) = send(
        app.clone(),
        Method::POST,
        &format!("/api/entries/{newest_id}/full-text"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        parse_json(&ft_body)["full_text_html"]
            .as_str()
            .unwrap_or("")
            .contains("zebraquartz")
    );

    let (status, _, ft_stream_html) = send(
        app.clone(),
        Method::GET,
        "/stream/all?view=expanded&filter=unread&sort=newest",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        ft_stream_html.contains(
            "class=\"entry is-unread is-new is-expanded is-active is-showing-full-text\""
        )
    );
    assert!(ft_stream_html.contains("class=\"btn btn-sm entry-action-full-text is-active\""));

    let (status, _, search_html) =
        send(app.clone(), Method::GET, "/search?q=zebraquartz", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(search_html.contains("<mark>zebraquartz</mark>"));
    assert!(search_html.contains("Newest Dispatch"));
    assert!(search_html.contains("class=\"entry search-hit is-unread\""));
}

async fn assert_full_text_search_and_read_ops(app: &axum::Router, state: &WebState, feed_id: &str) {
    let Some(service) = state.single_service() else {
        panic!("test state should have single service");
    };
    let entries = service
        .store()
        .query_stream(ferss_core::StreamQuery {
            scope: ferss_core::StreamScope::All,
            read_filter: ferss_core::ReadFilter::All,
            sort: ferss_core::SortOrder::NewestFirst,
            limit: 10,
            offset: 0,
        })
        .await;
    let Ok(entries) = entries else {
        panic!("query_stream should succeed");
    };
    let newest_id = entries[0].id;
    let middle_id = entries[1].id;

    assert_full_text_and_search(app, newest_id).await;

    let (status, _, read_body) = send(
        app.clone(),
        Method::POST,
        "/api/entries/read",
        Some(json!({ "entry_ids": [middle_id], "is_read": true })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(parse_json(&read_body)["counts"]["total_unread"], 2);

    let (_, _, unread_only_html) = send(
        app.clone(),
        Method::GET,
        "/stream/all?filter=unread&sort=newest",
        None,
    )
    .await;
    assert!(!unread_only_html.contains("Middle Dispatch"));

    let (_, _, all_html) = send(
        app.clone(),
        Method::GET,
        "/stream/all?filter=all&sort=newest",
        None,
    )
    .await;
    assert!(all_html.contains("Middle Dispatch"));

    let (status, _, clear_body) =
        send(app.clone(), Method::POST, "/api/session/clear-new", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(parse_json(&clear_body)["counts"]["total_new"], 0);

    let snapshot_at = UnixMillis::now().as_millis().saturating_add(1_000);
    let (status, _, mark_all_body) = send(
        app.clone(),
        Method::POST,
        "/api/stream/mark-all-read",
        Some(json!({
            "scope": format!("feed:{feed_id}"),
            "fetched_at_lte": snapshot_at
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let mark_all_json = parse_json(&mark_all_body);
    assert_eq!(mark_all_json["counts"]["total_unread"], 0);
    assert_eq!(
        mark_all_json["affected_entry_ids"]
            .as_array()
            .map_or(0, Vec::len),
        2
    );

    let (status, _, empty_unread_html) =
        send(app.clone(), Method::GET, "/stream/all?filter=unread", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(empty_unread_html.contains("class=\"sidebar-count is-zero\""));
}

async fn assert_crud_and_errors(
    app: &axum::Router,
    folder_id: &str,
    feed_id: &str,
    failing_feed_id: &str,
) {
    let (status, _, renamed_body) = send(
        app.clone(),
        Method::PATCH,
        &format!("/api/folders/{folder_id}"),
        Some(json!({ "name": "Tech Reading" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(parse_json(&renamed_body)["folder"]["name"], "Tech Reading");

    let (status, _, patched_feed_body) = send(
        app.clone(),
        Method::PATCH,
        &format!("/api/feeds/{feed_id}"),
        Some(json!({
            "custom_title": "Custom Mock Title",
            "folder_id": null,
            "fetch_full_text": true
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let patched_feed = parse_json(&patched_feed_body);
    assert_eq!(patched_feed["feed"]["custom_title"], "Custom Mock Title");
    assert!(patched_feed["feed"]["folder_id"].is_null());
    assert_eq!(patched_feed["feed"]["full_text_mode"], "on_poll");
    assert!(patched_feed["counts"]["total_unread"].is_u64());
    assert!(patched_feed["counts"]["uncategorized"].is_array());

    let (status, _, del_folder_body) = send(
        app.clone(),
        Method::DELETE,
        &format!("/api/folders/{folder_id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let del_folder = parse_json(&del_folder_body);
    assert_eq!(del_folder["deleted"], true);
    assert_eq!(del_folder["id"], folder_id);
    assert!(del_folder["counts"]["uncategorized"].is_array());
    assert!(
        del_folder["counts"]["folders"]
            .as_array()
            .is_some_and(Vec::is_empty)
    );

    let (status, _, del_feed_body) = send(
        app.clone(),
        Method::DELETE,
        &format!("/api/feeds/{failing_feed_id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let del_feed = parse_json(&del_feed_body);
    assert_eq!(del_feed["deleted"], true);
    assert_eq!(del_feed["id"], failing_feed_id);
    assert!(del_feed["counts"]["total_unread"].is_u64());

    let (status, ct, err_html) = send(
        app.clone(),
        Method::GET,
        &format!("/stream/feed/{failing_feed_id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(ct.contains("text/html"));
    assert!(err_html.contains("404"));

    let (status, ct, err_json) = send(
        app.clone(),
        Method::DELETE,
        &format!("/api/feeds/{failing_feed_id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(ct.contains("application/json"));
    assert!(parse_json(&err_json)["error"].is_string());

    let (status, _, _) = send(app.clone(), Method::GET, "/stream/feed/not-a-uuid", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn discover_subscribe_streams_sanitization_and_pagination() {
    let base_holder = Arc::new(std::sync::OnceLock::<String>::new());
    let base_ref = Arc::clone(&base_holder);
    let server = MockServer::start(move |path| {
        let base = base_ref.get().map_or("", String::as_str);
        match path {
            "/" => (
                "200 OK",
                "text/html; charset=utf-8",
                format!(
                    r#"<html><head><link rel="alternate" type="application/rss+xml" title="Mock Blog" href="{base}/feed.xml"></head><body>Home</body></html>"#
                ),
            ),
            "/feed.xml" => ("200 OK", "application/rss+xml", rss_fixture(base)),
            "/articles/newest" => ("200 OK", "text/html; charset=utf-8", ARTICLE_HTML.to_owned()),
            _ => ("404 Not Found", "text/plain", "not found".to_owned()),
        }
    })
    .await;
    let _ = base_holder.set(server.base_url.clone());

    let state = test_state(2).await;
    let app = router(Arc::clone(&state));

    let (folder_id, feed_id, failing_feed_id) = setup_mock_and_seed(&app, &server.base_url).await;
    assert_overview_and_streams(&app, &folder_id, &feed_id).await;
    assert_full_text_search_and_read_ops(&app, &state, &feed_id).await;
    assert_crud_and_errors(&app, &folder_id, &feed_id, &failing_feed_id).await;
}

async fn assert_batch_mark_and_undo_counts(
    app: &axum::Router,
    feed_id: &str,
    entries: &[ferss_core::StreamEntry],
) {
    // 1. Batched scroll-to-mark-read marks two entries read in one request.
    let (status, _, batch_body) = send(
        app.clone(),
        Method::POST,
        "/api/entries/read",
        Some(json!({
            "entry_ids": [entries[0].id, entries[1].id],
            "is_read": true
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let batch_json = parse_json(&batch_body);
    assert_eq!(batch_json["updated"], 2);
    assert_eq!(batch_json["counts"]["total_unread"], 1);
    assert_eq!(batch_json["counts"]["folders"][0]["unread_count"], 1);
    assert_eq!(
        batch_json["counts"]["folders"][0]["feeds"][0]["unread_count"],
        1
    );

    // 2. Keep Unread (`m`) restores one entry via single-entry POST.
    let (status, _, keep_body) = send(
        app.clone(),
        Method::POST,
        "/api/entries/read",
        Some(json!({
            "entry_ids": [entries[1].id],
            "is_read": false
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let keep_json = parse_json(&keep_body);
    assert_eq!(keep_json["counts"]["total_unread"], 2);
    assert_eq!(keep_json["counts"]["folders"][0]["unread_count"], 2);

    // 3. Shift+A marks remaining unread entries in this feed read.
    let snapshot_at = UnixMillis::now().as_millis().saturating_add(1_000);
    let (status, _, mark_all_body) = send(
        app.clone(),
        Method::POST,
        "/api/stream/mark-all-read",
        Some(json!({
            "scope": format!("feed:{feed_id}"),
            "fetched_at_lte": snapshot_at
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let mark_all_json = parse_json(&mark_all_body);
    assert_eq!(mark_all_json["counts"]["total_unread"], 0);
    assert_eq!(mark_all_json["counts"]["folders"][0]["unread_count"], 0);
    let affected = mark_all_json["affected_entry_ids"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    assert_eq!(affected.len(), 2);

    // 4. Undo toast restores the exact affected entries back to unread.
    let (status, _, undo_body) = send(
        app.clone(),
        Method::POST,
        "/api/entries/read",
        Some(json!({
            "entry_ids": affected,
            "is_read": false
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let undo_json = parse_json(&undo_body);
    assert_eq!(undo_json["counts"]["total_unread"], 2);
    assert_eq!(undo_json["counts"]["folders"][0]["unread_count"], 2);
    assert_eq!(
        undo_json["counts"]["folders"][0]["feeds"][0]["unread_count"],
        2
    );
}

#[tokio::test]
async fn batched_read_sync_and_mark_all_read_undo_round_trip() {
    let base_holder = Arc::new(std::sync::OnceLock::<String>::new());
    let base_ref = Arc::clone(&base_holder);
    let server = MockServer::start(move |path| {
        let base = base_ref.get().map_or("", String::as_str);
        match path {
            "/feed.xml" => ("200 OK", "application/rss+xml", rss_fixture(base)),
            _ => ("404 Not Found", "text/plain", "not found".to_owned()),
        }
    })
    .await;
    let _ = base_holder.set(server.base_url.clone());

    let state = test_state(10).await;
    let app = router(Arc::clone(&state));

    let (status, _, folder_body) = send(
        app.clone(),
        Method::POST,
        "/api/folders",
        Some(json!({ "name": "Daily" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let folder_id = parse_json(&folder_body)["folder"]["id"]
        .as_str()
        .unwrap_or("")
        .to_owned();

    let (status, _, feed_body) = send(
        app.clone(),
        Method::POST,
        "/api/feeds",
        Some(json!({
            "url": format!("{}/feed.xml", server.base_url),
            "folder_id": folder_id,
            "fetch_full_text": false
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let feed_id = parse_json(&feed_body)["feed"]["id"]
        .as_str()
        .unwrap_or("")
        .to_owned();

    let Some(service) = state.single_service() else {
        panic!("test state should have single service");
    };
    let Ok(entries) = service
        .store()
        .query_stream(ferss_core::StreamQuery {
            scope: ferss_core::StreamScope::All,
            read_filter: ferss_core::ReadFilter::All,
            sort: ferss_core::SortOrder::NewestFirst,
            limit: 10,
            offset: 0,
        })
        .await
    else {
        panic!("query_stream should succeed");
    };
    assert_eq!(entries.len(), 3);

    assert_batch_mark_and_undo_counts(&app, &feed_id, &entries).await;
}

async fn assert_saved_defaults_and_override(app: &axum::Router, folder_id: &str, feed_id: &str) {
    // All three stream routes with no query params apply the saved defaults.
    for path in [
        "/stream/all".to_owned(),
        format!("/stream/feed/{feed_id}"),
        format!("/stream/folder/{folder_id}"),
    ] {
        let (status, _, html) = send(app.clone(), Method::GET, &path, None).await;
        assert_eq!(status, StatusCode::OK, "failed on {path}");
        assert!(html.contains("view-list"), "missing view-list on {path}");
        assert!(
            html.contains("is-collapsed"),
            "missing is-collapsed on {path}"
        );
        assert!(
            html.contains("data-view=\"list\"")
                && html.contains("data-filter=\"all\"")
                && html.contains("data-sort=\"oldest\""),
            "missing saved defaults data attrs on {path}"
        );
        assert!(
            html.contains("Newest Dispatch"),
            "default filter=all should include read entry on {path}"
        );
        let older_pos = html.find("Older Dispatch").unwrap_or(usize::MAX);
        let middle_pos = html.find("Middle Dispatch").unwrap_or(usize::MAX);
        let newest_pos = html.find("Newest Dispatch").unwrap_or(0);
        assert!(
            older_pos < middle_pos && middle_pos < newest_pos,
            "default sort=oldest failed on {path}"
        );
        assert!(html.contains("<option value=\"list\" selected>"));
        assert!(html.contains("<option value=\"all\" selected>"));
        assert!(html.contains("<option value=\"oldest\" selected>"));
        assert!(html.contains("<option value=\"serif\" selected>"));
        assert!(html.contains("data-reading-font=\"serif\""));
        assert!(!html.contains("<option value=\"expanded\" selected>"));
        assert!(!html.contains("<option value=\"unread\" selected>"));
        assert!(!html.contains("<option value=\"newest\" selected>"));
        assert!(!html.contains("<option value=\"sans\" selected>"));
    }

    let (status, _, home_html) = send(app.clone(), Method::GET, "/", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(home_html.contains("data-reading-font=\"serif\""));
    assert!(home_html.contains("<option value=\"serif\" selected>"));

    // Fragment pagination API also respects saved defaults when params are omitted.
    let (status, _, frag_body) = send(
        app.clone(),
        Method::GET,
        "/api/stream/entries?scope=all",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let frag = parse_json(&frag_body);
    assert_eq!(frag["count"], 3);
    let frag_html = frag["html"].as_str().unwrap_or("");
    assert!(frag_html.contains("is-collapsed"));
    assert!(frag_html.contains("Newest Dispatch"));

    // Explicit query parameters still override saved defaults.
    let (status, _, override_html) = send(
        app.clone(),
        Method::GET,
        "/stream/all?view=expanded&filter=unread&sort=newest",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(override_html.contains("view-expanded"));
    assert!(override_html.contains("is-expanded"));
    assert!(override_html.contains("data-view=\"expanded\""));
    assert!(override_html.contains("data-filter=\"unread\""));
    assert!(override_html.contains("data-sort=\"newest\""));
    assert!(!override_html.contains("Newest Dispatch"));
    let middle_pos = override_html.find("Middle Dispatch").unwrap_or(usize::MAX);
    let older_pos = override_html.find("Older Dispatch").unwrap_or(0);
    assert!(middle_pos < older_pos);
}

async fn assert_settings_api_validation_and_save(app: &axum::Router) {
    let (status, _, initial_body) = send(app.clone(), Method::GET, "/api/settings", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        parse_json(&initial_body),
        json!({
            "default_view": "expanded",
            "default_filter": "unread",
            "default_sort": "newest",
            "reading_font": "sans"
        })
    );

    let (status, _, _) = send(
        app.clone(),
        Method::POST,
        "/api/settings",
        Some(json!({
            "default_view": "grid",
            "default_filter": "unread",
            "default_sort": "newest",
            "reading_font": "sans"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    let (status, _, _) = send(
        app.clone(),
        Method::POST,
        "/api/settings",
        Some(json!({
            "default_view": "expanded",
            "default_filter": "unread",
            "default_sort": "newest",
            "reading_font": "comic_sans"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    let updated_prefs = json!({
        "default_view": "list",
        "default_filter": "all",
        "default_sort": "oldest",
        "reading_font": "serif"
    });
    let (status, _, post_body) = send(
        app.clone(),
        Method::POST,
        "/api/settings",
        Some(updated_prefs.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(parse_json(&post_body), updated_prefs);

    let (status, _, get_body) = send(app.clone(), Method::GET, "/api/settings", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(parse_json(&get_body), updated_prefs);
}

#[tokio::test]
async fn settings_api_persists_defaults_and_explicit_query_params_override() {
    let base_holder = Arc::new(std::sync::OnceLock::<String>::new());
    let base_ref = Arc::clone(&base_holder);
    let server = MockServer::start(move |path| {
        let base = base_ref.get().map_or("", String::as_str);
        match path {
            "/feed.xml" => ("200 OK", "application/rss+xml", rss_fixture(base)),
            _ => ("404 Not Found", "text/plain", "not found".to_owned()),
        }
    })
    .await;
    let _ = base_holder.set(server.base_url.clone());

    let state = test_state(10).await;
    let app = router(Arc::clone(&state));

    assert_settings_api_validation_and_save(&app).await;

    // Seed a folder, feed, and mark the newest entry read so filter=all vs unread is observable.
    let (status, _, folder_body) = send(
        app.clone(),
        Method::POST,
        "/api/folders",
        Some(json!({ "name": "Reading" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let folder_id = parse_json(&folder_body)["folder"]["id"]
        .as_str()
        .unwrap_or("")
        .to_owned();

    let (status, _, feed_body) = send(
        app.clone(),
        Method::POST,
        "/api/feeds",
        Some(json!({
            "url": format!("{}/feed.xml", server.base_url),
            "folder_id": folder_id,
            "fetch_full_text": false
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let feed_id = parse_json(&feed_body)["feed"]["id"]
        .as_str()
        .unwrap_or("")
        .to_owned();

    let Some(service) = state.single_service() else {
        panic!("test state should have single service");
    };
    let Ok(entries) = service
        .store()
        .query_stream(ferss_core::StreamQuery {
            scope: ferss_core::StreamScope::All,
            read_filter: ferss_core::ReadFilter::All,
            sort: ferss_core::SortOrder::NewestFirst,
            limit: 10,
            offset: 0,
        })
        .await
    else {
        panic!("query_stream should succeed");
    };
    let (status, _, _) = send(
        app.clone(),
        Method::POST,
        "/api/entries/read",
        Some(json!({ "entry_ids": [entries[0].id], "is_read": true })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    assert_saved_defaults_and_override(&app, &folder_id, &feed_id).await;
}

async fn assert_sidebar_drag_drop_counts(
    app: &axum::Router,
    alpha_id: &str,
    beta_id: &str,
    feed_id: &str,
) {
    let folder_unread = |counts: &serde_json::Value, id: &str| {
        counts["folders"]
            .as_array()
            .and_then(|folders| folders.iter().find(|f| f["folder"]["id"] == id))
            .and_then(|f| f["unread_count"].as_u64())
    };

    // Move feed from Alpha to Beta and verify returned sidebar counts.
    let (status, _, moved_b_body) = send(
        app.clone(),
        Method::PATCH,
        &format!("/api/feeds/{feed_id}"),
        Some(json!({ "folder_id": beta_id })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let moved_b = parse_json(&moved_b_body);
    assert_eq!(moved_b["feed"]["folder_id"], beta_id);
    assert_eq!(moved_b["counts"]["total_unread"], 3);
    assert!(
        moved_b["counts"]["uncategorized"]
            .as_array()
            .is_some_and(Vec::is_empty)
    );
    assert_eq!(folder_unread(&moved_b["counts"], alpha_id), Some(0));
    assert_eq!(folder_unread(&moved_b["counts"], beta_id), Some(3));

    // Move feed back to Uncategorized (`null`) and verify returned sidebar counts.
    let (status, _, moved_uncat_body) = send(
        app.clone(),
        Method::PATCH,
        &format!("/api/feeds/{feed_id}"),
        Some(json!({ "folder_id": null })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let moved_uncat = parse_json(&moved_uncat_body);
    assert!(moved_uncat["feed"]["folder_id"].is_null());
    assert_eq!(moved_uncat["counts"]["total_unread"], 3);
    assert_eq!(
        moved_uncat["counts"]["uncategorized"]
            .as_array()
            .map_or(0, Vec::len),
        1
    );
    assert_eq!(moved_uncat["counts"]["uncategorized"][0]["unread_count"], 3);
    assert_eq!(folder_unread(&moved_uncat["counts"], beta_id), Some(0));

    // Once uncategorized has a feed, `.is-empty` should no longer be set.
    let (status, _, html_after) = send(app.clone(), Method::GET, "/", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(html_after.contains("sidebar-section sidebar-uncategorized\""));
    assert!(!html_after.contains("sidebar-uncategorized is-empty"));
}

#[tokio::test]
async fn sidebar_drag_drop_markup_and_patch_feed_returns_updated_counts() {
    let base_holder = Arc::new(std::sync::OnceLock::<String>::new());
    let base_ref = Arc::clone(&base_holder);
    let server = MockServer::start(move |path| {
        let base = base_ref.get().map_or("", String::as_str);
        match path {
            "/feed.xml" => ("200 OK", "application/rss+xml", rss_fixture(base)),
            _ => ("404 Not Found", "text/plain", "not found".to_owned()),
        }
    })
    .await;
    let _ = base_holder.set(server.base_url.clone());

    let state = test_state(10).await;
    let app = router(Arc::clone(&state));

    let (status, _, alpha_body) = send(
        app.clone(),
        Method::POST,
        "/api/folders",
        Some(json!({ "name": "Alpha" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let alpha_id = parse_json(&alpha_body)["folder"]["id"]
        .as_str()
        .unwrap_or("")
        .to_owned();

    let (status, _, beta_body) = send(
        app.clone(),
        Method::POST,
        "/api/folders",
        Some(json!({ "name": "Beta" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let beta_id = parse_json(&beta_body)["folder"]["id"]
        .as_str()
        .unwrap_or("")
        .to_owned();

    let (status, _, feed_body) = send(
        app.clone(),
        Method::POST,
        "/api/feeds",
        Some(json!({
            "url": format!("{}/feed.xml", server.base_url),
            "folder_id": alpha_id,
            "fetch_full_text": false
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let feed_id = parse_json(&feed_body)["feed"]["id"]
        .as_str()
        .unwrap_or("")
        .to_owned();

    // When all feeds are assigned to folders, Uncategorized renders with `.is-empty`.
    let (status, _, html) = send(app.clone(), Method::GET, "/", None).await;
    assert_eq!(status, StatusCode::OK);
    let feed_link_needle =
        format!("<a class=\"sidebar-feed-link\" href=\"/stream/feed/{feed_id}\"");
    let Some(feed_link_start) = html.find(&feed_link_needle) else {
        panic!("missing sidebar feed link for {feed_id}");
    };
    let feed_link_end = html[feed_link_start..]
        .find('>')
        .map_or(html.len(), |offset| feed_link_start + offset);
    let feed_link_tag = &html[feed_link_start..feed_link_end];
    assert!(
        feed_link_tag.contains("draggable=\"true\""),
        "expected draggable=\"true\" on a.sidebar-feed-link, got: {feed_link_tag}"
    );
    assert!(
        !feed_link_tag.contains("draggable=\"false\""),
        "unexpected draggable=\"false\" on a.sidebar-feed-link: {feed_link_tag}"
    );
    assert!(
        !html.contains("<li class=\"sidebar-feed\" draggable=\"true\""),
        "li.sidebar-feed should not carry draggable=\"true\""
    );
    assert!(!html.contains("draggable=\"false\""));
    assert!(
        html.contains("class=\"drag-handle\""),
        "expected subtle drag grip handle in sidebar feed item"
    );
    assert!(html.contains(&format!("data-drop-folder-id=\"{alpha_id}\"")));
    assert!(html.contains(&format!("data-drop-folder-id=\"{beta_id}\"")));
    assert!(html.contains("data-drop-folder-id=\"\""));
    assert!(html.contains("data-drop-folder-name=\"Alpha\""));
    assert!(html.contains("data-drop-folder-name=\"Uncategorized\""));
    assert!(html.contains(&format!("data-folder-feed-list=\"{alpha_id}\"")));
    assert!(html.contains("data-folder-feed-list=\"\""));
    assert!(html.contains("data-feed-title=\"Mock Engineering Blog\""));
    assert!(html.contains(&format!("data-site-url=\"{}/\"", server.base_url)));
    assert!(html.contains(&format!("data-folder-id=\"{alpha_id}\"")));
    assert!(html.contains("sidebar-uncategorized is-empty"));

    assert_sidebar_drag_drop_counts(&app, &alpha_id, &beta_id, &feed_id).await;
}

fn assert_folder_reorder_markup(html: &str, alpha_id: &str, beta_id: &str) {
    assert!(html.contains("class=\"sidebar-folder-list\" data-folder-list"));
    assert!(html.contains("data-drop-folder-name=\"Alpha\""));
    assert!(html.contains("data-drop-folder-name=\"Beta\""));
    for folder_id in [alpha_id, beta_id] {
        let needle =
            format!("<a class=\"sidebar-folder-link\" href=\"/stream/folder/{folder_id}\"");
        let Some(start) = html.find(&needle) else {
            panic!("missing sidebar folder link for {folder_id}");
        };
        let end = html[start..]
            .find("</a>")
            .map_or(html.len(), |offset| start + offset);
        let snippet = &html[start..end];
        assert!(
            snippet.contains("draggable=\"true\""),
            "expected draggable=\"true\" on a.sidebar-folder-link: {snippet}"
        );
        assert!(
            snippet.contains("class=\"drag-handle\""),
            "expected .drag-handle inside a.sidebar-folder-link: {snippet}"
        );
    }

    let alpha_pos = html
        .find("data-drop-folder-name=\"Alpha\"")
        .unwrap_or(usize::MAX);
    let beta_pos = html.find("data-drop-folder-name=\"Beta\"").unwrap_or(0);
    assert!(alpha_pos < beta_pos);
}

#[tokio::test]
async fn sidebar_folder_reorder_markup_api_persistence_and_errors() {
    let state = test_state(10).await;
    let app = router(Arc::clone(&state));

    let (status, _, alpha_body) = send(
        app.clone(),
        Method::POST,
        "/api/folders",
        Some(json!({ "name": "Alpha" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let alpha_id = parse_json(&alpha_body)["folder"]["id"]
        .as_str()
        .unwrap_or("")
        .to_owned();

    let (status, _, beta_body) = send(
        app.clone(),
        Method::POST,
        "/api/folders",
        Some(json!({ "name": "Beta" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let beta_id = parse_json(&beta_body)["folder"]["id"]
        .as_str()
        .unwrap_or("")
        .to_owned();

    let (status, _, html) = send(app.clone(), Method::GET, "/", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_folder_reorder_markup(&html, &alpha_id, &beta_id);

    // Duplicate folder IDs -> 400 Bad Request.
    let (status, _, dup_body) = send(
        app.clone(),
        Method::POST,
        "/api/folders/reorder",
        Some(json!({ "folder_ids": [beta_id, beta_id] })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(parse_json(&dup_body)["error"].is_string());

    // Malformed folder ID -> 400 Bad Request.
    let (status, _, bad_body) = send(
        app.clone(),
        Method::POST,
        "/api/folders/reorder",
        Some(json!({ "folder_ids": ["not-a-uuid"] })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(parse_json(&bad_body)["error"].is_string());

    // Unknown folder ID -> 404 Not Found.
    let unknown_id = ferss_core::FolderId::new().to_string();
    let (status, _, missing_body) = send(
        app.clone(),
        Method::POST,
        "/api/folders/reorder",
        Some(json!({ "folder_ids": [beta_id, unknown_id] })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(parse_json(&missing_body)["error"].is_string());

    // Valid reorder reverses Alpha and Beta and persists in GET /.
    let (status, _, reorder_body) = send(
        app.clone(),
        Method::POST,
        "/api/folders/reorder",
        Some(json!({ "folder_ids": [beta_id, alpha_id] })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let counts = &parse_json(&reorder_body)["counts"];
    assert_eq!(counts["folders"][0]["folder"]["id"], beta_id);
    assert_eq!(counts["folders"][1]["folder"]["id"], alpha_id);

    let (status, _, html_after) = send(app, Method::GET, "/", None).await;
    assert_eq!(status, StatusCode::OK);
    let beta_pos_after = html_after
        .find("data-drop-folder-name=\"Beta\"")
        .unwrap_or(usize::MAX);
    let alpha_pos_after = html_after
        .find("data-drop-folder-name=\"Alpha\"")
        .unwrap_or(0);
    assert!(beta_pos_after < alpha_pos_after);
}

#[tokio::test]
async fn delete_folder_and_feed_return_live_sidebar_counts() {
    let base_holder = Arc::new(std::sync::OnceLock::<String>::new());
    let base_ref = Arc::clone(&base_holder);
    let server = MockServer::start(move |path| {
        let base = base_ref.get().map_or("", String::as_str);
        match path {
            "/feed.xml" => ("200 OK", "application/rss+xml", rss_fixture(base)),
            _ => ("404 Not Found", "text/plain", "not found".to_owned()),
        }
    })
    .await;
    let _ = base_holder.set(server.base_url.clone());

    let state = test_state(10).await;
    let app = router(Arc::clone(&state));

    let (status, _, folder_body) = send(
        app.clone(),
        Method::POST,
        "/api/folders",
        Some(json!({ "name": "Temp Folder" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let folder_id = parse_json(&folder_body)["folder"]["id"]
        .as_str()
        .unwrap_or("")
        .to_owned();

    let (status, _, feed_body) = send(
        app.clone(),
        Method::POST,
        "/api/feeds",
        Some(json!({
            "url": format!("{}/feed.xml", server.base_url),
            "folder_id": folder_id,
            "fetch_full_text": false
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let feed_id = parse_json(&feed_body)["feed"]["id"]
        .as_str()
        .unwrap_or("")
        .to_owned();

    // Deleting the folder moves its feed into counts.uncategorized with unread count preserved.
    let (status, _, del_folder_body) = send(
        app.clone(),
        Method::DELETE,
        &format!("/api/folders/{folder_id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let del_folder = parse_json(&del_folder_body);
    assert_eq!(del_folder["deleted"], true);
    assert_eq!(del_folder["id"], folder_id);
    assert_eq!(del_folder["counts"]["total_unread"], 3);
    assert!(
        del_folder["counts"]["folders"]
            .as_array()
            .is_some_and(Vec::is_empty)
    );
    let uncat = del_folder["counts"]["uncategorized"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    assert_eq!(uncat.len(), 1);
    assert_eq!(uncat[0]["feed"]["id"], feed_id);
    assert_eq!(uncat[0]["unread_count"], 3);

    // Deleting the feed updates total_unread to 0 and removes it from counts.uncategorized.
    let (status, _, del_feed_body) = send(
        app.clone(),
        Method::DELETE,
        &format!("/api/feeds/{feed_id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let del_feed = parse_json(&del_feed_body);
    assert_eq!(del_feed["deleted"], true);
    assert_eq!(del_feed["id"], feed_id);
    assert_eq!(del_feed["counts"]["total_unread"], 0);
    assert!(
        del_feed["counts"]["uncategorized"]
            .as_array()
            .is_some_and(Vec::is_empty)
    );
}

#[tokio::test]
async fn full_text_mode_api_validation_and_stream_data_attribute() {
    let base_holder = Arc::new(std::sync::OnceLock::<String>::new());
    let base_ref = Arc::clone(&base_holder);
    let server = MockServer::start(move |path| {
        let base = base_ref.get().map_or("", String::as_str);
        match path {
            "/feed.xml" => ("200 OK", "application/rss+xml", rss_fixture(base)),
            _ => ("404 Not Found", "text/plain", "not found".to_owned()),
        }
    })
    .await;
    let _ = base_holder.set(server.base_url.clone());

    let state = test_state(10).await;
    let app = router(Arc::clone(&state));

    // Invalid full_text_mode on POST /api/feeds returns 400 JSON.
    let (status, _, bad_sub_body) = send(
        app.clone(),
        Method::POST,
        "/api/feeds",
        Some(json!({
            "url": format!("{}/feed.xml", server.base_url),
            "full_text_mode": "invalid_mode"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "body={bad_sub_body}");
    assert!(parse_json(&bad_sub_body)["error"].is_string());

    // Subscribe explicitly with full_text_mode: "on_expand".
    let (status, _, feed_body) = send(
        app.clone(),
        Method::POST,
        "/api/feeds",
        Some(json!({
            "url": format!("{}/feed.xml", server.base_url),
            "full_text_mode": "on_expand"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "body={feed_body}");
    let created = parse_json(&feed_body);
    assert_eq!(created["feed"]["full_text_mode"], "on_expand");
    let feed_id = created["feed"]["id"].as_str().unwrap_or("").to_owned();

    // Feed stream and All Items stream both mark entries with data-auto-full-text="true".
    for path in [format!("/stream/feed/{feed_id}"), "/stream/all".to_owned()] {
        let (status, _, html) = send(app.clone(), Method::GET, &path, None).await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            html.contains(r#"data-auto-full-text="true""#),
            "missing data-auto-full-text=\"true\" in {path}"
        );
        assert!(
            html.contains(r#"option value="on_expand" selected"#) || path == "/stream/all",
            "feed settings popover should pre-select on_expand on {path}"
        );
    }

    // Invalid full_text_mode on PATCH /api/feeds/{id} returns 400 JSON.
    let (status, _, bad_patch_body) = send(
        app.clone(),
        Method::PATCH,
        &format!("/api/feeds/{feed_id}"),
        Some(json!({ "full_text_mode": "whenever" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "body={bad_patch_body}");
    assert!(parse_json(&bad_patch_body)["error"].is_string());

    // Switch to manual and back to on_expand via PATCH and verify rendered attribute.
    for (mode, expected_attr) in [
        ("manual", r#"data-auto-full-text="false""#),
        ("on_expand", r#"data-auto-full-text="true""#),
    ] {
        let (status, _, patch_body) = send(
            app.clone(),
            Method::PATCH,
            &format!("/api/feeds/{feed_id}"),
            Some(json!({ "full_text_mode": mode })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "body={patch_body}");
        assert_eq!(parse_json(&patch_body)["feed"]["full_text_mode"], mode);

        let (status, _, html) = send(
            app.clone(),
            Method::GET,
            &format!("/stream/feed/{feed_id}"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            html.contains(expected_attr),
            "missing {expected_attr} for {mode}"
        );
    }
}

#[tokio::test]
async fn async_refresh_returns_202_and_status_endpoint_reports_completion() {
    let state = test_state(20).await;
    let app = router(state);

    let (status, _, initial_body) =
        send(app.clone(), Method::GET, "/api/refresh/status", None).await;
    assert_eq!(status, StatusCode::OK);
    let initial = parse_json(&initial_body);
    assert_eq!(initial["status"]["state"], "idle");
    assert!(initial["counts"].is_object());

    let (status, _, start_body) = send(app.clone(), Method::POST, "/api/refresh", None).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let started = parse_json(&start_body);
    assert_eq!(started["status"]["state"], "running");
    assert!(started["counts"].is_object());

    let mut finished = false;
    for _ in 0..40 {
        let (status, _, poll_body) =
            send(app.clone(), Method::GET, "/api/refresh/status", None).await;
        assert_eq!(status, StatusCode::OK);
        let polled = parse_json(&poll_body);
        if polled["status"]["state"] == "completed" {
            assert_eq!(polled["status"]["feeds_total"], 0);
            assert_eq!(polled["status"]["entries_added"], 0);
            assert_eq!(polled["status"]["failed"], 0);
            finished = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(finished, "async refresh should transition to completed");
}

#[tokio::test]
async fn subscribe_modal_uses_pure_css_without_svg() {
    let state = test_state(20).await;
    let app = router(state);

    let (status, _, css) = send(app.clone(), Method::GET, "/assets/style.css", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(css.contains("@property --progress"));
    assert!(css.contains("conic-gradient"));
    assert!(css.contains(".css-spinner"));
    assert!(css.contains("@keyframes ferss-spin"));

    let (status, _, html) = send(app, Method::GET, "/", None).await;
    assert_eq!(status, StatusCode::OK);
    let Some(modal_start) = html.find(r#"id="subscribe-modal""#) else {
        panic!("expected subscribe-modal in HTML");
    };
    let Some(modal_rel_end) = html[modal_start..].find(r#"id="settings-modal""#) else {
        panic!("expected settings-modal after subscribe-modal");
    };
    let modal_html = &html[modal_start..modal_start + modal_rel_end];
    assert!(modal_html.contains(r#"id="discover-progress""#));
    assert!(modal_html.contains("css-spinner"));
    assert!(modal_html.contains(r#"id="subscribe-step-progress""#));
    assert!(modal_html.contains(r#"id="subscribe-progress-ring""#));
    assert!(modal_html.contains(r#"role="progressbar""#));
    assert!(modal_html.contains(r#"id="subscribe-progress-steps""#));
    assert!(modal_html.contains(r#"data-stage="extracting_full_text""#));
    assert!(
        !modal_html.contains("<svg"),
        "subscribe modal must use pure CSS with zero SVG"
    );
}

#[tokio::test]
async fn async_subscribe_progress_api_polls_to_completion() {
    let base_holder = Arc::new(std::sync::OnceLock::<String>::new());
    let base_ref = Arc::clone(&base_holder);
    let server = MockServer::start(move |path| {
        let base = base_ref.get().map_or("", String::as_str);
        match path {
            "/feed.xml" => ("200 OK", "application/rss+xml", rss_fixture(base)),
            _ => ("404 Not Found", "text/plain", "not found".to_owned()),
        }
    })
    .await;
    let _ = base_holder.set(server.base_url.clone());

    let state = test_state(20).await;
    let app = router(state);

    // Malformed job ID -> 400; unknown job ID -> 404.
    let (status, _, _) = send(
        app.clone(),
        Method::GET,
        "/api/feeds/subscribe/not-a-uuid",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let unknown_id = ferss_core::SubscribeJobId::new();
    let (status, _, _) = send(
        app.clone(),
        Method::GET,
        &format!("/api/feeds/subscribe/{unknown_id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Invalid URL and invalid full_text_mode -> 400 JSON upfront.
    let (status, _, bad_url) = send(
        app.clone(),
        Method::POST,
        "/api/feeds/subscribe",
        Some(json!({ "url": "javascript:alert(1)" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "body={bad_url}");

    let (status, _, bad_mode) = send(
        app.clone(),
        Method::POST,
        "/api/feeds/subscribe",
        Some(json!({
            "url": format!("{}/feed.xml", server.base_url),
            "full_text_mode": "bogus"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "body={bad_mode}");

    // Valid async subscribe returns 202 and polls to completion with redirect_url.
    let (status, _, start_body) = send(
        app.clone(),
        Method::POST,
        "/api/feeds/subscribe",
        Some(json!({
            "url": format!("{}/feed.xml", server.base_url),
            "full_text_mode": "manual"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "body={start_body}");
    let started = parse_json(&start_body);
    let job_id = started["job_id"].as_str().unwrap_or("").to_owned();
    assert_ne!(job_id, "");
    assert_eq!(started["status"]["state"], "running");
    assert!(started["redirect_url"].is_null());

    let mut completed = false;
    for _ in 0..80 {
        let (status, _, poll_body) = send(
            app.clone(),
            Method::GET,
            &format!("/api/feeds/subscribe/{job_id}"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "body={poll_body}");
        let polled = parse_json(&poll_body);
        if polled["status"]["state"] == "completed" {
            let feed_id = polled["status"]["feed"]["id"].as_str().unwrap_or("");
            assert_eq!(polled["status"]["entries_added"], 3);
            assert_eq!(polled["status"]["progress"]["percent"], 100);
            assert_eq!(polled["redirect_url"], format!("/stream/feed/{feed_id}"));
            completed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(completed, "async subscribe job should reach completed");
}
