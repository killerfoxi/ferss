//! Pure-Rust Readability full-article extraction built on `dom_smoothie`.

use dom_smoothie::{Readability, ReadabilityError};
use thiserror::Error;

use crate::domain::{ArticleUrl, SanitizedHtml};

use super::sanitize::{extract_plain_text, sanitize_html};

/// Extracted main article content after Readability parsing and allowlist sanitization.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractedArticle {
    /// Detected article title, if non-empty.
    pub title: Option<String>,
    /// Detected author/byline, if non-empty.
    pub byline: Option<String>,
    /// Strictly sanitized HTML body.
    pub html: SanitizedHtml,
    /// Whitespace-normalized plain text for full-text search indexing.
    pub plain_text: String,
}

/// Error returned when extracting main article content from raw HTML fails.
#[derive(Debug, Error)]
pub enum ExtractArticleError {
    /// Underlying Readability parser failed.
    #[error("failed to extract readable article from '{url}': {source}")]
    Readability {
        /// Article URL being extracted.
        url: String,
        /// Underlying parser error.
        #[source]
        source: ReadabilityError,
    },
    /// Extraction produced no readable text after sanitization.
    #[error("no readable article content found at '{url}'")]
    EmptyContent {
        /// Article URL being extracted.
        url: String,
    },
}

/// Extracts the primary readable content from an HTML document, sanitizes it against
/// `article_url`, and produces normalized plain text for full-text indexing.
///
/// # Errors
/// Returns [`ExtractArticleError`] if Readability fails or yields no readable content
/// after sanitization.
pub fn extract_full_article(
    raw_html: &str,
    article_url: &ArticleUrl,
) -> Result<ExtractedArticle, ExtractArticleError> {
    let mut readability =
        Readability::new(raw_html, Some(article_url.as_str()), None).map_err(|source| {
            ExtractArticleError::Readability {
                url: article_url.as_str().to_owned(),
                source,
            }
        })?;
    let article = readability
        .parse()
        .map_err(|source| ExtractArticleError::Readability {
            url: article_url.as_str().to_owned(),
            source,
        })?;

    let html = sanitize_html(&article.content, Some(article_url));
    let plain_text = extract_plain_text(&html);
    if html.is_empty() || plain_text.is_empty() {
        return Err(ExtractArticleError::EmptyContent {
            url: article_url.as_str().to_owned(),
        });
    }

    let title = Some(article.title.trim())
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let byline = article
        .byline
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    Ok(ExtractedArticle {
        title,
        byline,
        html,
        plain_text,
    })
}
