//! Integration tests for optional single-user authentication, session cookies, and CSRF checks.

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use ferss_core::{
    FeedHttpClient, FeedHttpClientConfig, PollerConfig, ReaderService, RetentionPolicy, Store,
};
use ferss_web::{AuthConfig, AuthMode, WebConfig, WebState, hash_password, router};
use http_body_util::BodyExt;
use serde_json::json;
use tower::ServiceExt;

async fn authed_app(password: &str) -> axum::Router {
    let Ok(store) = Store::open_in_memory().await else {
        panic!("in-memory store should open");
    };
    let Ok(client) = FeedHttpClient::new(FeedHttpClientConfig {
        timeout: Duration::from_secs(5),
        max_body_bytes: 1024 * 1024,
        ..FeedHttpClientConfig::default()
    }) else {
        panic!("HTTP client should build");
    };
    let service = Arc::new(ReaderService::new(
        Arc::new(store),
        client,
        PollerConfig::default(),
        RetentionPolicy::default(),
    ));
    let Ok(password_hash) = hash_password(password) else {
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
    router(state)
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

fn extract_cookie_pair(headers: &axum::http::HeaderMap) -> String {
    let Some(set_cookie) = headers
        .get(header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
    else {
        panic!("expected Set-Cookie header");
    };
    set_cookie
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_owned()
}

fn extract_csrf_meta(html: &str) -> String {
    let marker = r#"<meta name="csrf-token" content=""#;
    let Some(start) = html.find(marker) else {
        panic!("expected csrf-token meta tag in HTML");
    };
    let rest = &html[start + marker.len()..];
    let Some(end) = rest.find('"') else {
        panic!("expected closing quote on csrf-token meta tag");
    };
    rest[..end].to_owned()
}

fn form_request(uri: &str, body: &str, cookie: Option<&str>) -> Request<Body> {
    let builder = Request::builder()
        .method(Method::POST)
        .uri(uri)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
    let builder = match cookie {
        Some(value) => builder.header(header::COOKIE, value),
        None => builder,
    };
    let Ok(req) = builder.body(Body::from(body.to_owned())) else {
        panic!("form request should build");
    };
    req
}

#[tokio::test]
async fn unauthenticated_requests_are_protected_and_assets_are_public() {
    let app = authed_app("s3cret-pass").await;

    let Ok(home_req) = Request::builder().uri("/").body(Body::empty()) else {
        panic!("request should build");
    };
    let (status, headers, _) = send_req(&app, home_req).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let location = headers
        .get(header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    assert!(
        location.starts_with("/login"),
        "expected redirect to /login, got {location}"
    );

    let Ok(api_req) = Request::builder()
        .method(Method::POST)
        .uri("/api/folders")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(json!({ "name": "Tech" }).to_string()))
    else {
        panic!("request should build");
    };
    let (status, _, body) = send_req(&app, api_req).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(body.contains("authentication required"));

    for asset_path in [
        "/assets/style.css",
        "/assets/app.js",
        "/assets/logo.svg",
        "/assets/favicon.svg",
    ] {
        let Ok(asset_req) = Request::builder().uri(asset_path).body(Body::empty()) else {
            panic!("request should build");
        };
        let (status, _, _) = send_req(&app, asset_req).await;
        assert_eq!(status, StatusCode::OK, "expected public asset {asset_path}");
    }

    for font_path in [
        "/assets/fonts/ibm-plex-sans-latin.woff2",
        "/assets/fonts/literata-latin.woff2",
        "/assets/fonts/ibm-plex-mono-latin-400.woff2",
        "/assets/fonts/ibm-plex-mono-latin-600.woff2",
    ] {
        let Ok(font_req) = Request::builder().uri(font_path).body(Body::empty()) else {
            panic!("request should build");
        };
        let Ok(resp) = app.clone().oneshot(font_req).await;
        assert_eq!(
            resp.status(),
            StatusCode::OK,
            "expected public font {font_path}"
        );
        let ct = resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        assert_eq!(ct, "font/woff2", "unexpected Content-Type for {font_path}");
        let Ok(bytes) = resp.into_body().collect().await else {
            panic!("font body should collect");
        };
        assert!(
            bytes.to_bytes().starts_with(b"wOF2"),
            "font {font_path} missing wOF2 signature"
        );
    }

    let Ok(login_req) = Request::builder().uri("/login").body(Body::empty()) else {
        panic!("request should build");
    };
    let (status, _, login_html) = send_req(&app, login_req).await;
    assert_eq!(status, StatusCode::OK);
    assert!(login_html.contains("href=\"/assets/favicon.svg\""));
    assert!(login_html.contains("src=\"/assets/logo.svg\""));
}

#[tokio::test]
async fn login_csrf_api_and_logout_flow() {
    let app = authed_app("hunter42").await;

    // Wrong password returns 401 with error banner.
    let (status, headers, body) =
        send_req(&app, form_request("/login", "password=nope&next=/", None)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(headers.get(header::SET_COOKIE).is_none());
    assert!(body.contains("Incorrect password"));

    // Valid password issues HttpOnly SameSite=Lax session cookie and redirects.
    let (status, headers, _) = send_req(
        &app,
        form_request("/login", "password=hunter42&next=/stream/all", None),
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(
        headers.get(header::LOCATION).and_then(|v| v.to_str().ok()),
        Some("/stream/all")
    );
    let set_cookie = headers
        .get(header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    assert!(set_cookie.starts_with("ferss_session="));
    assert!(set_cookie.contains("HttpOnly"));
    assert!(set_cookie.contains("SameSite=Lax"));
    let cookie = extract_cookie_pair(&headers);

    // Authenticated home renders CSRF meta tag and Sign out button.
    let Ok(home_req) = Request::builder()
        .uri("/")
        .header(header::COOKIE, &cookie)
        .body(Body::empty())
    else {
        panic!("request should build");
    };
    let (status, _, html) = send_req(&app, home_req).await;
    assert_eq!(status, StatusCode::OK);
    assert!(html.contains(r#"<meta name="csrf-token""#));
    assert!(html.contains("Sign out"));
    let csrf_token = extract_csrf_meta(&html);
    assert_eq!(csrf_token.len(), 64);

    // Mutating API without X-CSRF-Token returns 403.
    let Ok(no_csrf_req) = Request::builder()
        .method(Method::POST)
        .uri("/api/folders")
        .header(header::COOKIE, &cookie)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(json!({ "name": "Tech" }).to_string()))
    else {
        panic!("request should build");
    };
    let (status, _, _) = send_req(&app, no_csrf_req).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Mutating API with valid X-CSRF-Token returns 201.
    let Ok(with_csrf_req) = Request::builder()
        .method(Method::POST)
        .uri("/api/folders")
        .header(header::COOKIE, &cookie)
        .header("x-csrf-token", &csrf_token)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(json!({ "name": "Tech" }).to_string()))
    else {
        panic!("request should build");
    };
    let (status, _, body) = send_req(&app, with_csrf_req).await;
    assert_eq!(status, StatusCode::CREATED);
    assert!(body.contains("Tech"));

    // Logout without valid CSRF returns 403.
    let (status, _, _) =
        send_req(&app, form_request("/logout", "_csrf=wrong", Some(&cookie))).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Logout with valid form _csrf invalidates session and expires cookie.
    let (status, headers, _) = send_req(
        &app,
        form_request("/logout", &format!("_csrf={csrf_token}"), Some(&cookie)),
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(
        headers.get(header::LOCATION).and_then(|v| v.to_str().ok()),
        Some("/login")
    );
    let cleared = headers
        .get(header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    assert!(cleared.contains("Max-Age=0"));

    // Subsequent GET / with the invalidated cookie redirects back to /login.
    let Ok(after_logout_req) = Request::builder()
        .uri("/")
        .header(header::COOKIE, &cookie)
        .body(Body::empty())
    else {
        panic!("request should build");
    };
    let (status, headers, _) = send_req(&app, after_logout_req).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let location = headers
        .get(header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    assert!(location.starts_with("/login"));
}

#[tokio::test]
async fn open_redirect_next_parameter_is_sanitized_to_root() {
    let app = authed_app("secret").await;

    let (status, headers, _) = send_req(
        &app,
        form_request(
            "/login",
            "password=secret&next=https%3A%2F%2Fevil.example",
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(
        headers.get(header::LOCATION).and_then(|v| v.to_str().ok()),
        Some("/")
    );

    let (status, headers, _) = send_req(
        &app,
        form_request("/login", "password=secret&next=%2F%2Fevil.example", None),
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(
        headers.get(header::LOCATION).and_then(|v| v.to_str().ok()),
        Some("/")
    );

    let (status, headers, _) = send_req(
        &app,
        form_request("/login", "password=secret&next=%2F%09%2Fevil.example", None),
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(
        headers.get(header::LOCATION).and_then(|v| v.to_str().ok()),
        Some("/")
    );

    let (status, headers, _) = send_req(
        &app,
        form_request("/login", "password=secret&next=%2Fcaf%C3%A9", None),
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(
        headers.get(header::LOCATION).and_then(|v| v.to_str().ok()),
        Some("/")
    );
}

#[tokio::test]
async fn empty_password_is_rejected_with_same_unauthorized_response() {
    let app = authed_app("secret").await;
    let (status, headers, body) =
        send_req(&app, form_request("/login", "password=&next=/", None)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(headers.get(header::SET_COOKIE).is_none());
    assert!(body.contains("Incorrect password. Please try again."));
}

#[tokio::test]
async fn logout_accepts_csrf_header_without_form_body() {
    let app = authed_app("secret").await;
    let (_, login_headers, _) =
        send_req(&app, form_request("/login", "password=secret&next=/", None)).await;
    let cookie = extract_cookie_pair(&login_headers);

    let Ok(home_req) = Request::builder()
        .uri("/")
        .header(header::COOKIE, &cookie)
        .body(Body::empty())
    else {
        panic!("request should build");
    };
    let (_, _, html) = send_req(&app, home_req).await;
    let csrf_token = extract_csrf_meta(&html);

    let Ok(logout_req) = Request::builder()
        .method(Method::POST)
        .uri("/logout")
        .header(header::COOKIE, &cookie)
        .header("x-csrf-token", &csrf_token)
        .body(Body::empty())
    else {
        panic!("logout request should build");
    };
    let (status, headers, _) = send_req(&app, logout_req).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(
        headers.get(header::LOCATION).and_then(|v| v.to_str().ok()),
        Some("/login")
    );
}

#[tokio::test]
async fn async_subscribe_endpoint_requires_csrf_token() {
    let app = authed_app("secret").await;
    let (_, login_headers, _) =
        send_req(&app, form_request("/login", "password=secret&next=/", None)).await;
    let cookie = extract_cookie_pair(&login_headers);

    let Ok(home_req) = Request::builder()
        .uri("/")
        .header(header::COOKIE, &cookie)
        .body(Body::empty())
    else {
        panic!("request should build");
    };
    let (_, _, html) = send_req(&app, home_req).await;
    let csrf_token = extract_csrf_meta(&html);

    let Ok(sub_no_csrf) = Request::builder()
        .method(Method::POST)
        .uri("/api/feeds/subscribe")
        .header(header::COOKIE, &cookie)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({ "url": "https://example.com/feed.xml" }).to_string(),
        ))
    else {
        panic!("request should build");
    };
    let (status, _, _) = send_req(&app, sub_no_csrf).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let Ok(sub_with_csrf_invalid) = Request::builder()
        .method(Method::POST)
        .uri("/api/feeds/subscribe")
        .header(header::COOKIE, &cookie)
        .header("x-csrf-token", &csrf_token)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({ "url": "javascript:alert(1)" }).to_string(),
        ))
    else {
        panic!("request should build");
    };
    let (status, _, _) = send_req(&app, sub_with_csrf_invalid).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}
