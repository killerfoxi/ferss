//! CLI subcommand implementations for `ferss`.

use std::borrow::Cow;
use std::collections::HashMap;
use std::io::{self, BufRead, IsTerminal, Write};
use std::sync::Arc;

use color_eyre::eyre::{Result, WrapErr, bail};
use ferss_core::{
    FeedHttpClient, FeedHttpClientConfig, FeedId, FeedUrl, FolderName, ReadFilter, ReaderService,
    RefreshOutcome, RefreshStatus, SearchQuery, Store, StreamScope, UnixMillis,
};
use ferss_web::{AuthMode, UserStoreManager, WebState, hash_password};
use tokio::net::TcpListener;
use tokio::sync::watch;

use crate::config::ResolvedConfig;

async fn open_service(resolved: &ResolvedConfig) -> Result<Arc<ReaderService>> {
    let store = Arc::new(
        Store::open_local(&resolved.data_dir)
            .await
            .wrap_err_with(|| format!("failed to open store at {}", resolved.data_dir.display()))?,
    );
    let poller_config = resolved.poller_config();
    let client = FeedHttpClient::new(FeedHttpClientConfig {
        timeout: poller_config.request_timeout,
        max_body_bytes: poller_config.max_body_bytes,
        ..FeedHttpClientConfig::default()
    })
    .wrap_err("failed to build HTTP client")?;
    Ok(Arc::new(ReaderService::new(
        store,
        client,
        poller_config,
        resolved.retention_policy(),
    )))
}

/// Starts the HTTP server, background poller, and retention pruner until Ctrl+C or SIGTERM.
pub async fn serve(resolved: ResolvedConfig) -> Result<()> {
    if let Some(warning) = resolved.non_loopback_auth_warning() {
        tracing::warn!(bind = %resolved.app.server.bind, "{warning}");
    }

    let listener = TcpListener::bind(resolved.socket_addr())
        .await
        .wrap_err_with(|| format!("failed to bind {}", resolved.socket_addr()))?;
    let local_addr = listener
        .local_addr()
        .wrap_err("failed to determine bound socket address")?;

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let web_config = resolved.web_config();
    let auth_mode_label = match &web_config.auth {
        AuthMode::None => "none",
        AuthMode::Password(_) => "password",
        AuthMode::TrustedProxy(_) => "trusted_proxy",
    };

    let (state, bg_handle) = match &web_config.auth {
        AuthMode::TrustedProxy(_) => {
            let users_root = resolved.data_dir.join("users");
            let manager = Arc::new(
                UserStoreManager::new(
                    users_root,
                    resolved.poller_config(),
                    resolved.retention_policy(),
                )
                .wrap_err("failed to initialize multi-user store manager")?,
            );
            let bg = manager.spawn_background_tasks(shutdown_rx.clone());
            let state = Arc::new(WebState::new_multi_user(manager, web_config));
            (state, bg)
        }
        AuthMode::None | AuthMode::Password(_) => {
            let service = open_service(&resolved).await?;
            let bg = service.spawn_background_tasks(shutdown_rx.clone());
            let state = Arc::new(WebState::new(service, web_config));
            (state, bg)
        }
    };

    tokio::spawn(async move {
        wait_for_termination_signal().await;
        tracing::info!("shutdown signal received, stopping ferss");
        // Ignoring SendError: receiver already dropped during shutdown.
        let _ = shutdown_tx.send(true);
    });

    println!("ferss listening on http://{local_addr}");
    tracing::info!(
        addr = %local_addr,
        data_dir = %resolved.data_dir.display(),
        auth_mode = auth_mode_label,
        "server started"
    );

    ferss_web::serve(listener, state, shutdown_rx)
        .await
        .wrap_err("HTTP server exited with an error")?;
    // Background loop observes the same shutdown signal and exits promptly.
    if let Err(err) = bg_handle.await {
        tracing::warn!(error = %err, "background poller task ended abnormally");
    }
    Ok(())
}

/// Discovers feeds from `url` and subscribes to the selected candidate.
pub async fn add(
    resolved: ResolvedConfig,
    url: &str,
    folder: Option<&str>,
    full_text: bool,
    pick: Option<usize>,
) -> Result<()> {
    let service = open_service(&resolved).await?;
    let candidates = service
        .discover_feeds(url)
        .await
        .wrap_err_with(|| format!("failed to discover feeds from '{url}'"))?;

    if candidates.is_empty() {
        bail!("no RSS, Atom, or JSON feeds found at '{url}'");
    }

    let count = candidates.len();
    let selected = match pick {
        Some(index) => index
            .checked_sub(1)
            .and_then(|i| candidates.into_iter().nth(i))
            .ok_or_else(|| {
                color_eyre::eyre::eyre!("--pick {index} is out of range (expected 1..={count})")
            })?,
        None if count == 1 => candidates
            .into_iter()
            .next()
            .ok_or_else(|| color_eyre::eyre::eyre!("discovered candidate missing"))?,
        None => {
            println!("Multiple feeds discovered at '{url}':");
            for (idx, cand) in candidates.iter().enumerate() {
                println!(
                    "  ({}) {} — {} [{}]",
                    idx + 1,
                    cand.title.as_str(),
                    cand.url.as_str(),
                    cand.format.as_str()
                );
            }
            bail!("re-run with `--pick <N>` to subscribe to one of the candidates above");
        }
    };

    let folder_id = match folder {
        Some(raw_name) => {
            let parsed_name = FolderName::parse(raw_name)
                .wrap_err_with(|| format!("invalid folder name '{raw_name}'"))?;
            let existing = service
                .store()
                .list_folders()
                .await
                .wrap_err("failed to list existing folders")?;
            if let Some(found) = existing
                .into_iter()
                .find(|f| f.name.as_str() == parsed_name.as_str())
            {
                Some(found.id)
            } else {
                let created = service
                    .store()
                    .create_folder(parsed_name, UnixMillis::now())
                    .await
                    .wrap_err_with(|| format!("failed to create folder '{raw_name}'"))?;
                Some(created.id)
            }
        }
        None => None,
    };

    let outcome = service
        .subscribe(selected.url, None, folder_id, full_text)
        .await
        .wrap_err("failed to subscribe to feed")?;

    println!(
        "Subscribed: {} ({})",
        outcome.feed.display_title(),
        outcome.feed.feed_url.as_str()
    );
    match outcome.refresh.status {
        RefreshStatus::Updated { entries_added, .. } => {
            println!("Entries added: {entries_added}");
        }
        RefreshStatus::NotModified { .. } => {
            println!("Entries added: 0 (not modified)");
        }
        RefreshStatus::Failed { error, .. } => {
            eprintln!("Initial fetch failed: {error}");
        }
    }
    Ok(())
}

/// Refreshes a single feed (by `FeedId` or URL) or all subscribed feeds.
pub async fn refresh(resolved: ResolvedConfig, target: Option<&str>) -> Result<()> {
    let service = open_service(&resolved).await?;
    let feeds = service
        .store()
        .list_feeds()
        .await
        .wrap_err("failed to list feeds")?;
    let titles: HashMap<FeedId, String> = feeds
        .iter()
        .map(|f| (f.id, f.display_title().to_owned()))
        .collect();

    if let Some(raw_target) = target {
        let matched = if let Ok(id) = raw_target.parse::<FeedId>() {
            feeds.iter().find(|f| f.id == id)
        } else {
            let normalized = FeedUrl::parse_user_input(raw_target)
                .wrap_err_with(|| format!("'{raw_target}' is neither a valid feed ID nor URL"))?;
            feeds.iter().find(|f| f.feed_url == normalized)
        };
        let Some(feed) = matched else {
            bail!("no subscribed feed matched '{raw_target}'");
        };
        let outcome = service
            .refresh_feed(feed.id)
            .await
            .wrap_err_with(|| format!("failed to refresh feed {}", feed.id))?;
        print_refresh_outcome(&outcome, &titles);
        return Ok(());
    }

    if feeds.is_empty() {
        println!("No feeds subscribed.");
        return Ok(());
    }

    let outcomes = service
        .refresh_all_feeds()
        .await
        .wrap_err("failed to refresh feeds")?;
    for outcome in outcomes {
        print_refresh_outcome(&outcome, &titles);
    }
    Ok(())
}

/// Queries the embedded Tantivy FTS index and prints ranked results.
pub async fn search(resolved: ResolvedConfig, query: &str, limit: u32, unread: bool) -> Result<()> {
    let store = Store::open_local(&resolved.data_dir)
        .await
        .wrap_err_with(|| format!("failed to open store at {}", resolved.data_dir.display()))?;
    let parsed = SearchQuery::parse(query).wrap_err("search query must not be empty")?;
    let filter = if unread {
        ReadFilter::UnreadOnly
    } else {
        ReadFilter::All
    };
    let hits = store
        .search_entries(&parsed, StreamScope::All, filter, limit)
        .await
        .wrap_err("search query failed")?;

    if hits.is_empty() {
        println!("No matching entries.");
        return Ok(());
    }

    for hit in hits {
        let entry = hit.entry;
        let state = if entry.read_state.is_read() {
            "read"
        } else {
            "unread"
        };
        let url = entry
            .url
            .as_ref()
            .map_or("(no url)", ferss_core::ArticleUrl::as_str);
        println!(
            "[{state}] {} — {} ({url})",
            entry.title,
            entry.feed_title.as_str()
        );
    }
    Ok(())
}

/// Reads a password from stdin and prints its Argon2id PHC hash to stdout.
pub fn hash_password_cmd() -> Result<()> {
    let stdin = io::stdin();
    if stdin.is_terminal() {
        let mut stderr = io::stderr();
        write!(stderr, "Password: ").wrap_err("failed to write prompt")?;
        stderr.flush().wrap_err("failed to flush prompt")?;
    }

    let mut line = String::new();
    stdin
        .lock()
        .read_line(&mut line)
        .wrap_err("failed to read password from stdin")?;
    let password = line.trim_end_matches(['\r', '\n']);
    let hash = hash_password(password).wrap_err("failed to hash password")?;
    println!("{hash}");
    Ok(())
}

fn print_refresh_outcome(outcome: &RefreshOutcome, titles: &HashMap<FeedId, String>) {
    let label = titles.get(&outcome.feed_id).map_or_else(
        || Cow::Owned(outcome.feed_id.to_string()),
        |title| Cow::Borrowed(title.as_str()),
    );
    match &outcome.status {
        RefreshStatus::Updated { entries_added, .. } => {
            println!("updated: {label} (+{entries_added})");
        }
        RefreshStatus::NotModified { .. } => {
            println!("not modified: {label}");
        }
        RefreshStatus::Failed { error, .. } => {
            eprintln!("failed: {label} — {error}");
        }
    }
}

async fn wait_for_termination_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let sigterm = signal(SignalKind::terminate());
        match sigterm {
            Ok(mut term) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = term.recv() => {}
                }
            }
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
