//! Strict allowlist HTML sanitization, tracking-pixel stripping, and plain-text extraction.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use ammonia::{Builder, UrlRelative};
use scraper::{ElementRef, Html, Node};
use url::Url;

use crate::domain::{ArticleUrl, SanitizedHtml};

const ALLOWED_TAGS: &[&str] = &[
    "p",
    "a",
    "img",
    "pre",
    "code",
    "blockquote",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "ul",
    "ol",
    "li",
    "table",
    "thead",
    "tbody",
    "tr",
    "th",
    "td",
    "figure",
    "figcaption",
    "audio",
    "video",
    "source",
    "em",
    "strong",
    "b",
    "i",
    "u",
    "del",
    "s",
    "sub",
    "sup",
    "hr",
    "br",
    "div",
    "span",
    "dl",
    "dt",
    "dd",
    "details",
    "summary",
    "abbr",
    "cite",
    "mark",
];

const CLEAN_CONTENT_TAGS: &[&str] = &[
    "script", "style", "form", "input", "object", "embed", "iframe", "noscript", "svg", "math",
];

const ALLOWED_SCHEMES: &[&str] = &["http", "https", "mailto"];

const BLOCK_TAGS: &[&str] = &[
    "p",
    "div",
    "br",
    "hr",
    "li",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "blockquote",
    "pre",
    "tr",
    "td",
    "th",
    "dt",
    "dd",
    "figure",
    "figcaption",
    "summary",
];

const TRACKING_HOST_SUFFIXES: &[&str] = &[
    "doubleclick.net",
    "stats.wp.com",
    "google-analytics.com",
    "mc.yandex.ru",
    "pixel.wp.com",
    "scorecardresearch.com",
];

struct SanitizerConfig {
    tags: HashSet<&'static str>,
    clean_content_tags: HashSet<&'static str>,
    tag_attributes: HashMap<&'static str, HashSet<&'static str>>,
    url_schemes: HashSet<&'static str>,
    pass_through_builder: Builder<'static>,
}

fn base_sanitizer_builder(
    tags: HashSet<&'static str>,
    clean_content_tags: HashSet<&'static str>,
    tag_attributes: HashMap<&'static str, HashSet<&'static str>>,
    url_schemes: HashSet<&'static str>,
) -> Builder<'static> {
    let mut builder = Builder::new();
    builder
        .tags(tags)
        .clean_content_tags(clean_content_tags)
        .tag_attributes(tag_attributes)
        .url_schemes(url_schemes)
        .link_rel(Some("noopener noreferrer"))
        .set_tag_attribute_value("a", "target", "_blank")
        .set_tag_attribute_value("img", "loading", "lazy")
        .set_tag_attribute_value("img", "referrerpolicy", "no-referrer");
    builder
}

static SANITIZER_CONFIG: LazyLock<SanitizerConfig> = LazyLock::new(|| {
    let tags: HashSet<&'static str> = ALLOWED_TAGS.iter().copied().collect();
    let clean_content_tags: HashSet<&'static str> = CLEAN_CONTENT_TAGS.iter().copied().collect();
    let tag_attributes = allowed_tag_attributes();
    let url_schemes: HashSet<&'static str> = ALLOWED_SCHEMES.iter().copied().collect();

    let mut pass_through_builder = base_sanitizer_builder(
        tags.clone(),
        clean_content_tags.clone(),
        tag_attributes.clone(),
        url_schemes.clone(),
    );
    pass_through_builder.url_relative(UrlRelative::PassThrough);

    SanitizerConfig {
        tags,
        clean_content_tags,
        tag_attributes,
        url_schemes,
        pass_through_builder,
    }
});

/// Sanitizes untrusted feed or extracted article HTML using a strict allowlist.
///
/// Strips executable and active elements (`<script>`, `<style>`, `<form>`, `<input>`,
/// `<object>`, `<embed>`, `<iframe>`), event handlers (`on*`), unsafe URL schemes
/// (`javascript:`, `vbscript:`, `data:`), and tracking pixels. When `base_url` is provided,
/// relative `href` and `src` values are resolved against it.
///
/// Enforces `target="_blank"` and `rel="noopener noreferrer"` on `<a>`, and
/// `loading="lazy"` and `referrerpolicy="no-referrer"` on `<img>`.
#[must_use]
pub fn sanitize_html(raw_html: &str, base_url: Option<&ArticleUrl>) -> SanitizedHtml {
    let config = &*SANITIZER_CONFIG;
    let cleaned = base_url.map_or_else(
        || config.pass_through_builder.clean(raw_html).to_string(),
        |base| {
            let mut builder = base_sanitizer_builder(
                config.tags.clone(),
                config.clean_content_tags.clone(),
                config.tag_attributes.clone(),
                config.url_schemes.clone(),
            );
            builder.url_relative(UrlRelative::RewriteWithBase(base.as_url().clone()));
            builder.clean(raw_html).to_string()
        },
    );

    let without_trackers = strip_tracking_pixels(&cleaned);
    SanitizedHtml::from_sanitized(without_trackers)
}

fn allowed_tag_attributes() -> HashMap<&'static str, HashSet<&'static str>> {
    let entries: &[(&'static str, &[&'static str])] = &[
        ("a", &["href", "title"]),
        ("img", &["src", "alt", "title", "width", "height"]),
        ("audio", &["src", "controls", "preload", "loop", "muted"]),
        (
            "video",
            &["src", "controls", "preload", "poster", "width", "height"],
        ),
        ("source", &["src", "type"]),
        ("ol", &["start", "reversed", "type"]),
        ("th", &["colspan", "rowspan", "scope"]),
        ("td", &["colspan", "rowspan"]),
        ("abbr", &["title"]),
        ("blockquote", &["cite"]),
        ("del", &["cite"]),
        ("code", &["class"]),
        ("pre", &["class"]),
        ("details", &["open"]),
    ];

    entries
        .iter()
        .map(|&(tag, attrs)| (tag, attrs.iter().copied().collect()))
        .collect()
}

fn strip_tracking_pixels(html: &str) -> String {
    if !html.contains("<img") {
        return html.to_owned();
    }

    let mut fragment = Html::parse_fragment(html);
    let ids_to_remove: Vec<_> = fragment
        .tree
        .nodes()
        .filter_map(|node| {
            let elem = ElementRef::wrap(node)?;
            (elem.value().name().eq_ignore_ascii_case("img") && is_tracking_pixel(elem))
                .then_some(node.id())
        })
        .collect();

    if ids_to_remove.is_empty() {
        return html.to_owned();
    }

    for id in ids_to_remove {
        if let Some(mut node) = fragment.tree.get_mut(id) {
            node.detach();
        }
    }

    fragment.root_element().inner_html()
}

fn is_tracking_pixel(elem: ElementRef<'_>) -> bool {
    let value = elem.value();
    let Some(src) = value.attr("src").map(str::trim).filter(|s| !s.is_empty()) else {
        return true;
    };

    let width = value.attr("width").and_then(parse_pixel_dim);
    let height = value.attr("height").and_then(parse_pixel_dim);

    let is_tiny = matches!((width, height), (Some(0), _) | (_, Some(0)))
        || matches!((width, height), (Some(w), Some(h)) if w <= 1 && h <= 1);

    is_tiny || is_tracking_url(src)
}

fn parse_pixel_dim(raw: &str) -> Option<u32> {
    let trimmed = raw.trim();
    let digits = trimmed
        .strip_suffix("px")
        .or_else(|| trimmed.strip_suffix("PX"))
        .unwrap_or(trimmed)
        .trim();
    // Non-integer values (e.g. "auto", "100%") are not pixel dimensions.
    digits.parse::<u32>().ok()
}

fn host_matches(host: &str, domain: &str) -> bool {
    host == domain
        || host
            .strip_suffix(domain)
            .is_some_and(|prefix| prefix.ends_with('.'))
}

fn is_tracking_url(src: &str) -> bool {
    // Non-absolute URLs without known tracking paths are allowed through.
    let Ok(url) = Url::parse(src) else {
        return false;
    };

    let Some(host) = url.host_str() else {
        return false;
    };
    let host_lower = host.to_ascii_lowercase();

    if host_lower.starts_with("pixel.") {
        return true;
    }

    if TRACKING_HOST_SUFFIXES
        .iter()
        .any(|suffix| host_matches(&host_lower, suffix))
    {
        return true;
    }

    host_matches(&host_lower, "feedburner.com")
        && (url.path().contains("/~r/") || url.path().contains("/~ff/"))
}

/// Extracts clean, whitespace-normalized plain text from [`SanitizedHtml`].
///
/// Inserts space boundaries around block-level HTML elements so adjacent paragraphs
/// and list items never run together in Tantivy full-text search or list-view snippets.
#[must_use]
pub fn extract_plain_text(html: &SanitizedHtml) -> String {
    let fragment = Html::parse_fragment(html.as_str());
    let mut raw = String::with_capacity(html.as_str().len().min(4096));
    collect_text_with_breaks(fragment.root_element(), &mut raw);
    normalize_whitespace(&raw)
}

fn collect_text_with_breaks(elem: ElementRef<'_>, out: &mut String) {
    for child in elem.children() {
        match child.value() {
            Node::Text(text) => out.push_str(text),
            Node::Element(el) => {
                let is_block = BLOCK_TAGS
                    .iter()
                    .any(|&tag| el.name().eq_ignore_ascii_case(tag));
                if is_block && !out.ends_with(' ') {
                    out.push(' ');
                }
                if let Some(child_elem) = ElementRef::wrap(child) {
                    collect_text_with_breaks(child_elem, out);
                }
                if is_block && !out.ends_with(' ') {
                    out.push(' ');
                }
            }
            _ => {}
        }
    }
}

pub fn normalize_whitespace(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for word in input.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_strips_scripts_styles_forms_and_unsafe_urls() {
        let raw = r#"
            <p onclick="evil()">Hello <script>alert(1)</script><style>body { color: red }</style>
            <form action="/steal"><input name="pw"></form>
            <iframe src="https://evil.example"></iframe>
            <a href="javascript:alert(2)">Bad</a>
            <a href="vbscript:msgbox(1)">Bad2</a>
            <a href="data:text/html,<script>1</script>">Bad3</a>
            <a href="https://example.com/post">Good</a></p>
        "#;
        let sanitized = sanitize_html(raw, None);
        let s = sanitized.as_str();
        assert!(!s.contains("<script"));
        assert!(!s.contains("alert(1)"));
        assert!(!s.contains("<style"));
        assert!(!s.contains("<form"));
        assert!(!s.contains("<input"));
        assert!(!s.contains("<iframe"));
        assert!(!s.contains("onclick"));
        assert!(!s.contains("javascript:"));
        assert!(!s.contains("vbscript:"));
        assert!(!s.contains("data:"));
        assert!(s.contains(r#"href="https://example.com/post""#));
        assert!(s.contains(r#"target="_blank""#));
        assert!(s.contains(r#"rel="noopener noreferrer""#));
    }

    #[test]
    fn sanitize_resolves_relative_urls_and_enforces_img_attributes() {
        let base = ArticleUrl::parse("https://blog.example.com/posts/intro/").ok();
        let raw = r#"<p><a href="../about">About</a> <img src="cover.png" alt="Cover" width="800" height="600"></p>"#;
        let sanitized = sanitize_html(raw, base.as_ref());
        let s = sanitized.as_str();
        assert!(s.contains(r#"href="https://blog.example.com/posts/about""#));
        assert!(s.contains(r#"src="https://blog.example.com/posts/intro/cover.png""#));
        assert!(s.contains(r#"loading="lazy""#));
        assert!(s.contains(r#"referrerpolicy="no-referrer""#));
    }

    #[test]
    fn sanitize_strips_tracking_pixels_and_empty_images() {
        let raw = r#"
            <p>Article text</p>
            <img src="https://example.com/beacon.gif" width="1" height="1">
            <img src="https://example.com/zero.gif" width="0" height="0">
            <img src="https://feeds.feedburner.com/~r/blog/~4/abc" width="10" height="10">
            <img src="https://stats.wp.com/e.gif">
            <img src="https://pixel.ads.example/t.png">
            <img src="javascript:alert(1)">
            <img src="https://example.com/real.jpg" width="640" height="480" alt="Real">
        "#;
        let sanitized = sanitize_html(raw, None);
        let s = sanitized.as_str();
        assert!(!s.contains("beacon.gif"));
        assert!(!s.contains("zero.gif"));
        assert!(!s.contains("feedburner.com"));
        assert!(!s.contains("stats.wp.com"));
        assert!(!s.contains("pixel.ads.example"));
        assert_eq!(s.matches("<img").count(), 1);
        assert!(s.contains("real.jpg"));
    }

    #[test]
    fn extract_plain_text_preserves_word_boundaries_across_blocks() {
        let html = sanitize_html("<p>First paragraph.</p><p>Second\n\tparagraph!</p>", None);
        assert_eq!(
            extract_plain_text(&html),
            "First paragraph. Second paragraph!"
        );
    }
}
