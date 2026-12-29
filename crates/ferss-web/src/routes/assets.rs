//! Embedded static CSS, JavaScript, SVG, and font assets served directly from the compiled binary.

use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE};
use axum::response::IntoResponse;

const STYLE_CSS: &str = include_str!("../../assets/style.css");
const APP_JS: &str = include_str!("../../assets/app.js");
const LOGO_SVG: &str = include_str!("../../assets/logo.svg");
const FAVICON_SVG: &str = include_str!("../../assets/favicon.svg");
const IBM_PLEX_SANS_WOFF2: &[u8] = include_bytes!("../../assets/fonts/ibm-plex-sans-latin.woff2");
const LITERATA_WOFF2: &[u8] = include_bytes!("../../assets/fonts/literata-latin.woff2");
const IBM_PLEX_MONO_400_WOFF2: &[u8] =
    include_bytes!("../../assets/fonts/ibm-plex-mono-latin-400.woff2");
const IBM_PLEX_MONO_600_WOFF2: &[u8] =
    include_bytes!("../../assets/fonts/ibm-plex-mono-latin-600.woff2");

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

fn font_response(bytes: &'static [u8]) -> impl IntoResponse {
    (
        [
            (CONTENT_TYPE, "font/woff2"),
            (CACHE_CONTROL, "public, max-age=31536000, immutable"),
        ],
        bytes,
    )
}

/// Serves the bundled IBM Plex Sans variable font (`GET /assets/fonts/ibm-plex-sans-latin.woff2`).
#[must_use]
pub async fn font_ibm_plex_sans() -> impl IntoResponse {
    font_response(IBM_PLEX_SANS_WOFF2)
}

/// Serves the bundled Literata optical-size variable serif font (`GET /assets/fonts/literata-latin.woff2`).
#[must_use]
pub async fn font_literata() -> impl IntoResponse {
    font_response(LITERATA_WOFF2)
}

/// Serves the bundled IBM Plex Mono 400 font (`GET /assets/fonts/ibm-plex-mono-latin-400.woff2`).
#[must_use]
pub async fn font_ibm_plex_mono_400() -> impl IntoResponse {
    font_response(IBM_PLEX_MONO_400_WOFF2)
}

/// Serves the bundled IBM Plex Mono 600 font (`GET /assets/fonts/ibm-plex-mono-latin-600.woff2`).
#[must_use]
pub async fn font_ibm_plex_mono_600() -> impl IntoResponse {
    font_response(IBM_PLEX_MONO_600_WOFF2)
}
