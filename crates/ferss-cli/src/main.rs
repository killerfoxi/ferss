//! Thin CLI entry point for `ferss`.

#[cfg(target_env = "musl")]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

mod commands;
mod config;

use std::net::IpAddr;
use std::path::PathBuf;

use clap::{Args, Parser, Subcommand};
use color_eyre::eyre::{Result, WrapErr};
use ferss_core::FullTextMode;
use tracing_subscriber::EnvFilter;

use config::{CliOverrides, EnvOverrides, ResolvedConfig, default_xdg_paths, load_config};

#[derive(Debug, Parser)]
#[command(
    name = "ferss",
    version,
    about = "A fast, local-first Google Reader replica in Rust"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Run the web UI server and background feed poller.
    Serve {
        /// IP address to bind (overrides `FERSS_BIND` and `config.toml`).
        #[arg(long)]
        bind: Option<IpAddr>,
        /// TCP port to listen on (overrides `FERSS_PORT` and `config.toml`).
        #[arg(long)]
        port: Option<u16>,
        #[command(flatten)]
        paths: PathArgs,
    },
    /// Discover and subscribe to a feed from any website or feed URL.
    Add {
        /// Website or direct RSS/Atom/JSON Feed URL.
        url: String,
        /// Optional folder name (reused if it exists, otherwise created).
        #[arg(long)]
        folder: Option<String>,
        /// Full-text Readability extraction mode (`manual`, `on_expand`, or `on_poll`).
        #[arg(long, value_name = "MODE", conflicts_with = "full_text")]
        full_text_mode: Option<FullTextMode>,
        /// Shorthand for `--full-text-mode on_poll` (auto-extract full article text on future polls).
        #[arg(long)]
        full_text: bool,
        /// 1-based candidate index when multiple feeds are discovered.
        #[arg(long)]
        pick: Option<usize>,
        #[command(flatten)]
        paths: PathArgs,
    },
    /// Trigger an immediate feed refresh.
    Refresh {
        /// Optional feed ID or feed URL; refreshes all feeds when omitted.
        target: Option<String>,
        #[command(flatten)]
        paths: PathArgs,
    },
    /// Query the embedded Tantivy full-text search index.
    Search {
        /// Free-text search query.
        query: String,
        /// Maximum number of results to print.
        #[arg(long, default_value_t = 20)]
        limit: u32,
        /// Show only unread entries.
        #[arg(long)]
        unread: bool,
        #[command(flatten)]
        paths: PathArgs,
    },
    /// Manage local ML triage classifier models.
    Models {
        #[command(subcommand)]
        action: ModelsCommand,
    },
    /// Read a password from stdin and output an Argon2id PHC hash for `config.toml`.
    HashPassword,
}

#[derive(Debug, Subcommand)]
enum ModelsCommand {
    /// Download a Hugging Face model into `<data_dir>/models/`.
    Pull {
        /// Optional Hugging Face `<org>/<name>` model ID (defaults to configured model).
        model: Option<String>,
        #[command(flatten)]
        paths: PathArgs,
    },
    /// List installed local ML models under `<data_dir>/models/`.
    List {
        #[command(flatten)]
        paths: PathArgs,
    },
}

#[derive(Debug, Args)]
struct PathArgs {
    /// Override the data directory containing `ferss.db` and `fts/`.
    #[arg(long)]
    data_dir: Option<PathBuf>,
    /// Override the path to `config.toml`.
    #[arg(long)]
    config: Option<PathBuf>,
}

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .init();
}

fn load_for_cli(
    bind: Option<IpAddr>,
    port: Option<u16>,
    paths: PathArgs,
) -> Result<ResolvedConfig> {
    let env = EnvOverrides::from_env();
    let defaults = default_xdg_paths();
    load_config(
        &CliOverrides {
            bind,
            port,
            data_dir: paths.data_dir,
            config: paths.config,
        },
        &env,
        &defaults,
    )
    .wrap_err("failed to load configuration")
}

#[tokio::main]
async fn main() -> Result<()> {
    color_eyre::install()?;
    init_tracing();

    let cli = Cli::parse();

    match cli.command {
        Command::Serve { bind, port, paths } => {
            commands::serve(load_for_cli(bind, port, paths)?).await
        }
        Command::Add {
            url,
            folder,
            full_text_mode,
            full_text,
            pick,
            paths,
        } => {
            let mode = full_text_mode.unwrap_or(if full_text {
                FullTextMode::OnPoll
            } else {
                FullTextMode::Manual
            });
            commands::add(
                load_for_cli(None, None, paths)?,
                &url,
                folder.as_deref(),
                mode,
                pick,
            )
            .await
        }
        Command::Refresh { target, paths } => {
            commands::refresh(load_for_cli(None, None, paths)?, target.as_deref()).await
        }
        Command::Search {
            query,
            limit,
            unread,
            paths,
        } => commands::search(load_for_cli(None, None, paths)?, &query, limit, unread).await,
        Command::Models { action } => match action {
            ModelsCommand::Pull { model, paths } => {
                commands::models_pull(load_for_cli(None, None, paths)?, model.as_deref()).await
            }
            ModelsCommand::List { paths } => {
                commands::models_list(&load_for_cli(None, None, paths)?)
            }
        },
        Command::HashPassword => commands::hash_password_cmd(),
    }
}
