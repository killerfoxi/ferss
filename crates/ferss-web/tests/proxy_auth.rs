//! Integration tests for trusted reverse-proxy auth and isolated per-user stores.

use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{HeaderName, Method, Request, StatusCode, header};
use ferss_core::{PollerConfig, RetentionPolicy, Username};
use ferss_web::{
    AuthMode, DEFAULT_PROXY_USER_HEADER, IpCidr, PROXY_SECRET_HEADER_NAME, ProxyAuthConfig,
    ProxySecret, UserStoreManager, WebConfig, WebState, router, serve,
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

fn proxy_state(
    users_root: std::path::PathBuf,
    secret: Option<&str>,
    trusted_proxies: Option<&[&str]>,
    allowed: Option<&[&str]>,
    admin: Option<&str>,
) -> Arc<WebState> {
    let Ok(manager) = UserStoreManager::new(
        users_root,
        PollerConfig::default(),
        RetentionPolicy::default(),
    ) else {
        panic!("UserStoreManager should initialize");
    };
    let secret = secret.map(|raw| {
        let Ok(parsed) = raw.parse::<ProxySecret>() else {
            panic!("proxy secret should parse");
        };
        parsed
    });
    let trusted_proxies = trusted_proxies.map(|cidrs| {
        cidrs
            .iter()
            .map(|raw| {
                let Ok(parsed) = raw.parse::<IpCidr>() else {
                    panic!("trusted proxy CIDR should parse");
                };
                parsed
            })
            .collect::<Vec<_>>()
    });
    let allowed_users = allowed.map(|names| {
        names
            .iter()
            .map(|name| {
                let Ok(parsed) = Username::parse(name) else {
                    panic!("allowed username should parse");
                };
                parsed
            })
            .collect::<BTreeSet<_>>()
    });
    let admin_user = admin.map(|raw| {
        let Ok(parsed) = Username::parse(raw) else {
            panic!("admin username should parse");
        };
        parsed
    });
    Arc::new(WebState::new_multi_user(
        Arc::new(manager),
        WebConfig {
            session_gap: Duration::from_mins(30),
            page_size: 50,
            auth: AuthMode::TrustedProxy(ProxyAuthConfig {
                user_header: HeaderName::from_static(DEFAULT_PROXY_USER_HEADER),
                secret,
                trusted_proxies,
                allowed_users,
                admin_user,
            }),
        },
    ))
}

fn proxy_app(
    users_root: std::path::PathBuf,
    secret: Option<&str>,
    allowed: Option<&[&str]>,
    admin: Option<&str>,
) -> axum::Router {
    router(proxy_state(users_root, secret, None, allowed, admin))
}

fn with_peer(mut req: Request<Body>, addr: &str) -> Request<Body> {
    let Ok(socket_addr) = addr.parse::<SocketAddr>() else {
        panic!("socket addr should parse");
    };
    req.extensions_mut().insert(ConnectInfo(socket_addr));
    req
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
    user: Option<&str>,
    secret: Option<&str>,
    sec_fetch_site: Option<&str>,
    json_body: Option<Value>,
) -> Request<Body> {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(u) = user {
        builder = builder.header("remote-user", u);
    }
    if let Some(s) = secret {
        builder = builder.header(PROXY_SECRET_HEADER_NAME, s);
    }
    if let Some(sfs) = sec_fetch_site {
        builder = builder.header("sec-fetch-site", sfs);
    }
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

async fn assert_public_assets_and_disabled_login(app: &axum::Router, secret: &str) {
    for asset_path in [
        "/assets/style.css",
        "/assets/app.js",
        "/assets/logo.svg",
        "/assets/favicon.svg",
    ] {
        let (status, _) = send_req(
            app,
            proxy_request(Method::GET, asset_path, None, None, None, None),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "expected public asset {asset_path}");
    }

    for (method, path) in [(Method::GET, "/login"), (Method::POST, "/logout")] {
        let (status, _) = send_req(
            app,
            proxy_request(method, path, Some("alice"), Some(secret), None, None),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "expected 404 for {path}");
    }
}

async fn assert_proxy_auth_rejections(app: &axum::Router, secret: &str) {
    let (status, _) = send_req(
        app,
        proxy_request(Method::GET, "/", Some("alice"), None, None, None),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, body) = send_req(
        app,
        proxy_request(
            Method::GET,
            "/api/settings",
            Some("alice"),
            Some("wrong-secret"),
            None,
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(parse_json(&body)["error"].is_string());

    let (status, _) = send_req(
        app,
        proxy_request(Method::GET, "/", None, Some(secret), None, None),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    for bad_user in ["../etc", "-bad"] {
        let (status, _) = send_req(
            app,
            proxy_request(Method::GET, "/", Some(bad_user), Some(secret), None, None),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "user={bad_user}");
    }

    let (status, _) = send_req(
        app,
        proxy_request(Method::GET, "/", Some("mallory"), Some(secret), None, None),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn proxy_auth_enforces_secret_username_allowlist_and_sec_fetch_site() {
    let Ok(tmp) = tempfile::tempdir() else {
        panic!("tempdir should create");
    };
    let secret = "shared-proxy-secret";
    let app = proxy_app(
        tmp.path().join("users"),
        Some(secret),
        Some(&["alice", "bob"]),
        Some("alice"),
    );

    assert_public_assets_and_disabled_login(&app, secret).await;
    assert_proxy_auth_rejections(&app, secret).await;

    // Cross-site state-changing requests return 403 across mutating methods and casing.
    for method in [Method::POST, Method::PATCH, Method::PUT, Method::DELETE] {
        let (status, body) = send_req(
            &app,
            proxy_request(
                method.clone(),
                "/api/folders",
                Some("alice"),
                Some(secret),
                Some("Cross-Site"),
                Some(json!({ "name": "Blocked" })),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "method={method}");
        assert!(body.contains("cross-site"));
    }

    // Duplicate Remote-User header is rejected to prevent header smuggling.
    let Ok(dup_user_req) = Request::builder()
        .method(Method::GET)
        .uri("/")
        .header("remote-user", "alice")
        .header("remote-user", "bob")
        .header(PROXY_SECRET_HEADER_NAME, secret)
        .body(Body::empty())
    else {
        panic!("duplicate user request should build");
    };
    let (status, _) = send_req(&app, dup_user_req).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Duplicate X-Ferss-Proxy-Secret header is rejected even when the first value matches.
    let Ok(dup_secret_req) = Request::builder()
        .method(Method::GET)
        .uri("/")
        .header("remote-user", "alice")
        .header(PROXY_SECRET_HEADER_NAME, secret)
        .header(PROXY_SECRET_HEADER_NAME, "wrong")
        .body(Body::empty())
    else {
        panic!("duplicate secret request should build");
    };
    let (status, _) = send_req(&app, dup_secret_req).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Non-UTF-8 Remote-User header returns 400 Bad Request.
    let Ok(non_utf8_user) = axum::http::HeaderValue::from_bytes(b"\xff\xfe") else {
        panic!("non-UTF-8 header value should build");
    };
    let Ok(non_utf8_req) = Request::builder()
        .method(Method::GET)
        .uri("/")
        .header("remote-user", non_utf8_user)
        .header(PROXY_SECRET_HEADER_NAME, secret)
        .body(Body::empty())
    else {
        panic!("non-UTF-8 user request should build");
    };
    let (status, _) = send_req(&app, non_utf8_req).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Same-origin state-changing request returns 201.
    let (status, body) = send_req(
        &app,
        proxy_request(
            Method::POST,
            "/api/folders",
            Some("alice"),
            Some(secret),
            Some("same-origin"),
            Some(json!({ "name": "Allowed" })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert!(body.contains("Allowed"));
}

async fn seed_user_folder_and_feed(
    app: &axum::Router,
    user: &str,
    secret: &str,
    folder_name: &str,
    feed_url: &str,
) {
    let (status, folder_body) = send_req(
        app,
        proxy_request(
            Method::POST,
            "/api/folders",
            Some(user),
            Some(secret),
            Some("same-origin"),
            Some(json!({ "name": folder_name })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let folder_id = parse_json(&folder_body)["folder"]["id"]
        .as_str()
        .unwrap_or("")
        .to_owned();

    let (status, sub_body) = send_req(
        app,
        proxy_request(
            Method::POST,
            "/api/feeds",
            Some(user),
            Some(secret),
            Some("same-origin"),
            Some(json!({
                "url": feed_url,
                "folder_id": folder_id,
                "fetch_full_text": false
            })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(parse_json(&sub_body)["entries_added"], 1);
}

async fn start_isolation_mock_server() -> MockServer {
    MockServer::start(|path| match path {
        "/alice.xml" => (
            "200 OK",
            "application/rss+xml",
            r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0"><channel><title>Alice Feed</title><link>http://example.com/</link>
<item><guid>a1</guid><title>Alice Secret Article</title><description>Unique token alicequark</description></item>
</channel></rss>"#
                .to_owned(),
        ),
        "/bob.xml" => (
            "200 OK",
            "application/rss+xml",
            r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0"><channel><title>Bob Feed</title><link>http://example.com/</link>
<item><guid>b1</guid><title>Bob Secret Article</title><description>Unique token bobgluon</description></item>
</channel></rss>"#
                .to_owned(),
        ),
        _ => ("404 Not Found", "text/plain", "not found".to_owned()),
    })
    .await
}

async fn assert_bob_isolated_empty(app: &axum::Router, secret: &str) {
    let (status, bob_home) = send_req(
        app,
        proxy_request(Method::GET, "/", Some("bob"), Some(secret), None, None),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(bob_home.contains("Your reader is empty"));
    assert!(!bob_home.contains("AliceFolder"));
    assert!(!bob_home.contains("Alice Feed"));
    assert!(bob_home.contains("class=\"user-pill\""));
    assert!(bob_home.contains(">bob</span>"));

    let (status, bob_stream) = send_req(
        app,
        proxy_request(
            Method::GET,
            "/stream/all?filter=all",
            Some("bob"),
            Some(secret),
            None,
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(!bob_stream.contains("Alice Secret Article"));

    let (status, bob_search) = send_req(
        app,
        proxy_request(
            Method::GET,
            "/search?q=alicequark",
            Some("bob"),
            Some(secret),
            None,
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(!bob_search.contains("Alice Secret Article"));
}

#[tokio::test]
async fn proxy_users_have_completely_isolated_stores_and_user_pill() {
    let server = start_isolation_mock_server().await;
    let Ok(tmp) = tempfile::tempdir() else {
        panic!("tempdir should create");
    };
    let secret = "proxy-iso-secret";
    let app = proxy_app(tmp.path().join("users"), Some(secret), None, None);

    seed_user_folder_and_feed(
        &app,
        "Alice",
        secret,
        "AliceFolder",
        &format!("{}/alice.xml", server.base_url),
    )
    .await;
    assert_bob_isolated_empty(&app, secret).await;

    seed_user_folder_and_feed(
        &app,
        "bob",
        secret,
        "BobFolder",
        &format!("{}/bob.xml", server.base_url),
    )
    .await;

    let (status, alice_home) = send_req(
        &app,
        proxy_request(Method::GET, "/", Some("alice"), Some(secret), None, None),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(alice_home.contains("AliceFolder"));
    assert!(alice_home.contains("Alice Feed"));
    assert!(!alice_home.contains("BobFolder"));
    assert!(!alice_home.contains("Bob Feed"));
    assert!(alice_home.contains("class=\"user-pill\""));
    assert!(alice_home.contains(">alice</span>"));

    let (status, alice_search_bob) = send_req(
        &app,
        proxy_request(
            Method::GET,
            "/search?q=bobgluon",
            Some("alice"),
            Some(secret),
            None,
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(!alice_search_bob.contains("Bob Secret Article"));

    let (status, alice_search_self) = send_req(
        &app,
        proxy_request(
            Method::GET,
            "/search?q=alicequark",
            Some("alice"),
            Some(secret),
            None,
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(alice_search_self.contains("Alice Secret Article"));
}

#[tokio::test]
async fn trusted_proxies_enforces_peer_ip_without_secret_and_supports_v4_mapped_v6() {
    let Ok(tmp) = tempfile::tempdir() else {
        panic!("tempdir should create");
    };
    let app = router(proxy_state(
        tmp.path().join("users"),
        None,
        Some(&["10.0.0.2/32"]),
        None,
        None,
    ));

    // Trusted IPv4 peer succeeds without any shared secret header.
    let (status, _) = send_req(
        &app,
        with_peer(
            proxy_request(Method::GET, "/", Some("alice"), None, None, None),
            "10.0.0.2:41234",
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Dual-stack IPv4-mapped IPv6 peer matches the IPv4 rule.
    let (status, _) = send_req(
        &app,
        with_peer(
            proxy_request(Method::GET, "/", Some("alice"), None, None, None),
            "[::ffff:10.0.0.2]:41235",
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Untrusted peer gets 403 HTML for pages and 403 JSON for API routes.
    let (status, body) = send_req(
        &app,
        with_peer(
            proxy_request(Method::GET, "/", Some("alice"), None, None, None),
            "10.0.0.99:41236",
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(body.contains("trusted proxy"));
    assert!(body.contains("/assets/style.css"));

    let (status, body) = send_req(
        &app,
        with_peer(
            proxy_request(
                Method::GET,
                "/api/settings",
                Some("alice"),
                None,
                None,
                None,
            ),
            "10.0.0.99:41237",
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(
        parse_json(&body)["error"]
            .as_str()
            .is_some_and(|msg| msg.contains("trusted proxy"))
    );

    // Missing ConnectInfo fails closed with 403.
    let (status, _) = send_req(
        &app,
        proxy_request(Method::GET, "/", Some("alice"), None, None, None),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn trusted_proxies_combines_with_shared_secret() {
    let Ok(tmp) = tempfile::tempdir() else {
        panic!("tempdir should create");
    };
    let secret = "layered-secret";
    let app = router(proxy_state(
        tmp.path().join("users"),
        Some(secret),
        Some(&["10.0.0.0/24"]),
        None,
        None,
    ));

    // Untrusted peer fails with 403 even when the secret matches.
    let (status, _) = send_req(
        &app,
        with_peer(
            proxy_request(Method::GET, "/", Some("alice"), Some(secret), None, None),
            "192.168.1.10:50000",
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Trusted peer with wrong secret fails with 401.
    let (status, _) = send_req(
        &app,
        with_peer(
            proxy_request(Method::GET, "/", Some("alice"), Some("wrong"), None, None),
            "10.0.0.42:50001",
        ),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Trusted peer with valid secret succeeds with 200.
    let (status, _) = send_req(
        &app,
        with_peer(
            proxy_request(Method::GET, "/", Some("alice"), Some(secret), None, None),
            "10.0.0.42:50002",
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn serve_populates_connect_info_for_trusted_proxies() {
    let Ok(tmp) = tempfile::tempdir() else {
        panic!("tempdir should create");
    };
    let state = proxy_state(
        tmp.path().join("users"),
        None,
        Some(&["127.0.0.1/32"]),
        None,
        None,
    );
    let Ok(listener) = TcpListener::bind("127.0.0.1:0").await else {
        panic!("listener should bind");
    };
    let Ok(addr) = listener.local_addr() else {
        panic!("local_addr should succeed");
    };
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let server_task = tokio::spawn(serve(listener, state, shutdown_rx));

    let Ok(mut stream) = tokio::net::TcpStream::connect(addr).await else {
        panic!("TCP connect should succeed");
    };
    let raw_req = format!(
        "GET /api/settings HTTP/1.1\r\nHost: {addr}\r\nRemote-User: alice\r\nConnection: close\r\n\r\n"
    );
    if let Err(err) = stream.write_all(raw_req.as_bytes()).await {
        panic!("write request failed: {err}");
    }
    let mut raw_resp = String::new();
    if let Err(err) = stream.read_to_string(&mut raw_resp).await {
        panic!("read response failed: {err}");
    }
    assert!(
        raw_resp.starts_with("HTTP/1.1 200 OK"),
        "expected 200 OK from real TCP peer 127.0.0.1, got: {raw_resp}"
    );

    let _ = shutdown_tx.send(true);
    let Ok(Ok(())) = server_task.await else {
        panic!("server task should shut down cleanly");
    };
}

#[tokio::test]
async fn proxy_users_share_fetch_cache_while_staying_isolated() {
    let feed_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let hits_clone = Arc::clone(&feed_hits);
    let server = MockServer::start(move |path| match path {
        "/shared.xml" => {
            hits_clone.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            (
                "200 OK",
                "application/rss+xml",
                r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0"><channel><title>Shared Multi-User Feed</title><link>http://example.com/</link>
<item><guid>u1</guid><title>Shared Entry</title><description>Same feed body</description></item>
</channel></rss>"#
                    .to_owned(),
            )
        }
        _ => ("404 Not Found", "text/plain", "not found".to_owned()),
    })
    .await;

    let Ok(tmp) = tempfile::tempdir() else {
        panic!("tempdir should create");
    };
    let secret = "shared-cache-secret";
    let app = proxy_app(tmp.path().join("users"), Some(secret), None, None);
    let feed_url = format!("{}/shared.xml", server.base_url);

    seed_user_folder_and_feed(&app, "alice", secret, "AliceOnly", &feed_url).await;
    seed_user_folder_and_feed(&app, "bob", secret, "BobOnly", &feed_url).await;

    assert_eq!(
        feed_hits.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "upstream feed should only be fetched once across users"
    );

    let (status, alice_home) = send_req(
        &app,
        proxy_request(Method::GET, "/", Some("alice"), Some(secret), None, None),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(alice_home.contains("AliceOnly"));
    assert!(!alice_home.contains("BobOnly"));

    let (status, bob_home) = send_req(
        &app,
        proxy_request(Method::GET, "/", Some("bob"), Some(secret), None, None),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(bob_home.contains("BobOnly"));
    assert!(!bob_home.contains("AliceOnly"));
}
