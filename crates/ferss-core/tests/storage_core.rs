//! Integration tests for Milestone 1: domain identity, `turso` store, Tantivy FTS, and sync log.

use std::time::Duration;

use ferss_core::{
    ArticleUrl, EntryIdentity, EntryUid, Feed, FeedId, FeedTitle, FeedUpdate, FeedUrl, FolderId,
    FolderName, FullTextMode, NewEntry, NewFeed, PollSuccess, ReadFilter, ReadingFont,
    RetentionPolicy, SanitizedHtml, SearchQuery, SortOrder, Store, StreamQuery, StreamScope,
    StreamViewMode, SyncEntityType, SyncOp, UiPreferences, UnixMillis,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

struct EntrySpec<'a> {
    guid: Option<&'a str>,
    url: Option<&'a str>,
    title: &'a str,
    author: Option<&'a str>,
    plain_text: &'a str,
    published_at: i64,
    fetched_at: i64,
}

impl<'a> EntrySpec<'a> {
    const fn simple(guid: &'a str, title: &'a str, plain_text: &'a str, ts: i64) -> Self {
        Self {
            guid: Some(guid),
            url: None,
            title,
            author: None,
            plain_text,
            published_at: ts,
            fetched_at: ts,
        }
    }

    fn build(
        self,
        feed_url: &FeedUrl,
        feed_id: FeedId,
    ) -> Result<NewEntry, Box<dyn std::error::Error>> {
        let article_url = self.url.map(ArticleUrl::parse).transpose()?;
        let published_at = UnixMillis::from_millis(self.published_at);
        let identity = EntryIdentity::from_parts(
            self.guid,
            article_url.as_ref(),
            self.title,
            published_at,
            self.plain_text,
        );
        Ok(NewEntry {
            entry_uid: EntryUid::derive(feed_url, identity),
            feed_id,
            guid: self.guid.map(str::to_owned),
            url: article_url,
            title: self.title.to_owned(),
            author: self.author.map(str::to_owned),
            summary_html: Some(SanitizedHtml::from_sanitized(format!(
                "<p>{}</p>",
                self.plain_text
            ))),
            content_html: None,
            full_text_html: None,
            plain_text: self.plain_text.to_owned(),
            published_at,
            fetched_at: UnixMillis::from_millis(self.fetched_at),
        })
    }
}

async fn subscribe(
    store: &Store,
    url: &str,
    title: &str,
    folder_id: Option<FolderId>,
    now: UnixMillis,
) -> Result<(FeedUrl, Feed), Box<dyn std::error::Error>> {
    let feed_url = FeedUrl::parse(url)?;
    let feed = store
        .subscribe_feed(
            NewFeed {
                feed_url: feed_url.clone(),
                site_url: None,
                title: FeedTitle::parse(title)?,
                folder_id,
                full_text_mode: FullTextMode::Manual,
            },
            now,
        )
        .await?;
    Ok((feed_url, feed))
}

#[test]
fn entry_uid_priority_and_url_normalization() -> TestResult {
    let feed_a = FeedUrl::parse("HTTPS://Example.COM:443/feed.xml#top")?;
    let feed_b = FeedUrl::parse("https://example.com/feed.xml")?;
    assert_eq!(feed_a, feed_b);
    assert_eq!(feed_a.as_str(), "https://example.com/feed.xml");

    let url = ArticleUrl::parse("http://Example.COM:80/posts/1#comments")?;
    assert_eq!(url.as_str(), "http://example.com/posts/1");

    let guid_id = EntryIdentity::from_parts(
        Some("  item-42  "),
        Some(&url),
        "Title",
        UnixMillis::from_millis(100),
        "body",
    );
    assert_eq!(guid_id, EntryIdentity::Guid("item-42"));

    let blank_guid_falls_to_url = EntryIdentity::from_parts(
        Some("   "),
        Some(&url),
        "Title",
        UnixMillis::from_millis(100),
        "body",
    );
    assert_eq!(blank_guid_falls_to_url, EntryIdentity::Url(&url));

    let fallback =
        EntryIdentity::from_parts(None, None, "Title", UnixMillis::from_millis(100), "body");
    assert_eq!(
        fallback,
        EntryIdentity::ContentFallback {
            title: "Title",
            published_at: UnixMillis::from_millis(100),
            content_prefix: "body",
        }
    );

    let uid_guid = EntryUid::derive(&feed_a, guid_id);
    let uid_url = EntryUid::derive(&feed_b, blank_guid_falls_to_url);
    let uid_fallback = EntryUid::derive(&feed_b, fallback);
    assert_ne!(uid_guid, uid_url);
    assert_ne!(uid_url, uid_fallback);
    assert_eq!(
        uid_guid,
        EntryUid::derive(&feed_b, EntryIdentity::Guid("item-42"))
    );
    assert_eq!(uid_guid.as_str().len(), 64);

    assert!(FeedUrl::parse("javascript:alert(1)").is_err());
    assert!(FeedUrl::parse_user_input("ftp://example.com/feed.xml").is_err());
    assert_eq!(
        FeedUrl::parse_user_input("blog.example.com/rss")?.as_str(),
        "https://blog.example.com/rss"
    );
    Ok(())
}

#[tokio::test]
async fn local_persistence_reopen_and_hlc_monotonicity() -> TestResult {
    let dir = tempfile::tempdir()?;
    let t1 = UnixMillis::from_millis(1_700_000_000_000);

    let (device_id, first_hlc, entry_id) = {
        let store = Store::open_local(dir.path()).await?;
        let folder = store.create_folder(FolderName::parse("Tech")?, t1).await?;
        let (feed_url, feed) = subscribe(
            &store,
            "https://rust-lang.org/feed.xml",
            "Rust Blog",
            Some(folder.id),
            t1,
        )
        .await?;
        let entry = EntrySpec {
            guid: Some("post-1"),
            url: Some("https://rust-lang.org/post-1"),
            title: "Announcing Rust",
            author: Some("Rust Team"),
            plain_text: "Embedded Tantivy persistence survives reopen.",
            published_at: t1.as_millis(),
            fetched_at: t1.as_millis(),
        }
        .build(&feed_url, feed.id)?;
        let ids = store.ingest_entries(&[entry]).await?;
        let events = store.list_unsynced_events(10).await?;
        assert_eq!(events.len(), 2);
        (store.device_id(), events[1].hlc_ts.clone(), ids[0])
    };

    // Reopen with an earlier wall clock timestamp to confirm persisted HLC seeding.
    let reopened = Store::open_local(dir.path()).await?;
    assert_eq!(reopened.device_id(), device_id);
    reopened
        .set_entry_read(entry_id, true, UnixMillis::from_millis(1_600_000_000_000))
        .await?;

    let events = reopened.list_unsynced_events(20).await?;
    assert_eq!(events.len(), 3);
    assert!(events[2].hlc_ts > first_hlc);

    assert!(
        reopened
            .entry(entry_id)
            .await?
            .ok_or("entry missing")?
            .read_state
            .is_read()
    );

    let hits = reopened
        .search_entries(
            &SearchQuery::parse("tantivy")?,
            StreamScope::All,
            ReadFilter::All,
            10,
        )
        .await?;
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].entry.id, entry_id);
    assert!(hits[0].snippet_html.contains("<mark>Tantivy</mark>"));
    Ok(())
}

#[tokio::test]
async fn folder_crud_and_soft_delete_unassigns_feeds() -> TestResult {
    let store = Store::open_in_memory().await?;
    let now = UnixMillis::from_millis(10_000);

    let news = store.create_folder(FolderName::parse("News")?, now).await?;
    assert!(
        store
            .create_folder(FolderName::parse("News")?, now)
            .await
            .is_err()
    );
    let (_, feed) = subscribe(
        &store,
        "https://news.example/rss.xml",
        "Example News",
        Some(news.id),
        now,
    )
    .await?;

    store
        .rename_folder(
            news.id,
            FolderName::parse("World News")?,
            UnixMillis::from_millis(11_000),
        )
        .await?;
    assert_eq!(
        store
            .folder(news.id)
            .await?
            .as_ref()
            .map(|f| f.name.as_str()),
        Some("World News")
    );
    assert_eq!(store.list_folders().await?.len(), 1);

    store
        .delete_folder(news.id, UnixMillis::from_millis(12_000))
        .await?;
    assert!(store.folder(news.id).await?.is_none());
    assert_eq!(store.list_folders().await?, []);
    assert_eq!(store.feed(feed.id).await?.and_then(|f| f.folder_id), None);

    let folder_ops: Vec<&str> = store
        .list_unsynced_events(20)
        .await?
        .into_iter()
        .filter(|e| e.entity_type == SyncEntityType::Folder)
        .map(|e| e.op.op_name())
        .collect();
    assert_eq!(
        folder_ops,
        vec!["create_folder", "rename_folder", "delete_folder"]
    );
    Ok(())
}

#[tokio::test]
async fn feed_lifecycle_redirect_polling_and_resubscribe() -> TestResult {
    let store = Store::open_in_memory().await?;
    let t0 = UnixMillis::from_millis(1_000);
    let redirected = FeedUrl::parse("https://new.example/feed.xml")?;
    let folder = store.create_folder(FolderName::parse("Blogs")?, t0).await?;
    let (url, feed) = subscribe(
        &store,
        "https://old.example/feed.xml",
        "Old Title",
        None,
        t0,
    )
    .await?;
    assert!(
        subscribe(&store, "https://old.example/feed.xml", "Dup", None, t0)
            .await
            .is_err()
    );

    let updated = store
        .update_feed(
            feed.id,
            FeedUpdate {
                custom_title: Some(FeedTitle::parse("My Blog")?),
                folder_id: Some(folder.id),
                full_text_mode: FullTextMode::OnPoll,
            },
            UnixMillis::from_millis(2_000),
        )
        .await?;
    assert_eq!(updated.display_title(), "My Blog");
    assert_eq!(updated.folder_id, Some(folder.id));
    assert_eq!(updated.full_text_mode, FullTextMode::OnPoll);

    store
        .update_feed_url_on_redirect(feed.id, &redirected, UnixMillis::from_millis(3_000))
        .await?;
    assert!(store.feed_by_url(&url).await?.is_none());
    assert!(store.feed_by_url(&redirected).await?.is_some());

    assert_eq!(store.list_due_feeds(t0, 10).await?.len(), 1);
    let ok_poll = PollSuccess {
        etag: Some("\"v1\"".to_owned()),
        last_modified: Some("Mon, 01 Jan 2026 00:00:00 GMT".to_owned()),
        fetched_at: UnixMillis::from_millis(4_000),
        next_poll_at: UnixMillis::from_millis(10_000),
    };
    store.record_poll_success(feed.id, &ok_poll).await?;
    assert_eq!(
        store
            .list_due_feeds(UnixMillis::from_millis(5_000), 10)
            .await?,
        []
    );

    let not_mod = PollSuccess {
        etag: None,
        last_modified: None,
        fetched_at: UnixMillis::from_millis(10_000),
        next_poll_at: UnixMillis::from_millis(20_000),
    };
    store.record_poll_not_modified(feed.id, &not_mod).await?;
    let after_304 = store.feed(feed.id).await?.ok_or("feed missing")?;
    assert_eq!(after_304.etag.as_deref(), Some("\"v1\""));
    assert_eq!(
        after_304.last_modified.as_deref(),
        Some("Mon, 01 Jan 2026 00:00:00 GMT")
    );

    store
        .record_poll_failure(
            feed.id,
            "HTTP 503",
            UnixMillis::from_millis(20_000),
            UnixMillis::from_millis(25_000),
        )
        .await?;
    let failed = store.feed(feed.id).await?.ok_or("feed missing")?;
    assert_eq!(failed.consecutive_failures, 1);
    assert_eq!(failed.last_error.as_deref(), Some("HTTP 503"));

    store
        .unsubscribe_feed(feed.id, UnixMillis::from_millis(30_000))
        .await?;
    assert_eq!(store.list_feeds().await?, []);
    let (_, resub) = subscribe(
        &store,
        redirected.as_str(),
        "Back Again",
        None,
        UnixMillis::from_millis(40_000),
    )
    .await?;
    assert_eq!(resub.consecutive_failures, 0);
    assert_eq!(resub.last_error, None);
    Ok(())
}

async fn query_titles(
    store: &Store,
    scope: StreamScope,
    read_filter: ReadFilter,
    sort: SortOrder,
    limit: u32,
) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    let entries = store
        .query_stream(StreamQuery {
            scope,
            read_filter,
            sort,
            limit,
            offset: 0,
        })
        .await?;
    Ok(entries.into_iter().map(|e| e.title).collect())
}

#[tokio::test]
async fn stream_queries_and_deduplication() -> TestResult {
    let store = Store::open_in_memory().await?;
    let t0 = UnixMillis::from_millis(100);
    let folder = store
        .create_folder(FolderName::parse("Reading")?, t0)
        .await?;
    let (url_a, feed_a) = subscribe(
        &store,
        "https://a.example/feed",
        "Feed A",
        Some(folder.id),
        t0,
    )
    .await?;
    let (url_b, feed_b) = subscribe(&store, "https://b.example/feed", "Feed B", None, t0).await?;

    let e1 = EntrySpec::simple("1", "First", "one", 1_000).build(&url_a, feed_a.id)?;
    let e2 = EntrySpec::simple("2", "Second", "two", 2_000).build(&url_a, feed_a.id)?;
    let e3 = EntrySpec {
        guid: Some("3"),
        url: None,
        title: "Late",
        author: None,
        plain_text: "three",
        published_at: 3_000,
        fetched_at: 5_000,
    }
    .build(&url_a, feed_a.id)?;
    let e4 = EntrySpec::simple("4", "Other", "four", 2_500).build(&url_b, feed_b.id)?;

    let inserted = store.ingest_entries(&[e1.clone(), e2, e3, e4]).await?;
    assert_eq!(inserted.len(), 4);
    assert_eq!(store.ingest_entries(&[e1]).await?, []);

    assert_eq!(
        query_titles(
            &store,
            StreamScope::All,
            ReadFilter::UnreadOnly,
            SortOrder::NewestFirst,
            2
        )
        .await?,
        vec!["Late", "Other"]
    );
    assert_eq!(
        query_titles(
            &store,
            StreamScope::Folder(folder.id),
            ReadFilter::All,
            SortOrder::OldestFirst,
            10
        )
        .await?,
        vec!["First", "Second", "Late"]
    );
    let page_two = store
        .query_stream(StreamQuery {
            scope: StreamScope::All,
            read_filter: ReadFilter::UnreadOnly,
            sort: SortOrder::NewestFirst,
            limit: 2,
            offset: 2,
        })
        .await?;
    assert_eq!(
        page_two
            .iter()
            .map(|e| e.title.as_str())
            .collect::<Vec<_>>(),
        vec!["Second", "First"]
    );
    Ok(())
}

#[tokio::test]
async fn mark_all_read_boundary_undo_and_batched_sync_events() -> TestResult {
    let store = Store::open_in_memory().await?;
    let t0 = UnixMillis::from_millis(100);
    let folder = store
        .create_folder(FolderName::parse("Reading")?, t0)
        .await?;
    let (url_a, feed_a) = subscribe(
        &store,
        "https://a.example/feed",
        "Feed A",
        Some(folder.id),
        t0,
    )
    .await?;

    let e1 = EntrySpec::simple("1", "First", "one", 1_000).build(&url_a, feed_a.id)?;
    let e2 = EntrySpec::simple("2", "Second", "two", 2_000).build(&url_a, feed_a.id)?;
    let e3 = EntrySpec {
        guid: Some("3"),
        url: None,
        title: "Late",
        author: None,
        plain_text: "three",
        published_at: 3_000,
        fetched_at: 5_000,
    }
    .build(&url_a, feed_a.id)?;
    let inserted = store.ingest_entries(&[e1, e2, e3]).await?;

    let marked = store
        .mark_all_read(
            StreamScope::Folder(folder.id),
            UnixMillis::from_millis(2_500),
            UnixMillis::from_millis(6_000),
        )
        .await?;
    assert_eq!(marked.len(), 2);
    assert_eq!(
        query_titles(
            &store,
            StreamScope::Folder(folder.id),
            ReadFilter::UnreadOnly,
            SortOrder::NewestFirst,
            10
        )
        .await?,
        vec!["Late"]
    );

    store
        .set_entries_read(&marked, false, UnixMillis::from_millis(6_100))
        .await?;
    assert_eq!(
        query_titles(
            &store,
            StreamScope::Folder(folder.id),
            ReadFilter::UnreadOnly,
            SortOrder::NewestFirst,
            10
        )
        .await?
        .len(),
        3
    );

    let before_count = store.list_unsynced_events(100).await?.len();
    store
        .set_entries_read(
            &[inserted[0], inserted[1]],
            true,
            UnixMillis::from_millis(7_000),
        )
        .await?;
    store
        .set_entries_read(&[inserted[0]], true, UnixMillis::from_millis(7_100))
        .await?;
    let events = store.list_unsynced_events(100).await?;
    assert_eq!(events.len(), before_count + 2);
    assert!(events.windows(2).all(|w| w[0].hlc_ts < w[1].hlc_ts));
    assert!(
        events
            .iter()
            .any(|e| matches!(e.op, SyncOp::MarkAllReadBefore { .. }))
    );
    Ok(())
}

#[tokio::test]
async fn session_watermark_new_markers_and_sidebar_summary() -> TestResult {
    let store = Store::open_in_memory().await?;
    let gap = Duration::from_mins(30);

    let wm1 = store
        .touch_session(UnixMillis::from_millis(1_000_000), gap)
        .await?;
    assert_eq!(wm1.last_visit_at, UnixMillis::EPOCH);
    assert_eq!(wm1.last_activity_at, UnixMillis::from_millis(1_000_000));

    let wm2 = store
        .touch_session(UnixMillis::from_millis(1_030_000), gap)
        .await?;
    assert_eq!(wm2.last_activity_at, UnixMillis::from_millis(1_000_000));

    let wm3 = store
        .touch_session(UnixMillis::from_millis(3_000_000), gap)
        .await?;
    assert_eq!(wm3.last_visit_at, UnixMillis::from_millis(1_000_000));
    assert_eq!(wm3.last_activity_at, UnixMillis::from_millis(3_000_000));

    let t3 = UnixMillis::from_millis(3_000_000);
    let folder = store.create_folder(FolderName::parse("Dev")?, t3).await?;
    let (u1, f1) = subscribe(
        &store,
        "https://dev.example/feed",
        "Dev Blog",
        Some(folder.id),
        t3,
    )
    .await?;
    let (u2, f2) = subscribe(&store, "https://uncat.example/feed", "Solo", None, t3).await?;

    let inserted = store
        .ingest_entries(&[
            EntrySpec::simple("old", "Old", "a", 900_000).build(&u1, f1.id)?,
            EntrySpec::simple("new", "New", "b", 2_000_000).build(&u1, f1.id)?,
            EntrySpec::simple("u", "Uncat", "c", 2_500_000).build(&u2, f2.id)?,
        ])
        .await?;

    let summary = store.sidebar_summary().await?;
    assert_eq!(summary.total_unread, 3);
    assert_eq!(summary.total_new, 2);
    assert_eq!(summary.folders[0].unread_count, 2);
    assert_eq!(summary.folders[0].new_count, 1);
    assert_eq!(summary.uncategorized[0].new_count, 1);
    assert!(!store.entry(inserted[0]).await?.ok_or("missing")?.is_new);
    assert!(store.entry(inserted[1]).await?.ok_or("missing")?.is_new);

    store
        .clear_new_markers(UnixMillis::from_millis(3_100_000))
        .await?;
    let after_clear = store.sidebar_summary().await?;
    assert_eq!(after_clear.total_unread, 3);
    assert_eq!(after_clear.total_new, 0);
    assert_eq!(
        store.session_watermark().await?.last_visit_at,
        UnixMillis::from_millis(3_100_000)
    );
    Ok(())
}

#[tokio::test]
async fn search_ranking_highlighting_filtering_and_full_text_reindex() -> TestResult {
    let store = Store::open_in_memory().await?;
    let now = UnixMillis::from_millis(10_000);
    let folder = store
        .create_folder(FolderName::parse("Systems")?, now)
        .await?;
    let (url_a, feed_a) = subscribe(
        &store,
        "https://sys.example/feed",
        "Systems",
        Some(folder.id),
        now,
    )
    .await?;
    let (url_b, feed_b) =
        subscribe(&store, "https://other.example/feed", "Other", None, now).await?;

    let ids = store
        .ingest_entries(&[
            EntrySpec {
                guid: Some("t"),
                url: None,
                title: "Async Runtime Internals",
                author: Some("Alice"),
                plain_text: "Deep dive into <script>alert(1)</script> schedulers and async executors.",
                published_at: 1_000,
                fetched_at: 1_000,
            }
            .build(&url_a, feed_a.id)?,
            EntrySpec::simple("b", "Weekly Digest", "One mention of async programming.", 2_000)
                .build(&url_a, feed_a.id)?,
            EntrySpec::simple("o", "Async Elsewhere", "Excluded by folder scope.", 3_000)
                .build(&url_b, feed_b.id)?,
        ])
        .await?;

    let hits = store
        .search_entries(
            &SearchQuery::parse("async")?,
            StreamScope::Folder(folder.id),
            ReadFilter::All,
            10,
        )
        .await?;
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].entry.id, ids[0]);
    assert!(hits[0].score > hits[1].score);
    assert!(hits[0].snippet_html.contains("<mark>async</mark>"));
    assert!(hits[0].snippet_html.contains("&lt;script&gt;"));
    assert!(!hits[0].snippet_html.contains("<script>"));

    store.set_entry_read(ids[0], true, now).await?;
    let unread_hits = store
        .search_entries(
            &SearchQuery::parse("async")?,
            StreamScope::Folder(folder.id),
            ReadFilter::UnreadOnly,
            10,
        )
        .await?;
    assert_eq!(unread_hits.len(), 1);
    assert_eq!(unread_hits[0].entry.id, ids[1]);

    store
        .save_full_text(
            ids[1],
            &SanitizedHtml::from_sanitized(
                "<p>Includes zephyrworkstealing details.</p>".to_owned(),
            ),
            "Includes zephyrworkstealing details.",
            UnixMillis::from_millis(12_000),
        )
        .await?;
    let reindexed = store
        .search_entries(
            &SearchQuery::parse("zephyrworkstealing")?,
            StreamScope::All,
            ReadFilter::UnreadOnly,
            10,
        )
        .await?;
    assert_eq!(reindexed.len(), 1);
    assert_eq!(reindexed[0].entry.id, ids[1]);

    store.unsubscribe_feed(feed_b.id, now).await?;
    assert_eq!(
        store
            .search_entries(
                &SearchQuery::parse("elsewhere")?,
                StreamScope::All,
                ReadFilter::All,
                10,
            )
            .await?,
        []
    );
    Ok(())
}

#[tokio::test]
async fn retention_pruning_preserves_unread_blocks_resurrection_and_cleans_fts() -> TestResult {
    let store = Store::open_in_memory().await?;
    let day_ms: i64 = 86_400_000;
    let now = UnixMillis::from_millis(200 * day_ms);
    let (url, feed) =
        subscribe(&store, "https://archive.example/feed", "Archive", None, now).await?;

    let old_read = EntrySpec::simple("old-read", "Old Read", "quasar aged", 20 * day_ms)
        .build(&url, feed.id)?;
    let r1 = EntrySpec::simple("r1", "Read 1", "quasar one", 180 * day_ms).build(&url, feed.id)?;
    let ids = store
        .ingest_entries(&[
            EntrySpec::simple("old-unread", "Old Unread", "quasar keep", 10 * day_ms)
                .build(&url, feed.id)?,
            old_read.clone(),
            r1.clone(),
            EntrySpec::simple("r2", "Read 2", "quasar two", 185 * day_ms).build(&url, feed.id)?,
            EntrySpec::simple("r3", "Read 3", "quasar three", 190 * day_ms).build(&url, feed.id)?,
        ])
        .await?;
    store.set_entries_read(&ids[1..], true, now).await?;

    let stats = store
        .prune_read_entries(
            RetentionPolicy {
                max_read_age_days: 90,
                max_read_per_feed: 2,
            },
            now,
        )
        .await?;
    assert_eq!(stats.entries_pruned, 2);
    assert!(store.entry(ids[0]).await?.is_some());
    assert!(store.entry(ids[1]).await?.is_none());
    assert!(store.entry(ids[2]).await?.is_none());
    assert!(store.entry(ids[3]).await?.is_some());
    assert!(store.entry(ids[4]).await?.is_some());

    assert_eq!(store.ingest_entries(&[old_read, r1]).await?, []);
    let fts_hits = store
        .search_entries(
            &SearchQuery::parse("quasar")?,
            StreamScope::All,
            ReadFilter::All,
            10,
        )
        .await?;
    assert_eq!(fts_hits.len(), 3);
    assert!(
        fts_hits
            .iter()
            .all(|h| h.entry.id != ids[1] && h.entry.id != ids[2])
    );
    Ok(())
}

#[tokio::test]
async fn ui_preferences_default_save_and_persist_across_reopen() -> TestResult {
    let dir = tempfile::tempdir()?;
    let desired = UiPreferences {
        default_view: StreamViewMode::List,
        default_filter: ReadFilter::All,
        default_sort: SortOrder::OldestFirst,
        reading_font: ReadingFont::Serif,
    };

    {
        let store = Store::open_local(dir.path()).await?;
        let defaults = store.ui_preferences().await?;
        assert_eq!(defaults, UiPreferences::default());
        assert_eq!(defaults.reading_font, ReadingFont::Sans);
        assert_eq!(store.save_ui_preferences(desired).await?, desired);
        assert_eq!(store.ui_preferences().await?, desired);
    }

    let reopened = Store::open_local(dir.path()).await?;
    let loaded = reopened.ui_preferences().await?;
    assert_eq!(loaded, desired);
    assert_eq!(loaded.reading_font, ReadingFont::Serif);
    Ok(())
}

#[tokio::test]
async fn folder_reordering_persists_emits_sync_event_and_rejects_invalid_ids() -> TestResult {
    let store = Store::open_in_memory().await?;
    let t0 = UnixMillis::from_millis(10_000);

    let alpha = store.create_folder(FolderName::parse("Alpha")?, t0).await?;
    let beta = store.create_folder(FolderName::parse("Beta")?, t0).await?;
    let gamma = store.create_folder(FolderName::parse("Gamma")?, t0).await?;

    // Empty reorder is a clean no-op and emits no extra sync event.
    let initial_events = store.list_unsynced_events(20).await?.len();
    store
        .reorder_folders(&[], UnixMillis::from_millis(11_000))
        .await?;
    assert_eq!(store.list_unsynced_events(20).await?.len(), initial_events);

    // Duplicate IDs are rejected before touching the database.
    let dup_err = store
        .reorder_folders(
            &[gamma.id, alpha.id, gamma.id],
            UnixMillis::from_millis(12_000),
        )
        .await;
    assert!(matches!(
        dup_err,
        Err(ferss_core::ReorderFoldersError::DuplicateFolder { folder_id }) if folder_id == gamma.id
    ));

    // Unknown ID rolls back earlier updates in the same transaction.
    let missing_id = FolderId::new();
    let missing_err = store
        .reorder_folders(&[gamma.id, missing_id], UnixMillis::from_millis(12_500))
        .await;
    assert!(matches!(
        missing_err,
        Err(ferss_core::ReorderFoldersError::NotFound { folder_id }) if folder_id == missing_id
    ));
    let unchanged_ids: Vec<FolderId> = store
        .list_folders()
        .await?
        .into_iter()
        .map(|f| f.id)
        .collect();
    assert_eq!(unchanged_ids, vec![alpha.id, beta.id, gamma.id]);

    // Valid reorder updates both list_folders() and sidebar_summary().
    let new_order = vec![gamma.id, alpha.id, beta.id];
    store
        .reorder_folders(&new_order, UnixMillis::from_millis(13_000))
        .await?;

    let listed_ids: Vec<FolderId> = store
        .list_folders()
        .await?
        .into_iter()
        .map(|f| f.id)
        .collect();
    assert_eq!(listed_ids, new_order);
    let summary_ids: Vec<FolderId> = store
        .sidebar_summary()
        .await?
        .folders
        .into_iter()
        .map(|f| f.folder.id)
        .collect();
    assert_eq!(summary_ids, new_order);

    let events = store.list_unsynced_events(20).await?;
    assert_eq!(events.len(), initial_events + 1);
    let last_event = events.last().ok_or("missing reorder sync event")?;
    assert_eq!(last_event.entity_type, SyncEntityType::Folder);
    assert_eq!(last_event.entity_id, "folders");
    assert_eq!(last_event.op.op_name(), "reorder_folders");
    assert_eq!(
        last_event.op,
        SyncOp::ReorderFolders {
            folder_ids: new_order,
        }
    );

    // Partial reorder appends omitted active folders cleanly with contiguous sort_order.
    store
        .reorder_folders(&[beta.id, alpha.id], UnixMillis::from_millis(14_000))
        .await?;
    let after_partial = store.list_folders().await?;
    let partial_ids: Vec<FolderId> = after_partial.iter().map(|f| f.id).collect();
    let partial_orders: Vec<i64> = after_partial.iter().map(|f| f.sort_order).collect();
    assert_eq!(partial_ids, vec![beta.id, alpha.id, gamma.id]);
    assert_eq!(partial_orders, vec![0, 1, 2]);
    Ok(())
}

#[tokio::test]
async fn store_stats_tracks_active_feeds_folders_entries_and_unread() -> TestResult {
    let store = Store::open_in_memory().await?;
    assert_eq!(store.stats().await?, ferss_core::StoreStats::default());

    let day_ms: i64 = 86_400_000;
    let now = UnixMillis::from_millis(10 * day_ms);
    let folder_a = store
        .create_folder(FolderName::parse("Alpha")?, now)
        .await?;
    let folder_b = store.create_folder(FolderName::parse("Beta")?, now).await?;
    let (url_a, feed_a) = subscribe(
        &store,
        "https://alpha.example/feed.xml",
        "Alpha Feed",
        Some(folder_a.id),
        now,
    )
    .await?;
    let (url_b, feed_b) = subscribe(
        &store,
        "https://beta.example/feed.xml",
        "Beta Feed",
        Some(folder_b.id),
        now,
    )
    .await?;

    let a_ids = store
        .ingest_entries(&[
            EntrySpec::simple("a1", "A1", "body a1", now.as_millis()).build(&url_a, feed_a.id)?,
            EntrySpec::simple("a2", "A2", "body a2", now.as_millis()).build(&url_a, feed_a.id)?,
        ])
        .await?;
    let _b_ids = store
        .ingest_entries(&[
            EntrySpec::simple("b1", "B1", "body b1", now.as_millis()).build(&url_b, feed_b.id)?
        ])
        .await?;
    store.set_entry_read(a_ids[0], true, now).await?;

    assert_eq!(
        store.stats().await?,
        ferss_core::StoreStats {
            feed_count: 2,
            folder_count: 2,
            entry_count: 3,
            unread_count: 2,
        }
    );

    // Soft-deleted feeds and folders are excluded from aggregate counts.
    store.unsubscribe_feed(feed_b.id, now).await?;
    store.delete_folder(folder_b.id, now).await?;
    assert_eq!(
        store.stats().await?,
        ferss_core::StoreStats {
            feed_count: 1,
            folder_count: 1,
            entry_count: 2,
            unread_count: 1,
        }
    );
    Ok(())
}

#[tokio::test]
async fn purge_feed_removes_content_tombstones_and_search_docs_only_for_target() -> TestResult {
    let store = Store::open_in_memory().await?;
    let day_ms: i64 = 86_400_000;
    let now = UnixMillis::from_millis(200 * day_ms);

    let missing_id = FeedId::new();
    let missing_err = store.purge_feed(missing_id).await;
    assert!(matches!(
        missing_err,
        Err(ferss_core::PurgeFeedError::NotFound { feed_id }) if feed_id == missing_id
    ));

    let (url_a, feed_a) = subscribe(
        &store,
        "https://purge-a.example/feed.xml",
        "Purge A",
        None,
        now,
    )
    .await?;
    let (url_b, feed_b) = subscribe(
        &store,
        "https://purge-b.example/feed.xml",
        "Purge B",
        None,
        now,
    )
    .await?;

    let pruned_a = EntrySpec::simple("pa-old", "Pruned A", "nebula pruned", 10 * day_ms)
        .build(&url_a, feed_a.id)?;
    let live_a = EntrySpec::simple("pa-live", "Live A", "nebula alpha", 190 * day_ms)
        .build(&url_a, feed_a.id)?;
    let live_b = EntrySpec::simple("pb-live", "Live B", "nebula beta", 190 * day_ms)
        .build(&url_b, feed_b.id)?;

    let a_ids = store.ingest_entries(&[pruned_a.clone(), live_a]).await?;
    let b_ids = store.ingest_entries(&[live_b]).await?;
    store.set_entry_read(a_ids[0], true, now).await?;
    let pruned = store
        .prune_read_entries(
            RetentionPolicy {
                max_read_age_days: 90,
                max_read_per_feed: 10,
            },
            now,
        )
        .await?;
    assert_eq!(pruned.entries_pruned, 1);

    let stats = store.purge_feed(feed_a.id).await?;
    assert_eq!(stats.entries_removed, 1);
    assert!(store.feed(feed_a.id).await?.is_none());
    assert!(store.entry(a_ids[1]).await?.is_none());
    assert!(store.feed(feed_b.id).await?.is_some());
    assert!(store.entry(b_ids[0]).await?.is_some());

    // Search index removes target feed entries while keeping other feeds searchable.
    let hits = store
        .search_entries(
            &SearchQuery::parse("nebula")?,
            StreamScope::All,
            ReadFilter::All,
            10,
        )
        .await?;
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].entry.id, b_ids[0]);

    // Soft-deleted feeds are also rejected by purge_feed.
    let second_purge = store.purge_feed(feed_a.id).await;
    assert!(matches!(
        second_purge,
        Err(ferss_core::PurgeFeedError::NotFound { feed_id }) if feed_id == feed_a.id
    ));

    // Tombstones in seen_entry_uids for the purged feed were deleted, so re-ingesting succeeds.
    let (_, resub_a) = subscribe(
        &store,
        "https://purge-a.example/feed.xml",
        "Purge A Again",
        None,
        now,
    )
    .await?;
    let mut reingested_old = pruned_a;
    reingested_old.feed_id = resub_a.id;
    assert_eq!(store.ingest_entries(&[reingested_old]).await?.len(), 1);

    // Purging a feed with zero entries succeeds cleanly without error.
    let (_, empty_feed) = subscribe(
        &store,
        "https://purge-empty.example/feed.xml",
        "Purge Empty",
        None,
        now,
    )
    .await?;
    assert_eq!(store.purge_feed(empty_feed.id).await?.entries_removed, 0);
    assert!(store.feed(empty_feed.id).await?.is_none());
    Ok(())
}

#[tokio::test]
async fn clear_all_entries_empties_entries_tombstones_search_and_resets_validators() -> TestResult {
    let store = Store::open_in_memory().await?;
    let day_ms: i64 = 86_400_000;
    let now = UnixMillis::from_millis(200 * day_ms);

    let folder = store.create_folder(FolderName::parse("Tech")?, now).await?;
    let (url_a, feed_a) = subscribe(
        &store,
        "https://clear-a.example/feed.xml",
        "Clear A",
        Some(folder.id),
        now,
    )
    .await?;
    let (url_b, feed_b) = subscribe(
        &store,
        "https://clear-b.example/feed.xml",
        "Clear B",
        None,
        now,
    )
    .await?;

    store
        .record_poll_success(
            feed_a.id,
            &PollSuccess {
                etag: Some("\"etag-a\"".to_owned()),
                last_modified: Some("Mon, 01 Jan 2026 00:00:00 GMT".to_owned()),
                fetched_at: now,
                next_poll_at: now,
            },
        )
        .await?;

    let old_entry =
        EntrySpec::simple("old", "Old", "comet old", 10 * day_ms).build(&url_a, feed_a.id)?;
    let live_a =
        EntrySpec::simple("la", "Live A", "comet alpha", 190 * day_ms).build(&url_a, feed_a.id)?;
    let live_b =
        EntrySpec::simple("lb", "Live B", "comet beta", 190 * day_ms).build(&url_b, feed_b.id)?;

    let a_ids = store.ingest_entries(&[old_entry.clone(), live_a]).await?;
    let _b_ids = store.ingest_entries(&[live_b]).await?;
    store.set_entry_read(a_ids[0], true, now).await?;
    assert_eq!(
        store
            .prune_read_entries(
                RetentionPolicy {
                    max_read_age_days: 90,
                    max_read_per_feed: 10,
                },
                now,
            )
            .await?
            .entries_pruned,
        1
    );

    let cleared = store.clear_all_entries().await?;
    assert_eq!(cleared.entries_removed, 2);

    assert_eq!(
        store.stats().await?,
        ferss_core::StoreStats {
            feed_count: 2,
            folder_count: 1,
            entry_count: 0,
            unread_count: 0,
        }
    );

    // Search index is emptied.
    assert_eq!(
        store
            .search_entries(
                &SearchQuery::parse("comet")?,
                StreamScope::All,
                ReadFilter::All,
                10,
            )
            .await?,
        []
    );

    // Active feed HTTP validators were cleared so next refresh re-fetches cleanly.
    let after_a = store.feed(feed_a.id).await?.ok_or("feed A missing")?;
    assert_eq!(after_a.etag, None);
    assert_eq!(after_a.last_modified, None);
    assert!(store.folder(folder.id).await?.is_some());

    // Tombstones were cleared so previously pruned entries can be ingested again.
    assert_eq!(store.ingest_entries(&[old_entry]).await?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn triage_rule_crud_soft_delete_and_sync_events_persist() -> TestResult {
    use ferss_core::{
        CompiledRegex, ConfidenceScore, MatchField, NewTriageRule, RulePattern, TriageAction,
        TriageMatcher, TriageRuleUpdate,
    };

    let dir = tempfile::tempdir()?;
    let (t0, t1, t2, t3) = (
        UnixMillis::from_millis(10_000),
        UnixMillis::from_millis(11_000),
        UnixMillis::from_millis(12_000),
        UnixMillis::from_millis(13_000),
    );
    let rule_id = {
        let store = Store::open_local(dir.path()).await?;
        let (_, feed) = subscribe(
            &store,
            "https://triage.example/feed.xml",
            "Triage Feed",
            None,
            t0,
        )
        .await?;
        let kw = NewTriageRule {
            feed_id: Some(feed.id),
            name: RulePattern::parse("Mute Sponsors")?,
            action: TriageAction::Mute,
            matcher: TriageMatcher::Keyword {
                pattern: RulePattern::parse("sponsored")?,
                field: MatchField::Title,
            },
            enabled: true,
        };
        let created = store.create_triage_rule(kw, t0).await?;
        assert_eq!(store.triage_rule(created.id).await?, Some(created.clone()));
        let upd = TriageRuleUpdate {
            name: RulePattern::parse("Highlight Rust")?,
            feed_id: None,
            action: TriageAction::Highlight,
            matcher: TriageMatcher::Regex {
                pattern: CompiledRegex::parse(r"\brust\b")?,
                field: MatchField::Any,
            },
            enabled: true,
        };
        let updated = store.update_triage_rule(created.id, upd, t1).await?;
        assert_eq!(
            (updated.feed_id, updated.action, updated.created_at),
            (None, TriageAction::Highlight, t0)
        );
        assert!(
            !store
                .set_triage_rule_enabled(created.id, false, t2)
                .await?
                .enabled
        );
        let sem = NewTriageRule {
            feed_id: None,
            name: RulePattern::parse("Deep Systems")?,
            action: TriageAction::Highlight,
            matcher: TriageMatcher::Semantic {
                criterion: RulePattern::parse("low-level systems engineering")?,
                threshold: ConfidenceScore::new(0.82)?,
            },
            enabled: true,
        };
        assert!(
            store
                .triage_rule(store.create_triage_rule(sem, t2).await?.id)
                .await?
                .is_some()
        );
        store.delete_triage_rule(created.id, t3).await?;
        created.id
    };

    let reopened = Store::open_local(dir.path()).await?;
    assert!(reopened.triage_rule(rule_id).await?.is_none());
    let rules = reopened.list_triage_rules().await?;
    assert_eq!(rules.len(), 1);
    assert_eq!(rules[0].name.as_str(), "Deep Systems");
    let triage_ops: Vec<&str> = reopened
        .list_unsynced_events(50)
        .await?
        .into_iter()
        .filter(|e| e.entity_type == SyncEntityType::TriageRule)
        .map(|e| e.op.op_name())
        .collect();
    assert_eq!(
        triage_ops,
        vec![
            "upsert_triage_rule",
            "upsert_triage_rule",
            "upsert_triage_rule",
            "upsert_triage_rule",
            "delete_triage_rule",
        ]
    );
    Ok(())
}

#[tokio::test]
async fn triage_rule_rejects_missing_or_deleted_feed() -> TestResult {
    use ferss_core::{
        CreateTriageRuleError, MatchField, NewTriageRule, RulePattern, TriageAction, TriageMatcher,
        TriageRuleUpdate, UpdateTriageRuleError,
    };

    let store = Store::open_in_memory().await?;
    let t0 = UnixMillis::from_millis(10_000);
    let (_, feed) = subscribe(
        &store,
        "https://missing-feed.example/feed.xml",
        "Feed",
        None,
        t0,
    )
    .await?;
    let kw = |name: &str| {
        Ok::<_, ferss_core::ParseRulePatternError>(TriageMatcher::Keyword {
            pattern: RulePattern::parse(name)?,
            field: MatchField::Title,
        })
    };
    let global = store
        .create_triage_rule(
            NewTriageRule {
                feed_id: None,
                name: RulePattern::parse("Global")?,
                action: TriageAction::Mute,
                matcher: kw("ads")?,
                enabled: true,
            },
            t0,
        )
        .await?;

    let missing_feed = FeedId::new();
    let create_missing = store
        .create_triage_rule(
            NewTriageRule {
                feed_id: Some(missing_feed),
                name: RulePattern::parse("Orphan")?,
                action: TriageAction::Mute,
                matcher: kw("ads")?,
                enabled: true,
            },
            t0,
        )
        .await;
    assert!(matches!(
        create_missing,
        Err(CreateTriageRuleError::FeedNotFound { feed_id }) if feed_id == missing_feed
    ));

    store.unsubscribe_feed(feed.id, t0).await?;
    let update_deleted = store
        .update_triage_rule(
            global.id,
            TriageRuleUpdate {
                name: RulePattern::parse("Scoped")?,
                feed_id: Some(feed.id),
                action: TriageAction::Mute,
                matcher: kw("ads")?,
                enabled: true,
            },
            t0,
        )
        .await;
    assert!(matches!(
        update_deleted,
        Err(UpdateTriageRuleError::FeedNotFound { feed_id }) if feed_id == feed.id
    ));
    Ok(())
}

#[tokio::test]
async fn triaged_ingest_filtered_stream_sidebar_count_and_unmute() -> TestResult {
    use ferss_core::{ConfidenceScore, FilterState, TriageDecision};

    let store = Store::open_in_memory().await?;
    let t0 = UnixMillis::from_millis(10_000);
    let (url, feed) = subscribe(
        &store,
        "https://filter.example/feed.xml",
        "Filter Feed",
        None,
        t0,
    )
    .await?;
    let entries = [
        (
            EntrySpec::simple("n1", "Normal Post", "ordinary news", 1_000).build(&url, feed.id)?,
            TriageDecision::normal(),
        ),
        (
            EntrySpec::simple("m1", "Sponsored Post", "buy our sponsor widget", 2_000)
                .build(&url, feed.id)?,
            TriageDecision {
                filter_state: FilterState::Muted,
                relevance_score: Some(ConfidenceScore::new(0.91)?),
                filter_reason: Some("Rule: Sponsored".to_owned()),
            },
        ),
        (
            EntrySpec::simple("h1", "Rust Kernel Post", "great deep dive", 3_000)
                .build(&url, feed.id)?,
            TriageDecision {
                filter_state: FilterState::Highlighted,
                relevance_score: None,
                filter_reason: Some("Rule: Rust".to_owned()),
            },
        ),
    ];
    let ids = store.ingest_triaged_entries(&entries).await?;

    let muted = store.entry(ids[1]).await?.ok_or("muted entry missing")?;
    assert!(muted.read_state.is_read());
    assert_eq!(muted.filter_state, FilterState::Muted);
    assert_eq!(muted.relevance_score, Some(ConfidenceScore::new(0.91)?));
    assert_eq!(muted.filter_reason.as_deref(), Some("Rule: Sponsored"));

    let summary = store.sidebar_summary().await?;
    assert_eq!((summary.total_unread, summary.total_filtered), (2, 1));

    let unread_q = |scope| StreamQuery {
        scope,
        read_filter: ReadFilter::UnreadOnly,
        sort: SortOrder::NewestFirst,
        limit: 20,
        offset: 0,
    };
    let unread_all = store.query_stream(unread_q(StreamScope::All)).await?;
    assert_eq!(unread_all.len(), 2);
    assert!(unread_all.iter().all(|e| e.id != ids[1]));

    // Filtered stream shows muted entries even when UnreadOnly is requested.
    let filtered = store.query_stream(unread_q(StreamScope::Filtered)).await?;
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0].id, ids[1]);

    // Searching within StreamScope::Filtered returns only muted matches.
    let filtered_hits = store
        .search_entries(
            &SearchQuery::parse("post")?,
            StreamScope::Filtered,
            ReadFilter::UnreadOnly,
            20,
        )
        .await?;
    assert_eq!(filtered_hits.len(), 1);
    assert_eq!(filtered_hits[0].entry.id, ids[1]);

    // Unmuting restores Normal + unread and emits MarkUnread + UpdateEntryTriage sync events.
    let events_before = store.list_unsynced_events(100).await?.len();
    store
        .unmute_entry(ids[1], UnixMillis::from_millis(20_000))
        .await?;
    let unmuted = store.entry(ids[1]).await?.ok_or("unmuted entry missing")?;
    assert_eq!(unmuted.filter_state, FilterState::Normal);
    assert_eq!(
        (unmuted.relevance_score, unmuted.filter_reason.as_deref()),
        (None, None)
    );
    assert!(!unmuted.read_state.is_read());

    let after_summary = store.sidebar_summary().await?;
    assert_eq!(
        (after_summary.total_unread, after_summary.total_filtered),
        (3, 0)
    );

    let events_after = store.list_unsynced_events(100).await?;
    assert_eq!(events_after.len(), events_before + 2);
    assert!(matches!(
        events_after[events_before].op,
        SyncOp::MarkUnread { .. }
    ));
    assert!(matches!(
        events_after[events_before + 1].op,
        SyncOp::UpdateEntryTriage {
            filter_state: FilterState::Normal,
            ..
        }
    ));
    Ok(())
}

#[tokio::test]
async fn reader_service_reapply_triage_rules_updates_existing_entries() -> TestResult {
    use std::sync::Arc;

    use ferss_core::{
        FilterState, MatchField, NewTriageRule, ReaderService, RulePattern, TriageAction,
        TriageMatcher,
    };

    let store = Arc::new(Store::open_in_memory().await?);
    let service = ReaderService::with_defaults(Arc::clone(&store))?;
    assert_eq!(
        service.triage_status(),
        ferss_core::ClassifierStatus::Disabled
    );

    let t0 = UnixMillis::from_millis(50_000);
    let (url, feed) = subscribe(
        &store,
        "https://reapply.example/feed.xml",
        "Reapply Feed",
        None,
        t0,
    )
    .await?;
    let ids = store
        .ingest_entries(&[
            EntrySpec::simple("e1", "Sponsored Deals", "discount offer", 1_000)
                .build(&url, feed.id)?,
            EntrySpec::simple("e2", "Rust Async Deep Dive", "futures explained", 2_000)
                .build(&url, feed.id)?,
            EntrySpec::simple("e3", "Regular Note", "nothing special", 3_000)
                .build(&url, feed.id)?,
        ])
        .await?;

    let mute_rule = store
        .create_triage_rule(
            NewTriageRule {
                feed_id: None,
                name: RulePattern::parse("Sponsored")?,
                action: TriageAction::Mute,
                matcher: TriageMatcher::Keyword {
                    pattern: RulePattern::parse("sponsored")?,
                    field: MatchField::Title,
                },
                enabled: true,
            },
            t0,
        )
        .await?;
    store
        .create_triage_rule(
            NewTriageRule {
                feed_id: Some(feed.id),
                name: RulePattern::parse("Rust")?,
                action: TriageAction::Highlight,
                matcher: TriageMatcher::Keyword {
                    pattern: RulePattern::parse("rust")?,
                    field: MatchField::Title,
                },
                enabled: true,
            },
            t0,
        )
        .await?;

    let stats = service.reapply_triage_rules(Some(feed.id), 100).await?;
    assert_eq!(stats.evaluated, 3);
    assert_eq!(stats.muted, 1);
    assert_eq!(stats.highlighted, 1);
    assert_eq!(stats.cleared, 0);

    let e1 = store.entry(ids[0]).await?.ok_or("e1 missing")?;
    assert_eq!(e1.filter_state, FilterState::Muted);
    assert!(e1.read_state.is_read());
    let e2 = store.entry(ids[1]).await?.ok_or("e2 missing")?;
    assert_eq!(e2.filter_state, FilterState::Highlighted);
    assert!(!e2.read_state.is_read());

    // Disabling the mute rule and reapplying clears filter_state without un-reading e1.
    store
        .set_triage_rule_enabled(mute_rule.id, false, t0)
        .await?;
    let cleared_stats = service.reapply_triage_rules(Some(feed.id), 100).await?;
    assert_eq!(cleared_stats.evaluated, 3);
    assert_eq!(cleared_stats.muted, 0);
    assert_eq!(cleared_stats.highlighted, 1);
    assert_eq!(cleared_stats.cleared, 1);

    let e1_after = store.entry(ids[0]).await?.ok_or("e1 missing")?;
    assert_eq!(e1_after.filter_state, FilterState::Normal);
    assert!(e1_after.read_state.is_read());
    Ok(())
}

#[tokio::test]
async fn full_text_mode_round_trips_and_propagates_to_stream_entries() -> TestResult {
    let store = Store::open_in_memory().await?;
    let t0 = UnixMillis::from_millis(1_000);
    let (url, feed) =
        subscribe(&store, "https://modes.example/feed.xml", "Modes", None, t0).await?;
    assert_eq!(feed.full_text_mode, FullTextMode::Manual);

    let uid = EntryUid::derive(&url, EntryIdentity::Guid("mode-prop-1"));
    let inserted = store
        .ingest_entries(&[NewEntry {
            entry_uid: uid,
            feed_id: feed.id,
            guid: Some("mode-prop-1".to_owned()),
            url: Some(ArticleUrl::parse("https://modes.example/posts/1")?),
            title: "Mode propagation".to_owned(),
            author: None,
            summary_html: None,
            content_html: None,
            full_text_html: None,
            plain_text: "hello".to_owned(),
            published_at: t0,
            fetched_at: t0,
        }])
        .await?;
    let entry_id = inserted[0];

    for (step, mode) in [
        (1, FullTextMode::Manual),
        (2, FullTextMode::OnPoll),
        (3, FullTextMode::OnExpand),
    ] {
        let updated = store
            .update_feed(
                feed.id,
                FeedUpdate {
                    custom_title: None,
                    folder_id: None,
                    full_text_mode: mode,
                },
                UnixMillis::from_millis(1_000 + step * 100),
            )
            .await?;
        assert_eq!(updated.full_text_mode, mode);

        let reloaded = store.feed(feed.id).await?.ok_or("updated feed missing")?;
        assert_eq!(reloaded.full_text_mode, mode);

        let entry = store.entry(entry_id).await?.ok_or("entry missing")?;
        assert_eq!(entry.full_text_mode, mode);

        let stream_entries = store
            .query_stream(StreamQuery {
                scope: StreamScope::Feed(feed.id),
                read_filter: ReadFilter::All,
                sort: SortOrder::NewestFirst,
                limit: 10,
                offset: 0,
            })
            .await?;
        assert_eq!(stream_entries.len(), 1);
        assert_eq!(stream_entries[0].full_text_mode, mode);
    }

    Ok(())
}
