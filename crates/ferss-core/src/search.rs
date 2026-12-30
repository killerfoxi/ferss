//! Embedded pure-Rust Tantivy full-text search index for feed entries.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use tantivy::collector::TopDocs;
use tantivy::directory::MmapDirectory;
use tantivy::query::{BooleanQuery, Occur, Query, QueryParser, TermSetQuery};
use tantivy::schema::{Field, STORED, STRING, Schema, TEXT, TantivyDocument, Value};
use tantivy::snippet::SnippetGenerator;
use tantivy::{Index, IndexReader, IndexWriter, ReloadPolicy, Term, doc};
use thiserror::Error;

use crate::domain::{EntryId, FeedId, ParseIdError, SearchQuery};

const WRITER_HEAP_BYTES: usize = 15_000_000;
const SNIPPET_MAX_CHARS: usize = 180;

#[derive(Debug, Clone, Copy)]
struct SearchFields {
    entry_id: Field,
    feed_id: Field,
    title: Field,
    plain_text: Field,
    author: Field,
}

impl SearchFields {
    fn build_schema() -> (Schema, Self) {
        let mut builder = Schema::builder();
        let entry_id = builder.add_text_field("entry_id", STRING | STORED);
        let feed_id = builder.add_text_field("feed_id", STRING);
        let title = builder.add_text_field("title", TEXT | STORED);
        let plain_text = builder.add_text_field("plain_text", TEXT | STORED);
        let author = builder.add_text_field("author", TEXT | STORED);
        (
            builder.build(),
            Self {
                entry_id,
                feed_id,
                title,
                plain_text,
                author,
            },
        )
    }
}

/// Borrowed document payload written into the Tantivy full-text index.
#[derive(Debug, Clone, Copy)]
pub struct SearchDocument<'a> {
    /// Local entry ID used to correlate hits back to `turso`.
    pub entry_id: EntryId,
    /// Parent feed ID used for folder/feed scope filtering.
    pub feed_id: FeedId,
    /// Entry title.
    pub title: &'a str,
    /// Stripped plain text body.
    pub plain_text: &'a str,
    /// Optional author name.
    pub author: Option<&'a str>,
}

/// Owned document payload sent across blocking worker threads into the Tantivy full-text index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnedSearchDocument {
    /// Local entry ID used to correlate hits back to `turso`.
    pub entry_id: EntryId,
    /// Parent feed ID used for folder/feed scope filtering.
    pub feed_id: FeedId,
    /// Entry title.
    pub title: String,
    /// Stripped plain text body.
    pub plain_text: String,
    /// Optional author name.
    pub author: Option<String>,
}

impl OwnedSearchDocument {
    /// Returns a borrowed [`SearchDocument`] view over this owned payload.
    #[must_use]
    pub fn as_borrowed(&self) -> SearchDocument<'_> {
        SearchDocument {
            entry_id: self.entry_id,
            feed_id: self.feed_id,
            title: &self.title,
            plain_text: &self.plain_text,
            author: self.author.as_deref(),
        }
    }
}

/// Unhydrated full-text hit returned by [`SearchIndex::search`].
#[derive(Debug, Clone, PartialEq)]
pub struct RawSearchHit {
    /// Matched local entry ID.
    pub entry_id: EntryId,
    /// Tantivy BM25 relevance score.
    pub score: f64,
    /// HTML-escaped snippet with `<mark>...</mark>` match highlights.
    pub snippet_html: String,
}

/// Error returned when opening or creating a [`SearchIndex`].
#[derive(Debug, Error)]
pub enum OpenSearchIndexError {
    /// Failed to create the on-disk index directory.
    #[error("failed to create search index directory {}", path.display())]
    CreateDir {
        /// Directory path that could not be created.
        path: PathBuf,
        /// Underlying filesystem error.
        #[source]
        source: std::io::Error,
    },
    /// Failed to open the Tantivy mmap directory.
    #[error("failed to open search index directory {}", path.display())]
    OpenDirectory {
        /// Directory path.
        path: PathBuf,
        /// Underlying Tantivy directory error.
        #[source]
        source: tantivy::directory::error::OpenDirectoryError,
    },
    /// Failed to open or initialize the Tantivy index.
    #[error("failed to initialize Tantivy search index")]
    OpenIndex(#[source] tantivy::TantivyError),
    /// Failed to create the Tantivy index writer.
    #[error("failed to create Tantivy index writer")]
    CreateWriter(#[source] tantivy::TantivyError),
    /// Failed to create the Tantivy index reader.
    #[error("failed to create Tantivy index reader")]
    CreateReader(#[source] tantivy::TantivyError),
}

/// Error returned when writing documents to the search index.
#[derive(Debug, Error)]
pub enum IndexEntriesError {
    /// Failed to commit the index batch.
    #[error("failed to commit search index updates")]
    Commit(#[source] tantivy::TantivyError),
    /// Failed to reload the reader after commit.
    #[error("failed to reload search index reader")]
    Reload(#[source] tantivy::TantivyError),
    /// Blocking worker task panicked or was cancelled.
    #[error("search index worker task failed")]
    TaskJoin(#[from] tokio::task::JoinError),
}

/// Error returned when deleting documents from the search index.
#[derive(Debug, Error)]
pub enum DeleteEntriesError {
    /// Failed to commit the deletion batch.
    #[error("failed to commit search index deletions")]
    Commit(#[source] tantivy::TantivyError),
    /// Failed to reload the reader after deletion.
    #[error("failed to reload search index reader")]
    Reload(#[source] tantivy::TantivyError),
    /// Blocking worker task panicked or was cancelled.
    #[error("search index worker task failed")]
    TaskJoin(#[from] tokio::task::JoinError),
}

/// Error returned when clearing all documents from the search index.
#[derive(Debug, Error)]
pub enum ClearSearchIndexError {
    /// Failed to schedule deletion of all documents.
    #[error("failed to delete all documents from search index")]
    DeleteAll(#[source] tantivy::TantivyError),
    /// Failed to commit the clear operation.
    #[error("failed to commit search index clear")]
    Commit(#[source] tantivy::TantivyError),
    /// Failed to reload the reader after clearing.
    #[error("failed to reload search index reader")]
    Reload(#[source] tantivy::TantivyError),
    /// Blocking worker task panicked or was cancelled.
    #[error("search index worker task failed")]
    TaskJoin(#[from] tokio::task::JoinError),
}

/// Error returned when executing a full-text search query.
#[derive(Debug, Error)]
pub enum QuerySearchIndexError {
    /// Tantivy failed while executing the search.
    #[error("full-text search execution failed")]
    Search(#[source] tantivy::TantivyError),
    /// Failed to retrieve a stored document from a search hit.
    #[error("failed to load matched search document")]
    ReadDocument(#[source] tantivy::TantivyError),
    /// Failed to construct the snippet highlighter.
    #[error("failed to build search snippet generator")]
    Snippet(#[source] tantivy::TantivyError),
    /// Indexed `entry_id` field was missing or malformed.
    #[error("search index contains invalid entry_id")]
    InvalidEntryId(#[source] ParseIdError),
    /// Indexed `entry_id` field was missing from a stored document.
    #[error("search index document is missing entry_id field")]
    MissingEntryId,
    /// Blocking worker task panicked or was cancelled.
    #[error("search index worker task failed")]
    TaskJoin(#[from] tokio::task::JoinError),
}

/// Embedded Tantivy search index supporting both on-disk and in-memory modes.
pub struct SearchIndex {
    index: Index,
    fields: SearchFields,
    writer: Mutex<IndexWriter>,
    reader: IndexReader,
}

impl fmt::Debug for SearchIndex {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SearchIndex").finish_non_exhaustive()
    }
}

impl SearchIndex {
    /// Opens or creates a persistent Tantivy index at `dir`.
    ///
    /// # Errors
    /// Returns [`OpenSearchIndexError`] if directory creation or Tantivy initialization fails.
    pub fn open_local(dir: &Path) -> Result<Self, OpenSearchIndexError> {
        std::fs::create_dir_all(dir).map_err(|source| OpenSearchIndexError::CreateDir {
            path: dir.to_path_buf(),
            source,
        })?;
        let directory =
            MmapDirectory::open(dir).map_err(|source| OpenSearchIndexError::OpenDirectory {
                path: dir.to_path_buf(),
                source,
            })?;
        let (schema, fields) = SearchFields::build_schema();
        let index =
            Index::open_or_create(directory, schema).map_err(OpenSearchIndexError::OpenIndex)?;
        Self::from_index(index, fields)
    }

    /// Creates an ephemeral RAM-backed Tantivy index for tests.
    ///
    /// # Errors
    /// Returns [`OpenSearchIndexError`] if Tantivy writer or reader initialization fails.
    pub fn open_in_memory() -> Result<Self, OpenSearchIndexError> {
        let (schema, fields) = SearchFields::build_schema();
        let index = Index::create_in_ram(schema);
        Self::from_index(index, fields)
    }

    fn from_index(index: Index, fields: SearchFields) -> Result<Self, OpenSearchIndexError> {
        let writer = index
            .writer_with_num_threads(1, WRITER_HEAP_BYTES)
            .map_err(OpenSearchIndexError::CreateWriter)?;
        let reader = index
            .reader_builder()
            .reload_policy(ReloadPolicy::Manual)
            .try_into()
            .map_err(OpenSearchIndexError::CreateReader)?;
        Ok(Self {
            index,
            fields,
            writer: Mutex::new(writer),
            reader,
        })
    }

    /// Upserts a batch of documents into the search index and commits once.
    ///
    /// # Errors
    /// Returns [`IndexEntriesError`] if committing or reloading the reader fails.
    pub fn upsert_entries(&self, docs: &[SearchDocument<'_>]) -> Result<(), IndexEntriesError> {
        if docs.is_empty() {
            return Ok(());
        }

        let mut writer = self
            .writer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for item in docs {
            let entry_id_str = item.entry_id.to_string();
            let feed_id_str = item.feed_id.to_string();
            writer.delete_term(Term::from_field_text(self.fields.entry_id, &entry_id_str));
            // Opstamp is ignored because this batch commits synchronously right after the loop.
            let _opstamp = writer.add_document(doc!(
                self.fields.entry_id => entry_id_str,
                self.fields.feed_id => feed_id_str,
                self.fields.title => item.title,
                self.fields.plain_text => item.plain_text,
                self.fields.author => item.author.unwrap_or(""),
            ));
        }
        writer.commit().map_err(IndexEntriesError::Commit)?;
        drop(writer);
        self.reader.reload().map_err(IndexEntriesError::Reload)?;
        Ok(())
    }

    /// Upserts owned documents on a blocking thread pool worker so async HTTP handlers never
    /// stall during Tantivy commits or reader reloads.
    ///
    /// # Errors
    /// Returns [`IndexEntriesError`] if committing, reloading, or joining the worker fails.
    pub async fn upsert_owned_async(
        self: &Arc<Self>,
        docs: Vec<OwnedSearchDocument>,
    ) -> Result<(), IndexEntriesError> {
        if docs.is_empty() {
            return Ok(());
        }
        let index = Arc::clone(self);
        tokio::task::spawn_blocking(move || {
            let borrowed: Vec<SearchDocument<'_>> =
                docs.iter().map(OwnedSearchDocument::as_borrowed).collect();
            index.upsert_entries(&borrowed)
        })
        .await?
    }

    /// Removes the given entries from the search index and commits once.
    ///
    /// # Errors
    /// Returns [`DeleteEntriesError`] if committing or reloading the reader fails.
    pub fn delete_entries(&self, entry_ids: &[EntryId]) -> Result<(), DeleteEntriesError> {
        if entry_ids.is_empty() {
            return Ok(());
        }

        let mut writer = self
            .writer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for entry_id in entry_ids {
            writer.delete_term(Term::from_field_text(
                self.fields.entry_id,
                &entry_id.to_string(),
            ));
        }
        writer.commit().map_err(DeleteEntriesError::Commit)?;
        drop(writer);
        self.reader.reload().map_err(DeleteEntriesError::Reload)?;
        Ok(())
    }

    /// Removes the given entries on a blocking thread pool worker.
    ///
    /// # Errors
    /// Returns [`DeleteEntriesError`] if committing, reloading, or joining the worker fails.
    pub async fn delete_entries_async(
        self: &Arc<Self>,
        entry_ids: Vec<EntryId>,
    ) -> Result<(), DeleteEntriesError> {
        if entry_ids.is_empty() {
            return Ok(());
        }
        let index = Arc::clone(self);
        tokio::task::spawn_blocking(move || index.delete_entries(&entry_ids)).await?
    }

    /// Removes all documents from the search index, commits, and reloads the reader.
    ///
    /// # Errors
    /// Returns [`ClearSearchIndexError`] if deleting, committing, or reloading the reader fails.
    pub fn clear_all(&self) -> Result<(), ClearSearchIndexError> {
        let mut writer = self
            .writer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Opstamp is ignored because the clear commits synchronously right below.
        let _opstamp = writer
            .delete_all_documents()
            .map_err(ClearSearchIndexError::DeleteAll)?;
        writer.commit().map_err(ClearSearchIndexError::Commit)?;
        drop(writer);
        self.reader
            .reload()
            .map_err(ClearSearchIndexError::Reload)?;
        Ok(())
    }

    /// Clears all documents from the search index on a blocking thread pool worker.
    ///
    /// # Errors
    /// Returns [`ClearSearchIndexError`] if clearing, committing, reloading, or joining fails.
    pub async fn clear_all_async(self: &Arc<Self>) -> Result<(), ClearSearchIndexError> {
        let index = Arc::clone(self);
        tokio::task::spawn_blocking(move || index.clear_all()).await?
    }

    /// Searches indexed entries with optional feed scope filtering and highlighted snippets.
    ///
    /// # Errors
    /// Returns [`QuerySearchIndexError`] if Tantivy search, document retrieval, or snippet
    /// generation fails.
    pub fn search(
        &self,
        query: &SearchQuery,
        feed_ids: Option<&[FeedId]>,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<RawSearchHit>, QuerySearchIndexError> {
        if limit == 0 || matches!(feed_ids, Some([])) {
            return Ok(Vec::new());
        }

        let mut parser = QueryParser::for_index(
            &self.index,
            vec![
                self.fields.title,
                self.fields.plain_text,
                self.fields.author,
            ],
        );
        parser.set_field_boost(self.fields.title, 2.0);
        parser.set_field_boost(self.fields.author, 1.5);
        // Lenient parsing intentionally tolerates stray user punctuation/operators.
        let (text_query, _parse_errors) = parser.parse_query_lenient(query.as_str());

        let combined_query: Box<dyn Query> = match feed_ids {
            Some(ids) => {
                let terms: Vec<Term> = ids
                    .iter()
                    .map(|id| Term::from_field_text(self.fields.feed_id, &id.to_string()))
                    .collect();
                Box::new(BooleanQuery::new(vec![
                    (Occur::Must, text_query),
                    (Occur::Must, Box::new(TermSetQuery::new(terms))),
                ]))
            }
            None => text_query,
        };

        let searcher = self.reader.searcher();
        let collector = TopDocs::with_limit(limit)
            .and_offset(offset)
            .order_by_score();
        let top_docs = searcher
            .search(&combined_query, &collector)
            .map_err(QuerySearchIndexError::Search)?;

        if top_docs.is_empty() {
            return Ok(Vec::new());
        }

        let mut body_snippets =
            SnippetGenerator::create(&searcher, combined_query.as_ref(), self.fields.plain_text)
                .map_err(QuerySearchIndexError::Snippet)?;
        body_snippets.set_max_num_chars(SNIPPET_MAX_CHARS);

        let mut title_snippets =
            SnippetGenerator::create(&searcher, combined_query.as_ref(), self.fields.title)
                .map_err(QuerySearchIndexError::Snippet)?;
        title_snippets.set_max_num_chars(SNIPPET_MAX_CHARS);

        top_docs
            .into_iter()
            .map(|(score, doc_addr)| {
                let doc: TantivyDocument = searcher
                    .doc(doc_addr)
                    .map_err(QuerySearchIndexError::ReadDocument)?;
                let entry_id_str = doc
                    .get_first(self.fields.entry_id)
                    .and_then(|v| v.as_str())
                    .ok_or(QuerySearchIndexError::MissingEntryId)?;
                let entry_id = entry_id_str
                    .parse::<EntryId>()
                    .map_err(QuerySearchIndexError::InvalidEntryId)?;
                let snippet_html =
                    build_snippet_html(&body_snippets, &title_snippets, &doc, self.fields);
                Ok(RawSearchHit {
                    entry_id,
                    score: f64::from(score),
                    snippet_html,
                })
            })
            .collect()
    }

    /// Executes a full-text search on a blocking thread pool worker so async HTTP handlers never
    /// stall on Tantivy I/O or snippet generation.
    ///
    /// # Errors
    /// Returns [`QuerySearchIndexError`] if search execution, snippet generation, or joining fails.
    pub async fn search_async(
        self: &Arc<Self>,
        query: SearchQuery,
        feed_ids: Option<Vec<FeedId>>,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<RawSearchHit>, QuerySearchIndexError> {
        if limit == 0 || matches!(feed_ids.as_deref(), Some([])) {
            return Ok(Vec::new());
        }
        let index = Arc::clone(self);
        tokio::task::spawn_blocking(move || {
            index.search(&query, feed_ids.as_deref(), limit, offset)
        })
        .await?
    }
}

fn build_snippet_html(
    body_snippets: &SnippetGenerator,
    title_snippets: &SnippetGenerator,
    doc: &TantivyDocument,
    fields: SearchFields,
) -> String {
    let mut body_snippet = body_snippets.snippet_from_doc(doc);
    if !body_snippet.is_empty() {
        body_snippet.set_snippet_prefix_postfix("<mark>", "</mark>");
        return body_snippet.to_html();
    }

    let mut title_snippet = title_snippets.snippet_from_doc(doc);
    if !title_snippet.is_empty() {
        title_snippet.set_snippet_prefix_postfix("<mark>", "</mark>");
        return title_snippet.to_html();
    }

    let fallback_text = doc
        .get_first(fields.plain_text)
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .or_else(|| doc.get_first(fields.title).and_then(|v| v.as_str()))
        .unwrap_or("");
    let truncated: String = fallback_text.chars().take(SNIPPET_MAX_CHARS).collect();
    escape_html(&truncated)
}

fn escape_html(raw: &str) -> String {
    let mut escaped = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            other => escaped.push(other),
        }
    }
    escaped
}
