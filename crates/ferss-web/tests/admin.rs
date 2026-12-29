//! Integration tests for admin dashboard authorization, inspection, and content deletion.

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{HeaderName, Method, Request, StatusCode, header};
use ferss_core::{PollerConfig, ReaderService, RetentionPolicy, Store, Username};
use ferss_web::{
    AuthMode, DEFAULT_PROXY_USER_HEADER, PROXY_SECRET_HEADER_NAME, ProxyAuthConfig, ProxySecret,
    UserStoreManager, WebConfig, WebState, router,
};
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

fn proxy_app(users_root: std::path::PathBuf, secret: &str, admin: &str) -> axum::Router {
    let Ok(manager) = UserStoreManager::new(
        users_root,
        PollerConfig::default(),
        RetentionPolicy::default(),
    ) else {
        panic!("UserStoreManager should initialize");
    };
    let Ok(secret) = secret.parse::<ProxySecret>() else {
        panic!("proxy secret should parse");
    };
    let Ok(admin_user) = Username::parse(admin) else {
        panic!("admin username should parse");
    };
    let state = Arc::new(WebState::new_multi_user(
        Arc::new(manager),
        WebConfig {
            session_gap: Duration::from_mins(30),
            page_size: 50,
            auth: AuthMode::TrustedProxy(ProxyAuthConfig {
                user_header: HeaderName::from_static(DEFAULT_PROXY_USER_HEADER),
                secret: Some(secret),
                trusted_proxies: None,
                allowed_users: None,
                admin_user: Some(admin_user),
            }),
        },
    ));
    router(state)
}

async fn send_req(app: &axum::Router, req: Request<Body>) -> (StatusCode, String) {
    let Ok(resp) = app.clone().oneshot(req).await;
    let status = resp.status();
    let Ok(bytes) = resp.into_body().collect().await else {
        panic!("response body should collect");
    };
    (
        status,
        String::from_utf8_lossy(&bytes.to_bytes()).into_owned(),
    )
}

fn parse_json(raw: &str) -> Value {
    match serde_json::from_str(raw) {
        Ok(value) => value,
        Err(err) => panic!("expected valid JSON, got {err}: {raw}"),
    }
}

fn proxy_request(
    method: Method,
    uri: &str,
    user: &str,
    secret: &str,
    json_body: Option<Value>,
) -> Request<Body> {
    let builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("remote-user", user)
        .header(PROXY_SECRET_HEADER_NAME, secret)
        .header("sec-fetch-site", "same-origin");
    let req_result = match json_body {
        Some(value) => {
            let Ok(encoded) = serde_json::to_vec(&value) else {
                panic!("JSON body should serialize");
            };
            builder
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(encoded))
        }
        None => builder.body(Body::empty()),
    };
    let Ok(req) = req_result else {
        panic!("request should build");
    };
    req
}

async fn subscribe(app: &axum::Router, user: &str, secret: &str, feed_url: &str) -> String {
    let (status, body) = send_req(
        app,
        proxy_request(
            Method::POST,
            "/api/feeds",
            user,
            secret,
            Some(json!({
                "url": feed_url,
                "fetch_full_text": false
            })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "body={body}");
    let parsed = parse_json(&body);
    let Some(id) = parsed["feed"]["id"].as_str() else {
        panic!("missing feed.id in subscribe response: {body}");
    };
    id.to_owned()
}

async fn start_admin_mock_server() -> MockServer {
    MockServer::start(|path| match path {
        "/alice.xml" => (
            "200 OK",
            "application/rss+xml",
            r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0"><channel><title>Alice Notes</title><link>http://example.com/</link>
<item><guid>a1</guid><title>Alice Entry One</title><description>Token alicemuon</description></item>
</channel></rss>"#
                .to_owned(),
        ),
        "/bob-one.xml" => (
            "200 OK",
            "application/rss+xml",
            r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0"><channel><title>Bob First Feed</title><link>http://example.com/</link>
<item><guid>b1</guid><title>Bob First Article</title><description>Token bobalpha</description></item>
<item><guid>b2</guid><title>Bob Second Article</title><description>Token bobbeta</description></item>
</channel></rss>"#
                .to_owned(),
        ),
        "/bob-two.xml" => (
            "200 OK",
            "application/rss+xml",
            r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0"><channel><title>Bob Second Feed</title><link>http://example.com/</link>
<item><guid>b3</guid><title>Bob Third Article</title><description>Token bobgamma</description></item>
</channel></rss>"#
                .to_owned(),
        ),
        _ => ("404 Not Found", "text/plain", "not found".to_owned()),
    })
    .await
}

#[tokio::test]
async fn single_user_mode_denies_admin_routes() {
    let Ok(store) = Store::open_in_memory().await else {
        panic!("in-memory store should open");
    };
    let Ok(service) = ReaderService::with_defaults(Arc::new(store)) else {
        panic!("reader service should initialize");
    };
    let state = Arc::new(WebState::new(Arc::new(service), WebConfig::default()));
    let app = router(state);

    for path in ["/admin", "/api/admin/users"] {
        let Ok(req) = Request::builder()
            .method(Method::GET)
            .uri(path)
            .body(Body::empty())
        else {
            panic!("request should build");
        };
        let (status, _) = send_req(&app, req).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "path={path}");
    }
}

#[tokio::test]
async fn non_admin_is_forbidden_and_topbar_hides_admin_link() {
    let Ok(tmp) = tempfile::tempdir() else {
        panic!("tempdir should create");
    };
    let secret = "admin-test-secret";
    let app = proxy_app(tmp.path().join("users"), secret, "alice");

    // Admin topbar shows Admin button; non-admin topbar omits it.
    let (status, alice_home) =
        send_req(&app, proxy_request(Method::GET, "/", "alice", secret, None)).await;
    assert_eq!(status, StatusCode::OK);
    assert!(alice_home.contains("id=\"btn-admin\""));
    assert!(alice_home.contains("href=\"/admin\""));

    let (status, bob_home) =
        send_req(&app, proxy_request(Method::GET, "/", "bob", secret, None)).await;
    assert_eq!(status, StatusCode::OK);
    assert!(!bob_home.contains("id=\"btn-admin\""));

    for (method, path) in [
        (Method::GET, "/admin"),
        (Method::GET, "/admin/users/alice"),
        (Method::GET, "/api/admin/users"),
        (Method::DELETE, "/api/admin/users/alice/entries"),
        (Method::DELETE, "/api/admin/users/alice"),
    ] {
        let (status, _) = send_req(
            &app,
            proxy_request(method.clone(), path, "bob", secret, None),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}");
    }
}

async fn assert_initial_admin_views(
    app: &axum::Router,
    secret: &str,
    users_root: &std::path::Path,
) {
    let (status, dash_html) = send_req(
        app,
        proxy_request(Method::GET, "/admin", "alice", secret, None),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(dash_html.contains("Admin Dashboard"));
    assert!(dash_html.contains("alice"));
    assert!(dash_html.contains("bob"));
    assert!(dash_html.contains("href=\"/admin/users/bob\""));
    assert!(dash_html.contains("data-admin-delete-user=\"bob\""));
    assert!(!dash_html.contains("data-admin-delete-user=\"alice\""));

    let (status, detail_html) = send_req(
        app,
        proxy_request(Method::GET, "/admin/users/bob", "alice", secret, None),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(detail_html.contains("Bob First Feed"));
    assert!(detail_html.contains("Bob Second Feed"));
    assert!(detail_html.contains("Delete feed &amp; entries"));

    let (status, list_raw) = send_req(
        app,
        proxy_request(Method::GET, "/api/admin/users", "alice", secret, None),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let list_json = parse_json(&list_raw);
    let Some(users) = list_json["users"].as_array() else {
        panic!("expected users array: {list_raw}");
    };
    assert_eq!(users.len(), 2);
    assert_eq!(users[0]["username"], "alice");
    assert_eq!(users[0]["is_admin"], true);
    assert_eq!(users[0]["stats"]["feed_count"], 1);
    assert_eq!(users[0]["stats"]["entry_count"], 1);
    assert!(users[0]["disk_bytes"].as_u64().is_some_and(|b| b > 0));
    assert_eq!(users[1]["username"], "bob");
    assert_eq!(users[1]["is_admin"], false);
    assert_eq!(users[1]["stats"]["feed_count"], 2);
    assert_eq!(users[1]["stats"]["entry_count"], 3);
    assert!(users[1]["disk_bytes"].as_u64().is_some_and(|b| b > 0));

    let (status, bob_raw) = send_req(
        app,
        proxy_request(Method::GET, "/api/admin/users/bob", "alice", secret, None),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let bob_json = parse_json(&bob_raw);
    assert_eq!(bob_json["summary"]["stats"]["feed_count"], 2);
    assert_eq!(bob_json["summary"]["stats"]["entry_count"], 3);
    assert!(
        bob_json["summary"]["disk_bytes"]
            .as_u64()
            .is_some_and(|b| b > 0)
    );

    // Missing users return 404 and are never auto-provisioned on disk.
    for path in ["/api/admin/users/ghost", "/admin/users/ghost"] {
        let (status, _) =
            send_req(app, proxy_request(Method::GET, path, "alice", secret, None)).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "path={path}");
    }
    assert!(!users_root.join("ghost").exists());
}

async fn assert_purge_bob_first_feed(app: &axum::Router, secret: &str, bob_feed_one: &str) {
    let (status, purge_raw) = send_req(
        app,
        proxy_request(
            Method::DELETE,
            &format!("/api/admin/users/bob/feeds/{bob_feed_one}"),
            "alice",
            secret,
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={purge_raw}");
    let purge_json = parse_json(&purge_raw);
    assert_eq!(purge_json["deleted"], true);
    assert_eq!(purge_json["entries_removed"], 2);
    assert_eq!(purge_json["summary"]["stats"]["feed_count"], 1);
    assert_eq!(purge_json["summary"]["stats"]["entry_count"], 1);

    let (status, bob_search_purged) = send_req(
        app,
        proxy_request(Method::GET, "/search?q=bobalpha", "bob", secret, None),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(!bob_search_purged.contains("Bob First Article"));

    let (status, bob_search_kept) = send_req(
        app,
        proxy_request(Method::GET, "/search?q=bobgamma", "bob", secret, None),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(bob_search_kept.contains("Bob Third Article"));

    let (status, alice_search) = send_req(
        app,
        proxy_request(Method::GET, "/search?q=alicemuon", "alice", secret, None),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(alice_search.contains("Alice Entry One"));
}

async fn assert_clear_bob_entries(app: &axum::Router, secret: &str) {
    let (status, clear_raw) = send_req(
        app,
        proxy_request(
            Method::DELETE,
            "/api/admin/users/bob/entries",
            "alice",
            secret,
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={clear_raw}");
    let clear_json = parse_json(&clear_raw);
    assert_eq!(clear_json["cleared"], true);
    assert_eq!(clear_json["entries_removed"], 1);
    assert_eq!(clear_json["summary"]["stats"]["feed_count"], 1);
    assert_eq!(clear_json["summary"]["stats"]["entry_count"], 0);

    let (status, bob_search_cleared) = send_req(
        app,
        proxy_request(Method::GET, "/search?q=bobgamma", "bob", secret, None),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(!bob_search_cleared.contains("Bob Third Article"));

    let (status, bob_home) =
        send_req(app, proxy_request(Method::GET, "/", "bob", secret, None)).await;
    assert_eq!(status, StatusCode::OK);
    assert!(bob_home.contains("Bob Second Feed"));
}

async fn assert_delete_users(app: &axum::Router, secret: &str, users_root: &std::path::Path) {
    // Refuse self-delete for active admin user.
    let (status, self_del_raw) = send_req(
        app,
        proxy_request(
            Method::DELETE,
            "/api/admin/users/alice",
            "alice",
            secret,
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "body={self_del_raw}");

    // Delete Bob's user directory and confirm removal from disk and user listing.
    let (status, del_raw) = send_req(
        app,
        proxy_request(
            Method::DELETE,
            "/api/admin/users/bob",
            "alice",
            secret,
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={del_raw}");
    let del_json = parse_json(&del_raw);
    assert_eq!(del_json["deleted"], true);
    assert_eq!(del_json["username"], "bob");
    assert!(!users_root.join("bob").exists());

    let (status, list_after_raw) = send_req(
        app,
        proxy_request(Method::GET, "/api/admin/users", "alice", secret, None),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let list_after = parse_json(&list_after_raw);
    let Some(users_after) = list_after["users"].as_array() else {
        panic!("expected users array: {list_after_raw}");
    };
    assert_eq!(users_after.len(), 1);
    assert_eq!(users_after[0]["username"], "alice");

    // Deleting an already-removed user returns 404 without recreating its directory.
    let (status, _) = send_req(
        app,
        proxy_request(
            Method::DELETE,
            "/api/admin/users/bob",
            "alice",
            secret,
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(!users_root.join("bob").exists());
}

#[tokio::test]
async fn admin_can_inspect_purge_feed_clear_entries_and_delete_user() {
    let server = start_admin_mock_server().await;
    let Ok(tmp) = tempfile::tempdir() else {
        panic!("tempdir should create");
    };
    let users_root = tmp.path().join("users");
    let secret = "admin-crud-secret";
    let app = proxy_app(users_root.clone(), secret, "alice");

    subscribe(
        &app,
        "alice",
        secret,
        &format!("{}/alice.xml", server.base_url),
    )
    .await;
    let bob_feed_one = subscribe(
        &app,
        "bob",
        secret,
        &format!("{}/bob-one.xml", server.base_url),
    )
    .await;
    subscribe(
        &app,
        "bob",
        secret,
        &format!("{}/bob-two.xml", server.base_url),
    )
    .await;

    assert_initial_admin_views(&app, secret, &users_root).await;
    assert_purge_bob_first_feed(&app, secret, &bob_feed_one).await;
    assert_clear_bob_entries(&app, secret).await;
    assert_delete_users(&app, secret, &users_root).await;
}

#[tokio::test]
async fn admin_rejects_malformed_usernames_and_cross_site_deletes() {
    let Ok(tmp) = tempfile::tempdir() else {
        panic!("tempdir should create");
    };
    let users_root = tmp.path().join("users");
    let secret = "admin-sec-test-secret";
    let app = proxy_app(users_root.clone(), secret, "alice");

    // Seed Bob's store so cross-site DELETE proves his directory stays intact.
    let (status, _) = send_req(&app, proxy_request(Method::GET, "/", "bob", secret, None)).await;
    assert_eq!(status, StatusCode::OK);
    assert!(users_root.join("bob").exists());

    for (method, path) in [
        (Method::GET, "/admin/users/bad!name"),
        (Method::GET, "/admin/users/%2e%2e"),
        (Method::GET, "/api/admin/users/bad!name"),
        (Method::DELETE, "/api/admin/users/bad!name"),
        (Method::DELETE, "/api/admin/users/%2e%2e"),
        (Method::DELETE, "/api/admin/users/bad!name/entries"),
    ] {
        let (status, body) = send_req(
            &app,
            proxy_request(method.clone(), path, "alice", secret, None),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "{method} {path} body={body}"
        );
    }

    for path in [
        "/api/admin/users/bob",
        "/api/admin/users/bob/entries",
        "/api/admin/users/bob/feeds/01900000-0000-7000-8000-000000000001",
    ] {
        let Ok(req) = Request::builder()
            .method(Method::DELETE)
            .uri(path)
            .header("remote-user", "alice")
            .header(PROXY_SECRET_HEADER_NAME, secret)
            .header("sec-fetch-site", "cross-site")
            .body(Body::empty())
        else {
            panic!("cross-site request should build");
        };
        let (status, body) = send_req(&app, req).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "DELETE {path} body={body}");
    }
    assert!(users_root.join("bob").exists());
}
