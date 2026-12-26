//! Embedded static CSS, JavaScript, and SVG assets served directly from the compiled binary.

use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE};
use axum::response::IntoResponse;

const STYLE_CSS: &str = include_str!("../../assets/style.css");
const APP_JS: &str = include_str!("../../assets/app.js");
const LOGO_SVG: &str = include_str!("../../assets/logo.svg");
const FAVICON_SVG: &str = include_str!("../../assets/favicon.svg");

/// Serves the embedded stylesheet (`GET /assets/style.css`).
#[must_use]
pub async fn stylesheet() -> impl IntoResponse {
    (
        [
            (CONTENT_TYPE, "text/css; charset=utf-8"),
            (CACHE_CONTROL, "no-cache"),
        ],
        STYLE_CSS,
    )
}

/// Serves the embedded frontend script (`GET /assets/app.js`).
#[must_use]
pub async fn script() -> impl IntoResponse {
    (
        [
            (CONTENT_TYPE, "text/javascript; charset=utf-8"),
            (CACHE_CONTROL, "no-cache"),
        ],
        APP_JS,
    )
}

/// Serves the embedded brand logo SVG (`GET /assets/logo.svg`).
#[must_use]
pub async fn logo() -> impl IntoResponse {
    (
        [
            (CONTENT_TYPE, "image/svg+xml; charset=utf-8"),
            (CACHE_CONTROL, "no-cache"),
        ],
        LOGO_SVG,
    )
}

/// Serves the embedded favicon SVG (`GET /assets/favicon.svg`).
#[must_use]
pub async fn favicon() -> impl IntoResponse {
    (
        [
            (CONTENT_TYPE, "image/svg+xml; charset=utf-8"),
            (CACHE_CONTROL, "no-cache"),
        ],
        FAVICON_SVG,
    )
}
