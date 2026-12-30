//! Integration tests for triage rule management UI, Filtered stream, API validation, CSRF, and multi-user isolation.

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use ferss_core::{
    EntryId, EntryIdentity, EntryUid, FeedHttpClient, FeedHttpClientConfig, FeedId, FeedTitle,
    FeedUrl, FullTextMode, NewEntry, NewFeed, PollerConfig, ReaderService, RetentionPolicy, Store,
    UnixMillis,
};
use ferss_web::{
    AuthConfig, AuthMode, ProxyAuthConfig, UserStoreManager, WebConfig, WebState, hash_password,
    parse_proxy_user_header, router,
};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

fn test_http_client() -> FeedHttpClient {
    let Ok(client) = FeedHttpClient::new(FeedHttpClientConfig {
        timeout: Duration::from_secs(5),
        max_body_bytes: 1024 * 1024,
        ..FeedHttpClientConfig::default()
    }) else {
        panic!("HTTP client should build");
    };
    client
}

async fn test_app() -> (axum::Router, Arc<Store>) {
    let Ok(store) = Store::open_in_memory().await else {
        panic!("in-memory store should open");
    };
    let store = Arc::new(store);
    let service = Arc::new(ReaderService::new(
        Arc::clone(&store),
        test_http_client(),
        PollerConfig::default(),
        RetentionPolicy::default(),
    ));
    let state = Arc::new(WebState::new(service, WebConfig::default()));
    (router(state), store)
}

async fn seed_feed_and_entries(store: &Store) -> (FeedId, EntryId, EntryId) {
    let now = UnixMillis::from_millis(1_700_000_000_000);
    let Ok(feed_url) = FeedUrl::parse_user_input("https://example.com/feed.xml") else {
        panic!("feed url should parse");
    };
    let Ok(feed_title) = FeedTitle::parse("Example Tech") else {
        panic!("feed title should parse");
    };
    let Ok(feed) = store
        .subscribe_feed(
            NewFeed {
                feed_url,
                site_url: None,
                title: feed_title,
                folder_id: None,
                full_text_mode: FullTextMode::Manual,
            },
            now,
        )
        .await
    else {
        panic!("feed should subscribe");
    };

    let uid_promo = EntryUid::derive(&feed.feed_url, EntryIdentity::Guid("promo-1"));
    let uid_rust = EntryUid::derive(&feed.feed_url, EntryIdentity::Guid("rust-1"));
    let entries = vec![
        NewEntry {
            entry_uid: uid_promo,
            feed_id: feed.id,
            guid: Some("promo-1".to_owned()),
            url: None,
            title: "Sponsored webinar giveaway".to_owned(),
            author: Some("Promo Bot".to_owned()),
            summary_html: None,
            content_html: None,
            full_text_html: None,
            plain_text: "Buy our cloud widget today.".to_owned(),
            published_at: now,
            fetched_at: now,
        },
        NewEntry {
            entry_uid: uid_rust,
            feed_id: feed.id,
            guid: Some("rust-1".to_owned()),
            url: None,
            title: "Rust compiler deep dive".to_owned(),
            author: Some("Alice".to_owned()),
            summary_html: None,
            content_html: None,
            full_text_html: None,
            plain_text: "Borrow checker improvements and diagnostics.".to_owned(),
            published_at: UnixMillis::from_millis(now.as_millis() + 1_000),
            fetched_at: UnixMillis::from_millis(now.as_millis() + 1_000),
        },
    ];
    let Ok(inserted) = store.ingest_entries(&entries).await else {
        panic!("entries should ingest");
    };
    assert_eq!(inserted.len(), 2);
    (feed.id, inserted[0], inserted[1])
}

async fn send_req(
    app: &axum::Router,
    req: Request<Body>,
) -> (StatusCode, axum::http::HeaderMap, String) {
    let Ok(resp) = app.clone().oneshot(req).await;
    let status = resp.status();
    let headers = resp.headers().clone();
    let Ok(bytes) = resp.into_body().collect().await else {
        panic!("response body should collect");
    };
    let body = String::from_utf8_lossy(&bytes.to_bytes()).into_owned();
    (status, headers, body)
}

fn json_req(method: Method, uri: &str, body: Option<Value>) -> Request<Body> {
    let builder = Request::builder().method(method).uri(uri);
    let req = match body {
        Some(value) => builder
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(value.to_string())),
        None => builder.body(Body::empty()),
    };
    let Ok(built) = req else {
        panic!("request should build");
    };
    built
}

fn parse_json(raw: &str) -> Value {
    let Ok(val) = serde_json::from_str::<Value>(raw) else {
        panic!("expected valid JSON, got: {raw}");
    };
    val
}

fn assert_no_duplicate_class_attrs(html: &str) {
    let mut rest = html;
    while let Some(open_idx) = rest.find('<') {
        rest = &rest[open_idx + 1..];
        if rest.starts_with('/') || rest.starts_with('!') {
            continue;
        }
        let Some(close_idx) = rest.find('>') else {
            break;
        };
        let tag = &rest[..close_idx];
        let count = tag.matches(" class=\"").count();
        assert!(
            count <= 1,
            "found duplicate class attribute in tag: <{tag}>"
        );
        rest = &rest[close_idx + 1..];
    }
}

#[tokio::test]
async fn filters_page_renders_status_and_preselects_feed() {
    let (app, store) = test_app().await;
    let (feed_id, _, _) = seed_feed_and_entries(&store).await;

    let Ok(req) = Request::builder().uri("/filters").body(Body::empty()) else {
        panic!("request should build");
    };
    let (status, _, body) = send_req(&app, req).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("Deterministic rules: Active"));
    assert!(body.contains("Disabled"));
    assert!(body.contains("triage-rule-form"));
    assert!(body.contains("btn-reapply-triage"));
    assert!(body.contains(r#"id="edit-rule-modal""#));
    assert!(body.contains(r#"id="edit-rule-form""#));
    assert!(body.contains(r#"id="global-rules-list""#));
    assert!(body.contains(r#"id="per-feed-rules-list""#));
    assert_no_duplicate_class_attrs(&body);

    // Seed a rule so we verify edit button and structured data attributes.
    let (create_status, _, _) = send_req(
        &app,
        json_req(
            Method::POST,
            "/api/triage/rules",
            Some(json!({
                "name": "Rust Posts",
                "feed_id": feed_id.to_string(),
                "action": "highlight",
                "matcher": { "kind": "semantic", "criterion": "Rust programming", "threshold": 0.65 }
            })),
        ),
    )
    .await;
    assert_eq!(create_status, StatusCode::CREATED);

    let Ok(with_rule_req) = Request::builder().uri("/filters").body(Body::empty()) else {
        panic!("request should build");
    };
    let (status, _, with_rule_body) = send_req(&app, with_rule_req).await;
    assert_eq!(status, StatusCode::OK);
    assert!(with_rule_body.contains("data-edit-rule-id="));
    assert!(with_rule_body.contains(r#"data-rule-name="Rust Posts""#));
    assert!(with_rule_body.contains(r#"data-rule-matcher-kind="semantic""#));
    assert!(with_rule_body.contains(r#"data-rule-pattern="Rust programming""#));
    assert!(with_rule_body.contains(r#"data-rule-threshold="0.65""#));
    assert!(with_rule_body.contains(r#"data-rule-action="highlight""#));
    assert_no_duplicate_class_attrs(&with_rule_body);

    let Ok(scoped_req) = Request::builder()
        .uri(format!("/filters?feed={feed_id}"))
        .body(Body::empty())
    else {
        panic!("request should build");
    };
    let (status, _, scoped_body) = send_req(&app, scoped_req).await;
    assert_eq!(status, StatusCode::OK);
    let expected_selected = format!(r#"value="{feed_id}" selected"#);
    assert!(
        scoped_body.contains(&expected_selected),
        "expected feed option {feed_id} to be selected in {scoped_body}"
    );
    assert_no_duplicate_class_attrs(&scoped_body);
}

#[tokio::test]
async fn triage_rule_validation_errors() {
    let (app, _store) = test_app().await;

    // Invalid regex -> 400
    let (status, _, _) = send_req(
        &app,
        json_req(
            Method::POST,
            "/api/triage/rules",
            Some(json!({
                "name": "Bad Regex",
                "action": "mute",
                "matcher": { "kind": "regex", "pattern": "[unclosed", "field": "title" }
            })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Empty pattern -> 400
    let (status, _, _) = send_req(
        &app,
        json_req(
            Method::POST,
            "/api/triage/rules",
            Some(json!({
                "name": "Empty",
                "action": "mute",
                "matcher": { "kind": "keyword", "pattern": "   ", "field": "any" }
            })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Out-of-range semantic threshold -> 400
    let (status, _, _) = send_req(
        &app,
        json_req(
            Method::POST,
            "/api/triage/rules",
            Some(json!({
                "name": "Bad Threshold",
                "action": "highlight",
                "matcher": { "kind": "semantic", "criterion": "systems", "threshold": 1.5 }
            })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Unknown feed -> 404
    let missing_feed = FeedId::new();
    let (status, _, _) = send_req(
        &app,
        json_req(
            Method::POST,
            "/api/triage/rules",
            Some(json!({
                "name": "Missing Feed",
                "feed_id": missing_feed.to_string(),
                "action": "mute",
                "matcher": { "kind": "keyword", "pattern": "ads", "field": "any" }
            })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn triage_rule_crud_lifecycle() {
    let (app, store) = test_app().await;
    let (feed_id, _, _) = seed_feed_and_entries(&store).await;

    // Create -> 201
    let (status, _, body) = send_req(
        &app,
        json_req(
            Method::POST,
            "/api/triage/rules",
            Some(json!({
                "name": "Mute Promo",
                "feed_id": feed_id.to_string(),
                "action": "mute",
                "matcher": { "kind": "keyword", "pattern": "sponsored", "field": "title" }
            })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let created = parse_json(&body);
    let rule_id = created["rule"]["id"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    assert_ne!(rule_id, "");
    assert_eq!(created["rule"]["enabled"], true);

    // List -> 200
    let (status, _, body) = send_req(&app, json_req(Method::GET, "/api/triage/rules", None)).await;
    assert_eq!(status, StatusCode::OK);
    let listed = parse_json(&body);
    assert_eq!(listed["rules"].as_array().map(Vec::len), Some(1));
    assert_eq!(listed["status"]["mode"], "disabled");

    // Patch toggle disabled and rename -> 200
    let (status, _, body) = send_req(
        &app,
        json_req(
            Method::PATCH,
            &format!("/api/triage/rules/{rule_id}"),
            Some(json!({ "enabled": false })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(parse_json(&body)["rule"]["enabled"], false);

    let (status, _, body) = send_req(
        &app,
        json_req(
            Method::PATCH,
            &format!("/api/triage/rules/{rule_id}"),
            Some(json!({
                "name": "Mute Sponsored",
                "feed_id": null,
                "action": "highlight",
                "matcher": { "kind": "semantic", "criterion": "Rust programming, 40c3", "threshold": 0.6 },
                "enabled": true
            })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let updated = parse_json(&body);
    assert_eq!(updated["rule"]["name"], "Mute Sponsored");
    assert!(updated["rule"]["feed_id"].is_null());
    assert_eq!(updated["rule"]["action"], "highlight");
    assert_eq!(updated["rule"]["matcher"]["kind"], "semantic");
    assert_eq!(
        updated["rule"]["matcher"]["criterion"],
        "Rust programming, 40c3"
    );
    assert_eq!(updated["rule"]["enabled"], true);

    // Delete -> 200, then second delete -> 404
    let (status, _, body) = send_req(
        &app,
        json_req(
            Method::DELETE,
            &format!("/api/triage/rules/{rule_id}"),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(parse_json(&body)["deleted"], true);

    let (status, _, _) = send_req(
        &app,
        json_req(
            Method::DELETE,
            &format!("/api/triage/rules/{rule_id}"),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn reapply_filtered_stream_badges_and_unmute_flow() {
    let (app, store) = test_app().await;
    let (_feed_id, promo_id, _rust_id) = seed_feed_and_entries(&store).await;

    // Create one mute rule and one highlight rule.
    let (status, _, _) = send_req(
        &app,
        json_req(
            Method::POST,
            "/api/triage/rules",
            Some(json!({
                "name": "Mute Sponsored",
                "action": "mute",
                "matcher": { "kind": "keyword", "pattern": "sponsored", "field": "title" }
            })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    let (status, _, _) = send_req(
        &app,
        json_req(
            Method::POST,
            "/api/triage/rules",
            Some(json!({
                "name": "Highlight Rust",
                "action": "highlight",
                "matcher": { "kind": "keyword", "pattern": "rust compiler", "field": "title" }
            })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    // Reapply with empty body defaults cleanly.
    let (status, _, body) =
        send_req(&app, json_req(Method::POST, "/api/triage/reapply", None)).await;
    assert_eq!(status, StatusCode::OK);
    let reapply = parse_json(&body);
    assert_eq!(reapply["stats"]["evaluated"], 2);
    assert_eq!(reapply["stats"]["muted"], 1);
    assert_eq!(reapply["stats"]["highlighted"], 1);
    assert_eq!(reapply["counts"]["total_filtered"], 1);
    assert_eq!(reapply["counts"]["total_unread"], 1);

    // /stream/all shows Highlighted entry with badge and hides muted entry.
    let Ok(all_req) = Request::builder().uri("/stream/all").body(Body::empty()) else {
        panic!("request should build");
    };
    let (status, _, all_html) = send_req(&app, all_req).await;
    assert_eq!(status, StatusCode::OK);
    assert!(all_html.contains("Rust compiler deep dive"));
    assert!(all_html.contains("★ "));
    assert!(all_html.contains("Highlight Rust"));
    assert!(!all_html.contains("Sponsored webinar giveaway"));
    assert_no_duplicate_class_attrs(&all_html);

    // /stream/filtered shows muted entry even in list mode with Unmute button.
    let Ok(filtered_req) = Request::builder()
        .uri("/stream/filtered?view=list")
        .body(Body::empty())
    else {
        panic!("request should build");
    };
    let (status, _, filtered_html) = send_req(&app, filtered_req).await;
    assert_eq!(status, StatusCode::OK);
    assert!(filtered_html.contains("Sponsored webinar giveaway"));
    assert!(filtered_html.contains("Muted · "));
    assert!(filtered_html.contains("Mute Sponsored"));
    assert!(filtered_html.contains("data-action=\"unmute\""));
    assert!(filtered_html.contains(&format!("data-unmute-entry-id=\"{promo_id}\"")));
    assert_no_duplicate_class_attrs(&filtered_html);

    // Unmute restores entry to unread in /stream/all and clears Filtered count.
    let (status, _, body) = send_req(
        &app,
        json_req(
            Method::POST,
            &format!("/api/entries/{promo_id}/unmute"),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let unmuted = parse_json(&body);
    assert_eq!(unmuted["unmuted"], true);
    assert_eq!(unmuted["counts"]["total_filtered"], 0);
    assert_eq!(unmuted["counts"]["total_unread"], 2);

    let Ok(all_after_req) = Request::builder().uri("/stream/all").body(Body::empty()) else {
        panic!("request should build");
    };
    let (status, _, all_after_html) = send_req(&app, all_after_req).await;
    assert_eq!(status, StatusCode::OK);
    assert!(all_after_html.contains("Sponsored webinar giveaway"));
    assert_no_duplicate_class_attrs(&all_after_html);

    let Ok(empty_filtered_req) = Request::builder()
        .uri("/stream/filtered")
        .body(Body::empty())
    else {
        panic!("request should build");
    };
    let (status, _, empty_filtered_html) = send_req(&app, empty_filtered_req).await;
    assert_eq!(status, StatusCode::OK);
    assert!(empty_filtered_html.contains("No muted entries"));
    assert_no_duplicate_class_attrs(&empty_filtered_html);
}

async fn login_and_fetch_csrf(app: &axum::Router, password: &str) -> (String, String) {
    let Ok(login_req) = Request::builder()
        .method(Method::POST)
        .uri("/login")
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(format!("password={password}")))
    else {
        panic!("login request should build");
    };
    let (status, headers, _) = send_req(app, login_req).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let cookie = headers
        .get(header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .unwrap_or_default()
        .to_owned();

    let Ok(filters_req) = Request::builder()
        .uri("/filters")
        .header(header::COOKIE, &cookie)
        .body(Body::empty())
    else {
        panic!("filters request should build");
    };
    let (status, _, html) = send_req(app, filters_req).await;
    assert_eq!(status, StatusCode::OK);
    let marker = r#"<meta name="csrf-token" content=""#;
    let Some(start) = html.find(marker) else {
        panic!("expected csrf meta tag");
    };
    let rest = &html[start + marker.len()..];
    let Some(end) = rest.find('"') else {
        panic!("expected closing quote");
    };
    (cookie, rest[..end].to_owned())
}

fn attach_header(req: &mut Request<Body>, name: header::HeaderName, value: &str) {
    let Ok(parsed) = value.parse() else {
        panic!("header value should parse: {value}");
    };
    req.headers_mut().insert(name, parsed);
}

#[tokio::test]
async fn triage_mutating_endpoints_enforce_csrf_under_password_auth() {
    let Ok(store) = Store::open_in_memory().await else {
        panic!("in-memory store should open");
    };
    let store = Arc::new(store);
    let (_, promo_id, _) = seed_feed_and_entries(&store).await;
    let service = Arc::new(ReaderService::new(
        store,
        test_http_client(),
        PollerConfig::default(),
        RetentionPolicy::default(),
    ));
    let Ok(password_hash) = hash_password("secret") else {
        panic!("password should hash");
    };
    let state = Arc::new(WebState::new(
        service,
        WebConfig {
            session_gap: Duration::from_mins(30),
            page_size: 50,
            auth: AuthMode::Password(AuthConfig::new(password_hash)),
        },
    ));
    let app = router(state);
    let (cookie, csrf) = login_and_fetch_csrf(&app, "secret").await;

    let mut create_no_csrf = json_req(
        Method::POST,
        "/api/triage/rules",
        Some(json!({
            "name": "No CSRF",
            "action": "mute",
            "matcher": { "kind": "keyword", "pattern": "ads", "field": "any" }
        })),
    );
    attach_header(&mut create_no_csrf, header::COOKIE, &cookie);
    assert_eq!(
        send_req(&app, create_no_csrf).await.0,
        StatusCode::FORBIDDEN
    );

    let mut reapply_no_csrf = json_req(Method::POST, "/api/triage/reapply", None);
    attach_header(&mut reapply_no_csrf, header::COOKIE, &cookie);
    assert_eq!(
        send_req(&app, reapply_no_csrf).await.0,
        StatusCode::FORBIDDEN
    );

    let mut unmute_no_csrf = json_req(
        Method::POST,
        &format!("/api/entries/{promo_id}/unmute"),
        None,
    );
    attach_header(&mut unmute_no_csrf, header::COOKIE, &cookie);
    assert_eq!(
        send_req(&app, unmute_no_csrf).await.0,
        StatusCode::FORBIDDEN
    );

    let mut create_ok = json_req(
        Method::POST,
        "/api/triage/rules",
        Some(json!({
            "name": "With CSRF",
            "action": "mute",
            "matcher": { "kind": "keyword", "pattern": "ads", "field": "any" }
        })),
    );
    attach_header(&mut create_ok, header::COOKIE, &cookie);
    attach_header(
        &mut create_ok,
        header::HeaderName::from_static("x-csrf-token"),
        &csrf,
    );
    assert_eq!(send_req(&app, create_ok).await.0, StatusCode::CREATED);
}

#[tokio::test]
async fn multi_user_triage_rules_are_isolated() {
    let Ok(tmp) = tempfile::tempdir() else {
        panic!("tempdir should create");
    };
    let Ok(manager) = UserStoreManager::new(
        tmp.path().join("users"),
        PollerConfig::default(),
        RetentionPolicy::default(),
    ) else {
        panic!("manager should build");
    };
    let Ok(user_header) = parse_proxy_user_header("Remote-User") else {
        panic!("header should parse");
    };
    let state = Arc::new(WebState::new_multi_user(
        Arc::new(manager),
        WebConfig {
            session_gap: Duration::from_mins(30),
            page_size: 50,
            auth: AuthMode::TrustedProxy(ProxyAuthConfig {
                user_header,
                secret: None,
                trusted_proxies: None,
                allowed_users: None,
                admin_user: None,
            }),
        },
    ));
    let app = router(state);

    let mut create_alice = json_req(
        Method::POST,
        "/api/triage/rules",
        Some(json!({
            "name": "Alice Only Rule",
            "action": "mute",
            "matcher": { "kind": "keyword", "pattern": "crypto", "field": "any" }
        })),
    );
    create_alice.headers_mut().insert(
        "remote-user",
        "alice".parse().unwrap_or_else(|_| panic!("valid header")),
    );
    let (status, _, _) = send_req(&app, create_alice).await;
    assert_eq!(status, StatusCode::CREATED);

    let mut list_alice = json_req(Method::GET, "/api/triage/rules", None);
    list_alice.headers_mut().insert(
        "remote-user",
        "alice".parse().unwrap_or_else(|_| panic!("valid header")),
    );
    let (status, _, alice_body) = send_req(&app, list_alice).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        parse_json(&alice_body)["rules"].as_array().map(Vec::len),
        Some(1)
    );

    let mut list_bob = json_req(Method::GET, "/api/triage/rules", None);
    list_bob.headers_mut().insert(
        "remote-user",
        "bob".parse().unwrap_or_else(|_| panic!("valid header")),
    );
    let (status, _, bob_body) = send_req(&app, list_bob).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        parse_json(&bob_body)["rules"].as_array().map(Vec::len),
        Some(0)
    );
}
