//! HTTP handlers for login and logout routes.

use std::fmt;
use std::sync::Arc;

use axum::Extension;
use axum::extract::{Form, FromRequest, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Redirect, Response};
use serde::Deserialize;

use crate::WebState;
use crate::auth::{
    AuthMode, CSRF_HEADER_NAME, RequestAuth, clear_session_cookie_header, constant_time_eq,
    extract_session_cookie, json_auth_error, sanitize_next_url, session_cookie_header,
    verify_password,
};
use crate::templates::login;

/// Query parameters accepted by `GET /login`.
#[derive(Debug, Default, Deserialize)]
pub struct LoginQuery {
    /// Post-login destination (validated against open redirects).
    pub next: Option<String>,
}

/// Form payload submitted to `POST /login`.
#[derive(Deserialize)]
pub struct LoginForm {
    /// Submitted plaintext password.
    pub password: String,
    /// Post-login destination (validated against open redirects).
    pub next: Option<String>,
}

impl fmt::Debug for LoginForm {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LoginForm")
            .field("password", &"[redacted]")
            .field("next", &self.next)
            .finish()
    }
}

/// Form payload optionally submitted to `POST /logout`.
#[derive(Debug, Default, Deserialize)]
pub struct LogoutForm {
    /// CSRF token passed as a hidden HTML form field (`_csrf`).
    #[serde(rename = "_csrf")]
    pub csrf: Option<String>,
}

/// Renders the sign-in page (`GET /login`).
pub async fn login_page(
    State(state): State<Arc<WebState>>,
    Extension(auth): Extension<RequestAuth>,
    Query(query): Query<LoginQuery>,
) -> Response {
    let next = sanitize_next_url(query.next.as_deref());
    match &state.config().auth {
        AuthMode::None => Redirect::to(&next).into_response(),
        AuthMode::Password(_) if auth.csrf_token().is_some() => Redirect::to(&next).into_response(),
        AuthMode::Password(_) => Html(login::render(&next, None).into_string()).into_response(),
        AuthMode::TrustedProxy(_) => json_auth_error(
            StatusCode::NOT_FOUND,
            "login is disabled in proxy auth mode",
        ),
    }
}

/// Verifies credentials and issues a session cookie (`POST /login`).
pub async fn login_submit(
    State(state): State<Arc<WebState>>,
    headers: HeaderMap,
    Form(form): Form<LoginForm>,
) -> Response {
    let auth_config = match &state.config().auth {
        AuthMode::Password(cfg) => cfg,
        AuthMode::None => return Redirect::to("/").into_response(),
        AuthMode::TrustedProxy(_) => {
            return json_auth_error(
                StatusCode::NOT_FOUND,
                "login is disabled in proxy auth mode",
            );
        }
    };

    let next = sanitize_next_url(form.next.as_deref());
    // Reject empty submissions immediately with the identical 401 response to avoid wasted
    // Argon2id CPU work (`hash_password` forbids empty passwords, so this reveals no secret).
    if form.password.is_empty() {
        return unauthorized_login_response(&next);
    }

    let expected = auth_config.password_hash.clone();
    let plain = form.password;

    let verified =
        match tokio::task::spawn_blocking(move || verify_password(&plain, &expected)).await {
            Ok(matched) => matched,
            Err(err) => {
                tracing::error!(error = %err, "password verification task failed");
                return json_auth_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "authentication check failed",
                );
            }
        };

    if !verified {
        return unauthorized_login_response(&next);
    }

    let (session_token, _csrf_token) = match state.sessions().create_session() {
        Ok(tokens) => tokens,
        Err(err) => {
            tracing::error!(error = %err, "failed to create session");
            return json_auth_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "failed to create session",
            );
        }
    };

    // Invalidate any previous session cookie to prevent orphaned entries on re-login.
    if let Some(old_token) = extract_session_cookie(&headers) {
        state.sessions().delete_session(old_token);
    }

    let mut response = Redirect::to(&next).into_response();
    match HeaderValue::from_str(&session_cookie_header(&session_token)) {
        Ok(cookie) => {
            response.headers_mut().append(header::SET_COOKIE, cookie);
        }
        Err(err) => {
            tracing::error!(error = %err, "failed to encode session Set-Cookie header");
            return json_auth_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "failed to create session",
            );
        }
    }
    response
}

fn unauthorized_login_response(next: &str) -> Response {
    (
        StatusCode::UNAUTHORIZED,
        Html(login::render(next, Some("Incorrect password. Please try again.")).into_string()),
    )
        .into_response()
}

/// Validates CSRF token, invalidates the session, and clears the session cookie (`POST /logout`).
pub async fn logout(
    State(state): State<Arc<WebState>>,
    Extension(auth): Extension<RequestAuth>,
    req: Request,
) -> Response {
    let Some(expected_csrf) = auth.csrf_token() else {
        return Redirect::to("/login").into_response();
    };

    let session_token = extract_session_cookie(req.headers()).map(str::to_owned);
    let header_csrf = req
        .headers()
        .get(CSRF_HEADER_NAME)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);

    let provided_csrf = match header_csrf {
        Some(token) => Some(token),
        // Missing or malformed form payloads are deliberately treated as an absent CSRF token
        // so the request is rejected with 403 below.
        None => Form::<LogoutForm>::from_request(req, &())
            .await
            .ok()
            .and_then(|Form(form)| form.csrf),
    };

    let valid = provided_csrf
        .as_deref()
        .is_some_and(|provided| constant_time_eq(provided, expected_csrf));
    if !valid {
        return json_auth_error(StatusCode::FORBIDDEN, "invalid or missing CSRF token");
    }

    if let Some(token) = session_token {
        state.sessions().delete_session(&token);
    }

    let mut response = Redirect::to("/login").into_response();
    response
        .headers_mut()
        .append(header::SET_COOKIE, clear_session_cookie_header());
    response
}
