//! HTML sanitization, tracking-pixel removal, plain-text extraction, and Readability parsing.

mod readability;
mod sanitize;

pub use readability::{ExtractArticleError, ExtractedArticle, extract_full_article};
pub(crate) use sanitize::normalize_whitespace;
pub use sanitize::{extract_plain_text, sanitize_html};
