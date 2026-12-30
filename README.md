<p align="center">
  <img src="crates/ferss-web/assets/logo.svg" alt="ferss logo" width="128" height="128">
</p>

<h1 align="center">ferss</h1>

<p align="center">A fast, local-first Google Reader replica in Rust, powered by pure-Rust <code>turso</code> and <code>tantivy</code>.</p>

`ferss` is a single-binary feed reader that focuses on speed, clean reading, and keyboard navigation. The name combines Fe (the chemical symbol for iron, a nod to Rust) with RSS, and it also sounds like "Ferris", the Rust mascot. It stores subscriptions, entries, and read state locally in an embedded `turso` database and indexes full text with an embedded `tantivy` engine. The web interface runs on `axum` with server-rendered `maud` HTML templates and lightweight embedded JavaScript, so it needs no Node or npm build pipeline.

## Capabilities

Paste any website URL into `ferss` to subscribe. It discovers RSS 2.0, Atom 1.0, and JSON Feeds automatically, and it resolves common URLs for YouTube channels and playlists, Reddit subreddits and users, and GitHub repositories. When a site exposes more than one feed, `ferss` prompts you to choose which feeds to add.

The interface keeps dense feed reading predictable. A Home Overview shows unread counts, entries fetched since your last visit, and feed fetch health. A collapsible sidebar organizes feeds into folders with unread badges, while stream views switch between Expanded cards and compact List rows with newest/oldest sorting, unread/all filters, and light or dark themes.

All feed HTML passes through strict sanitization that strips scripts, forms, event handlers, unsafe URL schemes, and tracking pixels. Images load directly with `no-referrer` and lazy loading. You can run on-demand Readability-style full-article extraction for any entry, or configure each feed to stay manual, extract automatically when you expand an entry, or extract in the background on poll.

Built-in entry triage rules let you automatically highlight important posts or mute noise globally or per feed. Deterministic keyword, regex, and author rules run on every build with zero ML dependencies. Muted entries are auto-marked read and remain auditable in the **Filtered** stream (`/stream/filtered`) with one-click unmute. Manage rules, inspect engine status, and reapply rules to recent entries at `/filters`.

An optional embedded local ML classifier (`--features local-ml`, or `--features local-ml-metal` for Apple Silicon Metal acceleration) adds semantic zero-shot rules powered by pure-Rust `candle`. Model weights load lazily on first semantic evaluation and unload automatically after an idle period.

A background poller refreshes feeds with conditional HTTP headers (`ETag`, `Last-Modified`, and `Retry-After`) and applies exponential backoff on repeated failures. An hourly retention pruner removes old read entries while keeping unread entries safe, and it records pruned entry identifiers so feeds do not re-insert them. Every state change also appends to a local `sync_events` log keyed by deterministic entry identifiers to support future multi-device sync without schema changes.

## Quick Start

Use `devenv shell` so the pinned Rust toolchain is active. Start the server and background poller with Cargo:

```sh
devenv shell -- cargo run --bin ferss -- serve
```

To build an optimized binary instead, run:

```sh
devenv shell -- cargo build --release --bin ferss
```

To cross-compile a static `x86_64-unknown-linux-musl` release binary for Alpine Linux from macOS, run:

```sh
devenv tasks run ferss:build-alpine
```

This writes the standalone executable to `target/x86_64-unknown-linux-musl/release/ferss`. An Alpine Linux container only needs the `ca-certificates` package for HTTPS feed fetches; pass `--data-dir` and `--config` when you start the binary if you do not use the default XDG paths.

Open `http://127.0.0.1:8080` in your browser. Press `a` to subscribe to a feed, or press `?` to open the keyboard shortcut overlay.

## CLI Usage

The `ferss` binary provides six subcommands. The `serve`, `add`, `refresh`, `search`, and `models` subcommands also accept `--data-dir <PATH>` and `--config <PATH>` to override the default XDG locations.

```sh
# Start the web server, background poller, and retention pruner
ferss serve [--bind <IP>] [--port <PORT>] [--data-dir <PATH>] [--config <PATH>]

# Discover and subscribe to a feed from a website or direct feed URL
ferss add <URL> [--folder <NAME>] [--full-text-mode <manual|on_expand|on_poll> | --full-text] [--pick <INDEX>] [--data-dir <PATH>] [--config <PATH>]

# Refresh one feed (by feed ID or URL), or refresh all feeds when omitted
ferss refresh [TARGET] [--data-dir <PATH>] [--config <PATH>]

# Query the embedded Tantivy full-text search index
ferss search <QUERY> [--limit <N>] [--unread] [--data-dir <PATH>] [--config <PATH>]

# Download or list local ML classifier models under <data-dir>/models/
ferss models pull [MODEL] [--data-dir <PATH>] [--config <PATH>]
ferss models list [--data-dir <PATH>] [--config <PATH>]

# Read a password from stdin and print an Argon2id PHC hash for config.toml
ferss hash-password
```

In `ferss add`, use `--full-text-mode` to choose `manual`, `on_expand`, or `on_poll` (or pass `--full-text` as shorthand for `on_poll`), and use `--pick <INDEX>` (1-based) to select a candidate when a URL yields multiple feeds. In `ferss search`, `--limit` defaults to `20`. In `ferss models pull`, omitting `MODEL` downloads the model configured in `[triage.local]`.

## Configuration and Remote Access

By default, `ferss` reads its configuration from `$XDG_CONFIG_HOME/ferss/config.toml` (falling back to `~/.config/ferss/config.toml`) and stores `ferss.db` and the `fts/` search index in `$XDG_DATA_HOME/ferss` (falling back to `~/.local/share/ferss`). If the default config file does not exist, `ferss` uses built-in defaults. If you pass an explicit `--config` or `FERSS_CONFIG` path that does not exist, startup fails.

Settings resolve in strict precedence order: CLI flags override `FERSS_*` environment variables, which override `config.toml`, which override built-in defaults. The supported environment variables are `FERSS_BIND`, `FERSS_PORT`, `FERSS_DATA_DIR`, `FERSS_CONFIG`, `FERSS_PASSWORD_HASH`, `FERSS_PROXY_ENABLED`, `FERSS_PROXY_SECRET`, `FERSS_PROXY_SECRET_FILE`, `FERSS_TRUSTED_PROXIES`, and `FERSS_ADMIN_USER`.

The example below lists every supported `config.toml` section and its default value. Unknown keys are rejected, and all three `[poller]` values must be at least `1`.

```toml
[server]
bind = "127.0.0.1"
port = 8080

[auth]
# Optional; set an Argon2id PHC hash before binding to LAN or Tailscale
# password_hash = "$argon2id$..."

# Optional; enable reverse-proxy header auth for isolated multi-user stores
[auth.proxy]
enabled = false
user_header = "Remote-User"
# trusted_proxies = ["10.0.0.2", "10.0.1.0/24", "fd00::/8"]
# secret = "shared-random-secret"
# secret_file = "/run/secrets/ferss_proxy_secret"
# allowed_users = ["alice", "bob"]
# admin_user = "alice"

[poller]
default_interval_minutes = 30
max_concurrent_fetches = 6
request_timeout_seconds = 15

[retention]
max_read_age_days = 90
max_read_per_feed = 500

[session]
new_since_gap_minutes = 30

[triage]
enabled = true # Gates optional Tier 1 local ML; Tier 0 rules remain active when defined

[triage.local]
enabled = false
device = "auto" # "auto", "cpu", or "gpu"
model = "MoritzLaurer/ModernBERT-base-zeroshot-v2.0"
idle_unload_seconds = 300 # 0 disables idle unloading
```

To enable local semantic rules, build with `--features local-ml` (or `--features local-ml-metal` on Apple Silicon), keep `[triage] enabled = true`, set `[triage.local] enabled = true`, and run `ferss models pull` to download the model weights. The default `MoritzLaurer/ModernBERT-base-zeroshot-v2.0` model is English-only; for multilingual feeds (such as German news), set `model = "MoritzLaurer/mDeBERTa-v3-base-xnli-multilingual-nli-2mil7"` (100 languages, ~1.1 GB RAM, recommended for 4 GB containers) or `model = "MoritzLaurer/bge-m3-zeroshot-v2.0"` (~2.3 GB RAM), then run `ferss models pull`. Setting `[triage] enabled = false` disables local ML initialization while deterministic Tier 0 rules remain active whenever rules exist. If the binary is built without `local-ml` or weights are missing, `ferss` logs a warning and keeps running deterministic Tier 0 rules.

By default, `server.bind` is loopback (`127.0.0.1`) with no authentication, so `ferss` runs without a login prompt. Before you expose `ferss` over Tailscale or a local network, enable either built-in single-user password login or trusted reverse-proxy authentication. You cannot enable both modes at the same time.

For single-user password login, generate a hash with `ferss hash-password` and set `[auth] password_hash` in `config.toml` (or export `FERSS_PASSWORD_HASH`). With password login active, all routes except `/login` and static assets require an `HttpOnly`, `SameSite=Lax` session cookie, and state-changing requests validate a CSRF token.

For multi-user hosting behind Caddy, set `[auth.proxy] enabled = true` (or `FERSS_PROXY_ENABLED=true`). `ferss` reads the authenticated username from `user_header` (default `Remote-User`), rejects invalid usernames, and stores each user in a separate database and search index under `<data-dir>/users/<username>/`. Restrict which peers may send auth headers by setting `trusted_proxies` (or a comma-separated `FERSS_TRUSTED_PROXIES`) to your proxy's IP addresses or CIDR ranges; `trusted_proxies` cannot be empty, and IPv4-mapped IPv6 peer addresses match IPv4 rules automatically. You can also set `secret` (or `FERSS_PROXY_SECRET`), or read a trimmed secret from disk with `secret_file` (or `FERSS_PROXY_SECRET_FILE`), so `ferss` verifies `X-Ferss-Proxy-Secret`; do not set both `secret` and `secret_file` in the same config file or environment. Use `allowed_users` to restrict access to named accounts, and set `admin_user` (or `FERSS_ADMIN_USER`) to unlock the `/admin` dashboard to inspect users and delete feeds, entries, or user data; if `allowed_users` is set, it must include `admin_user`. If you bind to a non-loopback address without authentication, or with `[auth.proxy]` enabled and neither `trusted_proxies` nor a shared secret configured, `ferss` logs a startup warning.

The Caddyfile example below uses `basic_auth` and forwards the authenticated user with a shared secret. On an isolated private network (such as a Proxmox bridge), you can omit the `X-Ferss-Proxy-Secret` header and restrict `ferss` with `trusted_proxies` instead:

```caddyfile
rss.example.com {
    basic_auth {
        alice $2a$14$...
        bob $2a$14$...
    }

    reverse_proxy 127.0.0.1:8080 {
        header_up Remote-User {http.auth.user.id}
        header_up X-Ferss-Proxy-Secret {$FERSS_PROXY_SECRET}
    }
}
```

If you use an external identity provider such as Authelia, use `forward_auth` and copy its user header to `Remote-User`:

```caddyfile
rss.example.com {
    forward_auth 127.0.0.1:9091 {
        uri /api/authz/forward-auth
        copy_headers Remote-User
    }

    reverse_proxy 127.0.0.1:8080 {
        header_up X-Ferss-Proxy-Secret {$FERSS_PROXY_SECRET}
    }
}
```

## Keyboard Shortcuts

Shortcuts suspend automatically while focus is inside an input, textarea, or select element.

| Key | Action |
| --- | --- |
| `j` | Next entry (expands in List view, marks read) |
| `k` | Previous entry (expands in List view, marks read) |
| `Space` | Scroll down within active entry; at bottom, advance |
| `Shift+Space` | Scroll up within active entry; at top, go previous |
| `n` / `p` | Scan next / previous headline without expanding |
| `o` / `Enter` | Expand / collapse active entry in List view |
| `m` | Toggle active entry Read / Unread (Keep Unread) |
| `v` | Open active entry's original URL in a new tab |
| `f` | Fetch / toggle full-article Readability extraction |
| `Shift+A` | Mark all entries in current view as read (Undo) |
| `r` | Refresh current feed (or all feeds) |
| `1` / `2` | Switch to Expanded view / List view |
| `u` | Toggle left sidebar visibility |
| `a` | Open Subscribe modal |
| `/` | Focus full-text search input |
| `g` then `h` | Go to Home Overview |
| `g` then `a` | Go to All Items |
| `?` | Toggle keyboard shortcuts overlay |
| `Esc` | Close active modal or blur search input |

## Architecture

The workspace splits into three crates with clear boundaries so the core stays reusable outside the desktop web server. [`crates/ferss-core`](crates/ferss-core) owns domain newtypes, the `turso` database and migrations, the `tantivy` full-text index, URL-to-feed discovery, HTTP fetching and feed parsing, HTML sanitization and Readability extraction, the background poller and retention pruner, and application services that emit `sync_events`. [`crates/ferss-web`](crates/ferss-web) provides the `axum` router, `maud` HTML templates, optional Argon2id or reverse-proxy authentication and CSRF checks, and embedded CSS, SVG, and vanilla JS assets. [`crates/ferss-cli`](crates/ferss-cli) is a thin binary layer that parses CLI arguments, resolves XDG paths and layered configuration, and runs the server or one-shot commands.

See [`SPEC.md`](SPEC.md) for the full design specification, database schema, and the v2 roadmap for desktop-to-Android sync and Android packaging.

## Development

The repository defines its standard verification suite in [`devenv.nix`](devenv.nix). Run `devenv test`, or run each check explicitly inside `devenv shell`:

```sh
devenv shell -- cargo fmt --check
devenv shell -- cargo clippy --all-targets --all-features -- -D warnings
devenv shell -- cargo test --workspace
```

Follow [`AGENTS.md`](AGENTS.md) for repository conventions, Rust edition 2024 standards, and `jj` commit guidelines.

## License

`ferss` is licensed under the MIT License.
