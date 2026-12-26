//! Integration tests for `ferss-web` HTML pages, static assets, and JSON/fragment APIs.

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use ferss_core::{
    FeedHttpClient, FeedHttpClientConfig, PollerConfig, ReaderService, RetentionPolicy, Store,
    UnixMillis,
};
use ferss_web::{WebConfig, WebState, router};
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
            auth: None,
        },
    ))
}

async fn send(
    app: axum::Router,
    method: Method,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, String, String) {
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
    let content_type = resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_owned();
    let Ok(collected) = resp.into_body().collect().await else {
        panic!("response body should collect");
    };
    let text = String::from_utf8_lossy(&collected.to_bytes()).into_owned();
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

    let (status, ct, html) = send(app, Method::GET, "/", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(ct.contains("text/html"));
    assert!(html.contains("href=\"/assets/favicon.svg\""));
    assert!(html.contains("src=\"/assets/favicon.svg\""));
    assert!(html.contains("src=\"/assets/logo.svg\""));
    assert!(html.contains("Your reader is empty"));
    assert!(html.contains("ferss-theme"));
    assert!(html.contains("id=\"sidebar\""));
    assert!(html.contains("id=\"search-input\""));
    assert!(html.contains("id=\"subscribe-modal\""));
    assert!(html.contains("id=\"help-modal\""));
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
    let entries = state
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
    assert_eq!(patched_feed["feed"]["fetch_full_text"], true);

    let (status, _, _) = send(
        app.clone(),
        Method::DELETE,
        &format!("/api/folders/{folder_id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _, _) = send(
        app.clone(),
        Method::DELETE,
        &format!("/api/feeds/{failing_feed_id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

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

    let Ok(entries) = state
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
