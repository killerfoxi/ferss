//! HTTP fetching with conditional GET, redirect tracking, size caps, and multi-format feed parsing.

mod client;
mod parse;

pub use client::{
    BuildHttpClientError, FeedFetchOutcome, FeedHttpClient, FeedHttpClientConfig, FetchFeedError,
    FetchPageError, FetchedFeed, FetchedPage,
};
pub use parse::{FeedFormat, ParseFeedError, ParsedEntry, ParsedFeed, parse_feed};
