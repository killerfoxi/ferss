//! End-to-end Milestone 2 integration tests against an in-process HTTP server.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ferss_core::{
    ArticleUrl, ClassifierStatus, ConfidenceScore, FeedFormat, FeedHttpClient,
    FeedHttpClientConfig, FeedTitle, FeedUrl, FolderId, FullTextMode, NewTriageRule, PollerConfig,
    ReadFilter, ReaderService, RefreshStatus, RetentionPolicy, RulePattern, SearchQuery,
    SemanticScoreError, SemanticScoreFuture, SemanticScorer, SharedFetchCache, SortOrder, Store,
    StreamQuery, StreamScope, SubscribeFailureKind, SubscribeJobId, SubscribeJobStatus,
    SubscribeProgress, SubscribeStage, TriageAction, TriageEngine, TriageMatcher, UnixMillis,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::watch;

#[derive(Clone)]
struct MockResponse {
    status: &'static str,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl MockResponse {
    fn ok(content_type: &str, body: impl Into<Vec<u8>>) -> Self {
        Self {
            status: "200 OK",
            headers: vec![("Content-Type".to_owned(), content_type.to_owned())],
            body: body.into(),
        }
    }

    fn redirect(status: &'static str, location: &str) -> Self {
        Self {
            status,
            headers: vec![("Location".to_owned(), location.to_owned())],
            body: Vec::new(),
        }
    }

    fn with_header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.to_owned(), value.to_owned()));
        self
    }
}

#[derive(Debug, Clone)]
struct RecordedRequest {
    path: String,
    headers: HashMap<String, String>,
}

struct MockServer {
    base_url: String,
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
    shutdown: watch::Sender<bool>,
}

impl MockServer {
    async fn start<F>(handler: F) -> Self
    where
        F: Fn(&RecordedRequest) -> MockResponse + Send + Sync + 'static,
    {
        let Ok(listener) = TcpListener::bind("127.0.0.1:0").await else {
            panic!("failed to bind mock HTTP listener");
        };
        let Ok(addr) = listener.local_addr() else {
            panic!("failed to read mock listener addr");
        };
        let requests = Arc::new(Mutex::new(Vec::new()));
        let req_log = Arc::clone(&requests);
        let handler = Arc::new(handler);
        let (tx, mut rx) = watch::channel(false);

        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = rx.changed() => break,
                    accepted = listener.accept() => {
                        let Ok((mut socket, _)) = accepted else { break };
                        let req_log = Arc::clone(&req_log);
                        let handler = Arc::clone(&handler);
                        tokio::spawn(async move {
                            let mut buf = [0u8; 8192];
                            let Ok(n) = socket.read(&mut buf).await else { return };
                            if n == 0 { return; }
                            let raw = String::from_utf8_lossy(&buf[..n]);
                            let mut lines = raw.split("\r\n");
                            let first = lines.next().unwrap_or("");
                            let path = first.split_whitespace().nth(1).unwrap_or("/").to_owned();
                            let mut headers = HashMap::new();
                            for line in lines {
                                if line.is_empty() { break; }
                                if let Some((k, v)) = line.split_once(':') {
                                    headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
                                }
                            }
                            let recorded = RecordedRequest { path, headers };
                            if let Ok(mut guard) = req_log.lock() {
                                guard.push(recorded.clone());
                            }
                            let resp = handler(&recorded);
                            let mut head = format!(
                                "HTTP/1.1 {}\r\nContent-Length: {}\r\nConnection: close\r\n",
                                resp.status,
                                resp.body.len()
                            );
                            for (k, v) in &resp.headers {
                                head.push_str(k);
                                head.push_str(": ");
                                head.push_str(v);
                                head.push_str("\r\n");
                            }
                            head.push_str("\r\n");
                            let _ = socket.write_all(head.as_bytes()).await;
                            let _ = socket.write_all(&resp.body).await;
                        });
                    }
                }
            }
        });

        Self {
            base_url: format!("http://{addr}"),
            requests,
            shutdown: tx,
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base_url)
    }

    fn recorded(&self) -> Vec<RecordedRequest> {
        self.requests
            .lock()
            .map_or_else(|_| Vec::new(), |guard| guard.clone())
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        let _ = self.shutdown.send(true);
    }
}

async fn make_service(max_body_bytes: usize) -> Arc<ReaderService> {
    let Ok(store) = Store::open_in_memory().await else {
        panic!("in-memory store should open");
    };
    let config = FeedHttpClientConfig {
        user_agent: "ferss-test/0.1".to_owned(),
        timeout: Duration::from_secs(5),
        max_body_bytes,
        max_redirects: 5,
    };
    let Ok(client) = FeedHttpClient::new(config) else {
        panic!("HTTP client should build");
    };
    let poller = PollerConfig {
        default_interval: Duration::from_mins(30),
        max_concurrent_fetches: 4,
        request_timeout: Duration::from_secs(5),
        max_body_bytes,
        prune_interval: Duration::from_secs(3600),
    };
    Arc::new(ReaderService::new(
        Arc::new(store),
        client,
        poller,
        RetentionPolicy::default(),
    ))
}

#[tokio::test]
async fn discovers_direct_rss_atom_and_json_feeds() {
    let rss = r#"<?xml version="1.0" encoding="UTF-8"?>
    <rss version="2.0"><channel><title>Direct RSS</title><link>https://direct-rss.example.com/</link>
      <item><guid>r1</guid><title>RSS Item</title><link>/r1</link>
      <description><![CDATA[<p>Hello</p><script>evil()</script><a href="javascript:bad()">x</a><img src="https://example.com/px.gif" width="1" height="1"><img src="cover.png" alt="ok">]]></description>
      </item></channel></rss>"#;
    let atom = r#"<?xml version="1.0" encoding="UTF-8"?>
    <feed xmlns="http://www.w3.org/2005/Atom"><title>Direct Atom</title><id>urn:atom</id>
      <entry><id>a1</id><title>Atom Item</title><link href="/a1"/><updated>2024-04-01T00:00:00Z</updated><content>Hi Atom</content></entry></feed>"#;
    let json = r#"{"version":"https://jsonfeed.org/version/1.1","title":"Direct JSON","items":[{"id":"j1","title":"JSON Item","content_html":"<p>Hi JSON</p>"}]}"#;

    let server = MockServer::start(move |req| match req.path.as_str() {
        "/rss.xml" => MockResponse::ok("application/rss+xml", rss),
        "/atom.xml" => MockResponse::ok("application/atom+xml", atom),
        "/feed.json" => MockResponse::ok("application/feed+json", json),
        _ => MockResponse::ok("text/plain", "not found"),
    })
    .await;

    let service = make_service(1024 * 1024).await;

    let Ok(d_rss) = service.discover_feeds(&server.url("/rss.xml")).await else {
        panic!("RSS discovery failed");
    };
    assert_eq!(d_rss.len(), 1);
    assert_eq!(d_rss[0].format, FeedFormat::Rss);
    assert_eq!(d_rss[0].title.as_str(), "Direct RSS");

    let Ok(d_atom) = service.discover_feeds(&server.url("/atom.xml")).await else {
        panic!("Atom discovery failed");
    };
    assert_eq!(d_atom.len(), 1);
    assert_eq!(d_atom[0].format, FeedFormat::Atom);

    let Ok(d_json) = service.discover_feeds(&server.url("/feed.json")).await else {
        panic!("JSON discovery failed");
    };
    assert_eq!(d_json.len(), 1);
    assert_eq!(d_json[0].format, FeedFormat::JsonFeed);

    // Subscribe to RSS and confirm metadata sync + sanitization + relative URL resolution.
    let Ok(sub) = service
        .subscribe(d_rss[0].url.clone(), None, None, FullTextMode::Manual)
        .await
    else {
        panic!("subscribe failed");
    };
    assert_eq!(sub.feed.title.as_str(), "Direct RSS");
    assert_eq!(
        sub.feed.site_url.as_ref().map(ArticleUrl::as_str),
        Some("https://direct-rss.example.com/")
    );
    assert_eq!(sub.feed.custom_title, None);
    assert_eq!(sub.feed.display_title(), "Direct RSS");
    assert!(matches!(
        sub.refresh.status,
        RefreshStatus::Updated {
            entries_added: 1,
            ..
        }
    ));

    let Ok(entries) = service
        .store()
        .query_stream(StreamQuery {
            scope: StreamScope::Feed(sub.feed.id),
            read_filter: ReadFilter::All,
            sort: SortOrder::NewestFirst,
            limit: 10,
            offset: 0,
        })
        .await
    else {
        panic!("query_stream failed");
    };
    assert_eq!(entries.len(), 1);
    let body = entries[0]
        .preferred_body_html()
        .map_or("", ferss_core::SanitizedHtml::as_str);
    assert!(!body.contains("<script"));
    assert!(!body.contains("javascript:"));
    assert!(!body.contains("px.gif"));
    assert!(body.contains(r#"target="_blank""#));
    assert!(body.contains(r#"rel="noopener noreferrer""#));
    assert!(body.contains(r#"loading="lazy""#));
    assert!(body.contains(r#"referrerpolicy="no-referrer""#));
    assert!(body.contains(&server.url("/cover.png")));
}

#[tokio::test]
async fn discovers_via_html_links_and_fallback_probing() {
    let rss = r#"<?xml version="1.0"?><rss version="2.0"><channel><title>Discovered RSS</title><item><guid>1</guid><title>One</title></item></channel></rss>"#;
    let atom = r#"<?xml version="1.0"?><feed xmlns="http://www.w3.org/2005/Atom"><title>Discovered Atom</title><id>urn:a</id></feed>"#;
    let page_with_links = r#"<!doctype html><html><head>
        <link rel="alternate" type="application/rss+xml" title="Blog RSS" href="/feeds/main.xml">
        <link rel="alternate" type="application/atom+xml" title="Blog Atom" href="feeds/atom.xml">
    </head><body><p>Welcome</p></body></html>"#;
    let page_without_links = "<!doctype html><html><head><title>Plain</title></head><body><p>No link tags</p></body></html>";

    let server = MockServer::start(move |req| match req.path.as_str() {
        "/blog/" => MockResponse::ok("text/html", page_with_links),
        "/feeds/main.xml" | "/feed" => MockResponse::ok("application/rss+xml", rss),
        "/blog/feeds/atom.xml" | "/atom.xml" => MockResponse::ok("application/atom+xml", atom),
        "/plain/" => MockResponse::ok("text/html", page_without_links),
        _ => MockResponse {
            status: "404 Not Found",
            headers: Vec::new(),
            body: Vec::new(),
        },
    })
    .await;

    let service = make_service(1024 * 1024).await;

    let Ok(linked) = service.discover_feeds(&server.url("/blog/")).await else {
        panic!("link discovery failed");
    };
    assert_eq!(linked.len(), 2);
    assert_eq!(linked[0].title.as_str(), "Blog RSS");
    assert_eq!(linked[0].url.as_str(), server.url("/feeds/main.xml"));
    assert_eq!(linked[1].title.as_str(), "Blog Atom");
    assert_eq!(linked[1].url.as_str(), server.url("/blog/feeds/atom.xml"));

    let Ok(probed) = service.discover_feeds(&server.url("/plain/")).await else {
        panic!("fallback probing failed");
    };
    assert_eq!(probed.len(), 2);
    assert_eq!(probed[0].url.as_str(), server.url("/feed"));
    assert_eq!(probed[1].url.as_str(), server.url("/atom.xml"));
}

async fn start_phased_feed_server(phase: Arc<Mutex<u8>>) -> MockServer {
    let rss = r#"<?xml version="1.0"?><rss version="2.0"><channel><title>Moving Feed</title><item><guid>m1</guid><title>First</title></item></channel></rss>"#;

    MockServer::start(move |req| {
        let step = phase.lock().map_or(0, |g| *g);
        match (req.path.as_str(), step) {
            ("/old.xml", _) => MockResponse::redirect("301 Moved Permanently", "/new.xml"),
            ("/new.xml", 0) => MockResponse::ok("application/rss+xml", rss)
                .with_header("ETag", "\"v1\"")
                .with_header("Last-Modified", "Mon, 01 Jan 2024 00:00:00 GMT"),
            ("/new.xml", 1)
                if req.headers.get("if-none-match").map(String::as_str) == Some("\"v1\"") =>
            {
                MockResponse {
                    status: "304 Not Modified",
                    headers: vec![("ETag".to_owned(), "\"v1\"".to_owned())],
                    body: Vec::new(),
                }
            }
            ("/new.xml", 2) => MockResponse {
                status: "503 Service Unavailable",
                headers: vec![("Retry-After".to_owned(), "7200".to_owned())],
                body: Vec::new(),
            },
            ("/new.xml", _) => MockResponse::ok("application/rss+xml", rss),
            _ => MockResponse {
                status: "404 Not Found",
                headers: Vec::new(),
                body: Vec::new(),
            },
        }
    })
    .await
}

#[tokio::test]
async fn conditional_get_permanent_redirect_backoff_and_recovery() {
    let phase = Arc::new(Mutex::new(0u8));
    let server = start_phased_feed_server(Arc::clone(&phase)).await;

    let service = make_service(1024 * 1024).await;
    let Ok(old_url) = FeedUrl::parse(&server.url("/old.xml")) else {
        panic!("valid URL");
    };

    // Phase 0: 301 permanent redirect + initial 200 with explicit custom_title override.
    let Ok(custom_title) = FeedTitle::parse("My Moving Feed") else {
        panic!("valid custom title");
    };
    let Ok(sub) = service
        .subscribe(old_url, Some(custom_title), None, FullTextMode::Manual)
        .await
    else {
        panic!("subscribe failed");
    };
    let expected_new = server.url("/new.xml");
    assert_eq!(sub.feed.feed_url.as_str(), expected_new);
    assert_eq!(sub.feed.title.as_str(), "Moving Feed");
    assert_eq!(
        sub.feed.custom_title.as_ref().map(FeedTitle::as_str),
        Some("My Moving Feed")
    );
    assert_eq!(sub.feed.display_title(), "My Moving Feed");
    assert_eq!(sub.feed.etag.as_deref(), Some("\"v1\""));
    assert!(matches!(
        sub.refresh.status,
        RefreshStatus::Updated {
            entries_added: 1,
            redirected_to: Some(_),
            ..
        }
    ));

    // Phase 1: conditional GET receives 304.
    if let Ok(mut g) = phase.lock() {
        *g = 1;
    }
    let Ok(r304) = service.refresh_feed(sub.feed.id).await else {
        panic!("304 refresh failed");
    };
    assert!(matches!(r304.status, RefreshStatus::NotModified { .. }));

    // Phase 2: 503 with Retry-After: 7200 schedules >= 2h backoff.
    if let Ok(mut g) = phase.lock() {
        *g = 2;
    }
    let before = UnixMillis::now();
    let Ok(r503) = service.refresh_feed(sub.feed.id).await else {
        panic!("503 refresh failed");
    };
    match r503.status {
        RefreshStatus::Failed { next_poll_at, .. } => {
            assert!(next_poll_at.millis_since(before) >= 7_190_000);
        }
        other => panic!("expected Failed, got {other:?}"),
    }
    let Ok(Some(failing_feed)) = service.store().feed(sub.feed.id).await else {
        panic!("feed should exist");
    };
    assert_eq!(failing_feed.consecutive_failures, 1);
    assert!(failing_feed.last_error.is_some());

    // Phase 3: manual refresh bypasses backoff and resets failure counter on success.
    if let Ok(mut g) = phase.lock() {
        *g = 3;
    }
    let Ok(recovered) = service.refresh_feed(sub.feed.id).await else {
        panic!("recovery refresh failed");
    };
    assert!(matches!(recovered.status, RefreshStatus::Updated { .. }));
    let Ok(Some(healthy_feed)) = service.store().feed(sub.feed.id).await else {
        panic!("feed should exist");
    };
    assert_eq!(healthy_feed.consecutive_failures, 0);
    assert_eq!(healthy_feed.last_error, None);
    assert_eq!(healthy_feed.title.as_str(), "Moving Feed");
    assert_eq!(
        healthy_feed.custom_title.as_ref().map(FeedTitle::as_str),
        Some("My Moving Feed")
    );
    assert_eq!(healthy_feed.display_title(), "My Moving Feed");
    assert!(!server.recorded().is_empty());
}

#[tokio::test]
async fn full_text_extraction_caches_and_updates_tantivy_fts() {
    let server_base = Arc::new(Mutex::new(String::new()));
    let sb = Arc::clone(&server_base);
    let article_html = r"<!doctype html><html><head><title>Deep Dive</title></head><body>
        <nav>Menu Home About Contact</nav>
        <article>
          <h1>Deep Dive into Rust Parsers</h1>
          <p>This article explains deterministic tokenizers and zero-copy parsing strategies in great detail for systems engineers building reliable syndication tools.</p>
          <p>It also introduces the unique keyword chrysanthemumvector so full-text search can prove extraction refreshed Tantivy cleanly.</p>
          <script>alert('xss')</script>
        </article>
        <footer>Copyright 2024</footer>
    </body></html>";

    let server = MockServer::start(move |req| {
        let base = sb.lock().map_or_else(|_| String::new(), |g| g.clone());
        match req.path.as_str() {
            "/feed.xml" => MockResponse::ok(
                "application/rss+xml",
                format!(
                    r#"<?xml version="1.0"?><rss version="2.0"><channel><title>Tech</title>
                    <item><guid>a1</guid><title>Deep Dive</title><link>{base}/article</link><description>Short teaser.</description></item>
                    </channel></rss>"#
                ),
            ),
            "/article" => MockResponse::ok("text/html", article_html),
            _ => MockResponse {
                status: "404 Not Found",
                headers: Vec::new(),
                body: Vec::new(),
            },
        }
    })
    .await;

    if let Ok(mut g) = server_base.lock() {
        *g = server.base_url.clone();
    }

    let service = make_service(1024 * 1024).await;
    let Ok(feed_url) = FeedUrl::parse(&server.url("/feed.xml")) else {
        panic!("valid URL");
    };
    let Ok(sub) = service
        .subscribe(feed_url, None, None, FullTextMode::Manual)
        .await
    else {
        panic!("subscribe failed");
    };

    let Ok(entries) = service
        .store()
        .query_stream(StreamQuery {
            scope: StreamScope::Feed(sub.feed.id),
            read_filter: ReadFilter::All,
            sort: SortOrder::NewestFirst,
            limit: 10,
            offset: 0,
        })
        .await
    else {
        panic!("query failed");
    };
    let entry_id = entries[0].id;
    assert!(entries[0].full_text_html.is_none());

    // Keyword is absent before extraction.
    let Ok(q) = SearchQuery::parse("chrysanthemumvector") else {
        panic!("valid query");
    };
    let Ok(before_hits) = service
        .store()
        .search_entries(&q, StreamScope::All, ReadFilter::All, 10)
        .await
    else {
        panic!("search failed");
    };
    assert_eq!(before_hits, Vec::new());

    // Extract full article on demand.
    let Ok(updated) = service.fetch_entry_full_text(entry_id).await else {
        panic!("full text extraction failed");
    };
    let full = updated
        .full_text_html
        .as_ref()
        .map_or("", ferss_core::SanitizedHtml::as_str);
    assert!(full.contains("chrysanthemumvector"));
    assert!(!full.contains("<script"));

    // Tantivy now finds the newly extracted word.
    let Ok(after_hits) = service
        .store()
        .search_entries(&q, StreamScope::All, ReadFilter::All, 10)
        .await
    else {
        panic!("search after extraction failed");
    };
    assert_eq!(after_hits.len(), 1);
    assert_eq!(after_hits[0].entry.id, entry_id);
}

#[tokio::test]
async fn body_size_cap_rejects_oversized_response() {
    let huge = "x".repeat(4096);
    let server =
        MockServer::start(move |_| MockResponse::ok("application/rss+xml", huge.clone())).await;

    let service = make_service(512).await;
    let Ok(url) = FeedUrl::parse(&server.url("/huge.xml")) else {
        panic!("valid URL");
    };
    let Ok(sub) = service
        .subscribe(url, None, None, FullTextMode::Manual)
        .await
    else {
        panic!("subscribe should still succeed and record fetch failure");
    };
    match sub.refresh.status {
        RefreshStatus::Failed { error, .. } => {
            assert!(error.contains("512"), "unexpected error: {error}");
        }
        other => panic!("expected Failed due to body cap, got {other:?}"),
    }
}

#[tokio::test]
async fn background_tasks_exit_cleanly_on_shutdown_signal() {
    let service = make_service(1024 * 1024).await;
    let (tx, rx) = watch::channel(false);
    let handle = service.spawn_background_tasks(rx);

    let _ = tx.send(true);
    let res = tokio::time::timeout(Duration::from_secs(2), handle).await;
    assert!(res.is_ok(), "background task should exit promptly");
    if let Ok(joined) = res {
        assert!(joined.is_ok());
    }
}

#[derive(Debug)]
struct CountingSemanticScorer {
    calls: AtomicUsize,
}

impl SemanticScorer for CountingSemanticScorer {
    fn status(&self) -> ClassifierStatus {
        ClassifierStatus::LocalCpu {
            model: "counting-encoder".to_owned(),
        }
    }

    fn score_criteria<'a>(
        &'a self,
        _text: &'a str,
        criteria: &'a [&'a str],
    ) -> SemanticScoreFuture<'a, Result<Vec<ConfidenceScore>, SemanticScoreError>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let score = ConfidenceScore::new(0.85).unwrap_or_default();
        let scores = vec![score; criteria.len()];
        Box::pin(async move { Ok(scores) })
    }
}

#[tokio::test]
async fn refresh_skips_semantic_triage_for_already_seen_entries()
-> Result<(), Box<dyn std::error::Error>> {
    let rss = r#"<?xml version="1.0"?><rss version="2.0"><channel><title>Dedup Feed</title>
        <item><guid>d1</guid><title>First Post</title><description>Body one</description></item>
        <item><guid>d2</guid><title>Second Post</title><description>Body two</description></item>
        <item><guid>d1</guid><title>First Post Duplicate</title><description>Dup</description></item>
    </channel></rss>"#;
    let server = MockServer::start(move |_| MockResponse::ok("application/rss+xml", rss)).await;

    let store = Arc::new(Store::open_in_memory().await?);
    let scorer = Arc::new(CountingSemanticScorer {
        calls: AtomicUsize::new(0),
    });
    let triage = Arc::new(TriageEngine::with_semantic_scorer(
        Arc::clone(&scorer) as Arc<dyn SemanticScorer>
    ));
    let client = FeedHttpClient::new(FeedHttpClientConfig {
        user_agent: "ferss-test/0.1".to_owned(),
        timeout: Duration::from_secs(5),
        max_body_bytes: 1024 * 1024,
        max_redirects: 5,
    })?;
    let service = ReaderService::new(
        store,
        client,
        PollerConfig::default(),
        RetentionPolicy::default(),
    )
    .with_triage(triage);

    service
        .store()
        .create_triage_rule(
            NewTriageRule {
                feed_id: None,
                name: RulePattern::parse("Tech")?,
                action: TriageAction::Highlight,
                matcher: TriageMatcher::Semantic {
                    criterion: RulePattern::parse("technology")?,
                    threshold: ConfidenceScore::new(0.70)?,
                },
                enabled: true,
            },
            UnixMillis::now(),
        )
        .await?;

    let feed_url = FeedUrl::parse(&server.url("/feed.xml"))?;
    let sub = service
        .subscribe(feed_url, None, None, FullTextMode::Manual)
        .await?;
    assert!(matches!(
        sub.refresh.status,
        RefreshStatus::Updated {
            entries_added: 2,
            ..
        }
    ));
    // Only the 2 unique entries should be classified (not the intra-payload duplicate).
    assert_eq!(scorer.calls.load(Ordering::SeqCst), 2);

    // Second HTTP 200 refresh with unchanged entries must invoke the scorer 0 additional times.
    let second = service.refresh_feed(sub.feed.id).await?;
    assert!(matches!(
        second.status,
        RefreshStatus::Updated {
            entries_added: 0,
            ..
        }
    ));
    assert_eq!(scorer.calls.load(Ordering::SeqCst), 2);
    Ok(())
}

fn assert_stage_items(events: &[SubscribeProgress], stage: SubscribeStage, expected_total: usize) {
    let items: Vec<_> = events.iter().filter(|e| e.stage == stage).collect();
    assert_eq!(
        items.len(),
        expected_total,
        "stage {stage:?} count mismatch"
    );
    for (idx, item) in items.iter().enumerate() {
        assert_eq!(
            (item.current, item.total),
            (Some(idx + 1), Some(expected_total))
        );
    }
}

#[tokio::test]
async fn subscribe_with_progress_emits_monotonic_stages_with_rules_and_full_text()
-> Result<(), Box<dyn std::error::Error>> {
    let base_holder = Arc::new(std::sync::OnceLock::<String>::new());
    let base_ref = Arc::clone(&base_holder);
    let article_html = r"<!doctype html><html><head><title>Article</title></head><body>
        <article><h1>Full Article</h1>
        <p>This is a full-length article body extracted by Readability for subscribe progress testing across multiple entries.</p>
        <p>Adding a second substantial paragraph ensures extraction succeeds consistently during automated test runs.</p>
        </article></body></html>";

    let server = MockServer::start(move |req| {
        let base = base_ref.get().map_or("", String::as_str);
        match req.path.as_str() {
            "/feed.xml" => MockResponse::ok(
                "application/rss+xml",
                format!(
                    r#"<?xml version="1.0"?><rss version="2.0"><channel><title>Progress Feed</title>
                    <item><guid>p1</guid><title>Rust One</title><link>{base}/a1</link><description>First</description></item>
                    <item><guid>p2</guid><title>Rust Two</title><link>{base}/a2</link><description>Second</description></item>
                    </channel></rss>"#
                ),
            ),
            "/a1" | "/a2" => MockResponse::ok("text/html", article_html),
            _ => MockResponse {
                status: "404 Not Found",
                headers: Vec::new(),
                body: Vec::new(),
            },
        }
    })
    .await;
    let _ = base_holder.set(server.base_url.clone());

    let service = make_service(1024 * 1024).await;
    service
        .store()
        .create_triage_rule(
            NewTriageRule {
                feed_id: None,
                name: RulePattern::parse("Rust")?,
                action: TriageAction::Highlight,
                matcher: TriageMatcher::Keyword {
                    pattern: RulePattern::parse("rust")?,
                    field: ferss_core::MatchField::Title,
                },
                enabled: true,
            },
            UnixMillis::now(),
        )
        .await?;

    let mut events: Vec<SubscribeProgress> = Vec::new();
    let feed_url = FeedUrl::parse(&server.url("/feed.xml"))?;
    let outcome = service
        .subscribe_with_progress(feed_url, None, None, FullTextMode::OnPoll, |progress| {
            events.push(progress);
        })
        .await?;
    assert!(matches!(
        outcome.refresh.status,
        RefreshStatus::Updated {
            entries_added: 2,
            full_text_extracted: 2,
            ..
        }
    ));

    for pair in events.windows(2) {
        assert!(pair[1].percent >= pair[0].percent, "regressed: {pair:?}");
        assert!(pair[1].stage >= pair[0].stage, "regressed: {pair:?}");
    }
    assert_eq!(
        events.first().map(|e| (e.stage, e.percent)),
        Some((SubscribeStage::Saving, 5))
    );
    assert_eq!(
        events.last().map(|e| (e.stage, e.percent)),
        Some((SubscribeStage::Completed, 100))
    );
    assert_stage_items(&events, SubscribeStage::Classifying, 2);
    assert_stage_items(&events, SubscribeStage::ExtractingFullText, 2);
    assert!(
        events
            .iter()
            .filter(|e| e.stage == SubscribeStage::Classifying)
            .all(|e| e.percent <= 72)
    );
    assert_eq!(
        events
            .iter()
            .find(|e| e.stage == SubscribeStage::SavingEntries)
            .map(|e| e.percent),
        Some(75)
    );
    assert_eq!(
        events
            .iter()
            .rfind(|e| e.stage == SubscribeStage::ExtractingFullText)
            .map(|e| e.percent),
        Some(98)
    );
    Ok(())
}

#[tokio::test]
async fn subscribe_with_progress_skips_classification_and_extraction_in_manual_mode()
-> Result<(), Box<dyn std::error::Error>> {
    let rss = r#"<?xml version="1.0"?><rss version="2.0"><channel><title>Manual Feed</title>
        <item><guid>m1</guid><title>One</title><description>Body</description></item>
    </channel></rss>"#;
    let server = MockServer::start(move |_| MockResponse::ok("application/rss+xml", rss)).await;
    let manual_service = make_service(1024 * 1024).await;
    let mut manual_events: Vec<SubscribeProgress> = Vec::new();
    let feed_url_manual = FeedUrl::parse(&server.url("/feed.xml"))?;
    manual_service
        .subscribe_with_progress(
            feed_url_manual,
            None,
            None,
            FullTextMode::Manual,
            |progress| manual_events.push(progress),
        )
        .await?;
    let stages: Vec<_> = manual_events.iter().map(|e| (e.stage, e.percent)).collect();
    assert_eq!(
        stages,
        vec![
            (SubscribeStage::Saving, 5),
            (SubscribeStage::Fetching, 15),
            (SubscribeStage::Parsing, 28),
            (SubscribeStage::SavingEntries, 92),
            (SubscribeStage::Completed, 100),
        ]
    );
    Ok(())
}

#[tokio::test]
async fn start_subscribe_job_lifecycle_and_error_kinds() -> Result<(), Box<dyn std::error::Error>> {
    let rss = r#"<?xml version="1.0"?><rss version="2.0"><channel><title>Job Feed</title>
        <item><guid>j1</guid><title>One</title></item>
        <item><guid>j2</guid><title>Two</title></item>
    </channel></rss>"#;
    let server = MockServer::start(move |_| MockResponse::ok("application/rss+xml", rss)).await;
    let service = make_service(1024 * 1024).await;

    assert_eq!(service.subscribe_job_status(SubscribeJobId::new()), None);

    let url = FeedUrl::parse(&server.url("/job.xml"))?;
    let initial = service.start_subscribe_job(url.clone(), None, None, FullTextMode::Manual);
    assert!(matches!(
        initial.status,
        SubscribeJobStatus::Running {
            progress: SubscribeProgress {
                stage: SubscribeStage::Saving,
                percent: 5,
                ..
            }
        }
    ));

    let mut completed = None;
    for _ in 0..80 {
        if let Some(snap) = service.subscribe_job_status(initial.job_id)
            && let SubscribeJobStatus::Completed {
                entries_added,
                full_text_extracted,
                fetch_error,
                progress,
                ..
            } = snap.status
        {
            assert_eq!(entries_added, 2);
            assert_eq!(full_text_extracted, 0);
            assert_eq!(fetch_error, None);
            assert_eq!(progress.percent, 100);
            completed = Some(());
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert!(completed.is_some(), "subscribe job should complete");

    // Duplicate URL finishes with Conflict.
    let dup = service.start_subscribe_job(url.clone(), None, None, FullTextMode::Manual);
    let mut dup_failed = false;
    for _ in 0..80 {
        if let Some(snap) = service.subscribe_job_status(dup.job_id)
            && let SubscribeJobStatus::Failed { kind, progress, .. } = snap.status
        {
            assert_eq!(kind, SubscribeFailureKind::Conflict);
            assert_eq!(progress.stage, SubscribeStage::Failed);
            dup_failed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert!(
        dup_failed,
        "duplicate subscribe job should fail with Conflict"
    );

    // Missing folder finishes with NotFound.
    let other_url = FeedUrl::parse(&server.url("/other.xml"))?;
    let missing_folder =
        service.start_subscribe_job(other_url, None, Some(FolderId::new()), FullTextMode::Manual);
    let mut folder_failed = false;
    for _ in 0..80 {
        if let Some(snap) = service.subscribe_job_status(missing_folder.job_id)
            && let SubscribeJobStatus::Failed { kind, .. } = snap.status
        {
            assert_eq!(kind, SubscribeFailureKind::NotFound);
            folder_failed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert!(
        folder_failed,
        "missing folder job should fail with NotFound"
    );
    Ok(())
}

#[derive(Debug)]
struct RecordingClauseScorer {
    scored_pairs: Mutex<Vec<String>>,
}

impl SemanticScorer for RecordingClauseScorer {
    fn status(&self) -> ClassifierStatus {
        ClassifierStatus::LocalCpu {
            model: "shared-test-model".to_owned(),
        }
    }

    fn score_criteria<'a>(
        &'a self,
        _text: &'a str,
        criteria: &'a [&'a str],
    ) -> SemanticScoreFuture<'a, Result<Vec<ConfidenceScore>, SemanticScoreError>> {
        if let Ok(mut guard) = self.scored_pairs.lock() {
            for clause in criteria {
                guard.push((*clause).to_owned());
            }
        }
        let score = ConfidenceScore::new(0.90).unwrap_or_default();
        let scores = vec![score; criteria.len()];
        Box::pin(async move { Ok(scores) })
    }
}

async fn start_shared_content_server() -> (MockServer, Arc<std::sync::OnceLock<String>>) {
    let base_holder = Arc::new(std::sync::OnceLock::<String>::new());
    let base_ref = Arc::clone(&base_holder);
    let article_html = r"<!doctype html><html><head><title>Shared Article</title></head><body>
        <article><h1>Shared Article Title</h1>
        <p>This substantial article body is fetched once and extracted by Readability for multiple isolated users sharing one fetch cache.</p>
        <p>A second paragraph provides enough content length so extraction succeeds deterministically across test runs.</p>
        </article></body></html>";

    let server = MockServer::start(move |req| {
        let base = base_ref.get().map_or("", String::as_str);
        match req.path.as_str() {
            "/shared.xml" => MockResponse::ok(
                "application/rss+xml",
                format!(
                    r#"<?xml version="1.0"?><rss version="2.0"><channel><title>Shared Feed</title>
                    <item><guid>s1</guid><title>Shared Post</title><link>{base}/article/1</link><description>Short summary</description></item>
                    </channel></rss>"#
                ),
            )
            .with_header("ETag", "\"shared-v1\""),
            "/article/1" => MockResponse::ok("text/html", article_html),
            _ => MockResponse {
                status: "404 Not Found",
                headers: Vec::new(),
                body: Vec::new(),
            },
        }
    })
    .await;
    let _ = base_holder.set(server.base_url.clone());
    (server, base_holder)
}

async fn make_shared_test_service(
    client: FeedHttpClient,
    fetch_cache: Arc<SharedFetchCache>,
    triage: Arc<TriageEngine>,
) -> Result<Arc<ReaderService>, Box<dyn std::error::Error>> {
    let service = Arc::new(
        ReaderService::new(
            Arc::new(Store::open_in_memory().await?),
            client,
            PollerConfig::default(),
            RetentionPolicy::default(),
        )
        .with_fetch_cache(fetch_cache)
        .with_triage(triage),
    );
    service
        .store()
        .create_triage_rule(
            NewTriageRule {
                feed_id: None,
                name: RulePattern::parse("Rust")?,
                action: TriageAction::Highlight,
                matcher: TriageMatcher::Semantic {
                    criterion: RulePattern::parse("systems programming")?,
                    threshold: ConfidenceScore::new(0.75)?,
                },
                enabled: true,
            },
            UnixMillis::now(),
        )
        .await?;
    Ok(service)
}

async fn first_entry_id(
    service: &ReaderService,
    feed_id: ferss_core::FeedId,
) -> Result<ferss_core::EntryId, Box<dyn std::error::Error>> {
    Ok(service
        .store()
        .query_stream(StreamQuery {
            scope: StreamScope::Feed(feed_id),
            read_filter: ReadFilter::All,
            sort: SortOrder::NewestFirst,
            limit: 10,
            offset: 0,
        })
        .await?[0]
        .id)
}

#[tokio::test]
async fn shared_fetch_and_score_caches_deduplicate_across_isolated_users()
-> Result<(), Box<dyn std::error::Error>> {
    let (server, _base_holder) = start_shared_content_server().await;
    let shared_cache = Arc::new(SharedFetchCache::new());
    let scorer = Arc::new(RecordingClauseScorer {
        scored_pairs: Mutex::new(Vec::new()),
    });
    let shared_triage = Arc::new(TriageEngine::with_semantic_scorer(
        Arc::clone(&scorer) as Arc<dyn SemanticScorer>
    ));
    let client = FeedHttpClient::new(FeedHttpClientConfig {
        user_agent: "ferss-test/0.1".to_owned(),
        timeout: Duration::from_secs(5),
        max_body_bytes: 1024 * 1024,
        max_redirects: 5,
    })?;

    let user_a = make_shared_test_service(
        client.clone(),
        Arc::clone(&shared_cache),
        Arc::clone(&shared_triage),
    )
    .await?;
    let user_b = make_shared_test_service(client, shared_cache, shared_triage).await?;

    let feed_url = FeedUrl::parse(&server.url("/shared.xml"))?;
    let sub_a = user_a
        .subscribe(feed_url.clone(), None, None, FullTextMode::Manual)
        .await?;
    let sub_b = user_b
        .subscribe(feed_url, None, None, FullTextMode::Manual)
        .await?;
    assert!(matches!(
        sub_a.refresh.status,
        RefreshStatus::Updated {
            entries_added: 1,
            ..
        }
    ));
    assert!(matches!(
        sub_b.refresh.status,
        RefreshStatus::Updated {
            entries_added: 1,
            ..
        }
    ));

    // Upstream feed HTTP endpoint hit only once; semantic scorer called only once for the clause.
    assert_eq!(
        server
            .recorded()
            .into_iter()
            .filter(|r| r.path == "/shared.xml")
            .count(),
        1
    );
    assert_eq!(
        *scorer
            .scored_pairs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
        vec!["systems programming".to_owned()]
    );

    // Refreshing all feeds when ETag matches returns NotModified with zero HTTP traffic.
    let outcomes = user_b.refresh_all_feeds().await?;
    assert_eq!(outcomes.len(), 1);
    assert!(matches!(
        outcomes[0].status,
        RefreshStatus::NotModified { .. }
    ));
    assert_eq!(
        server
            .recorded()
            .into_iter()
            .filter(|r| r.path == "/shared.xml")
            .count(),
        1
    );

    // Fetching full text for the same article across both users hits the article endpoint once.
    let full_a = user_a
        .fetch_entry_full_text(first_entry_id(&user_a, sub_a.feed.id).await?)
        .await?;
    let full_b = user_b
        .fetch_entry_full_text(first_entry_id(&user_b, sub_b.feed.id).await?)
        .await?;
    assert!(
        full_a
            .full_text_html
            .as_ref()
            .is_some_and(|html| html.as_str().contains("Readability"))
    );
    assert_eq!(full_a.full_text_html, full_b.full_text_html);
    assert_eq!(
        server
            .recorded()
            .into_iter()
            .filter(|r| r.path == "/article/1")
            .count(),
        1
    );
    Ok(())
}
