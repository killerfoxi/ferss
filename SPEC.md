# `ferss` Specification

> A fast, local-first Google Reader replica in Rust — built around pure-Rust SQLite (`turso`), keyboard-first reading, and an Android-ready architecture.

---

## 1. Vision & Scope

`ferss` recreates what made Google Reader indispensable: paste any website URL to subscribe, see at a glance which feeds have unread and newly arrived entries, and fly through the entire stream using Vim/Google Reader keybindings (`j`/`k`/`Space`) with zero lag.

### v1 Goals
- **One-URL subscription:** Paste any blog, news site, YouTube channel, Reddit, GitHub, or direct feed URL; `ferss` discovers RSS 2.0, Atom, or JSON Feeds automatically (prompting if multiple candidates exist).
- **Google Reader UX:** Collapsible sidebar with folders and per-feed unread counts, a **Home Overview** showing feeds with unread/new counts and fetch health, **Expanded** and **List** stream views, newest/oldest sorting, unread/all filtering, and instant keyboard navigation.
- **Read/unread + "New since last visit":** Classic Google Reader read-state semantics plus a session-gap watermark highlighting entries fetched since your last visit.
- **Full-text search:** Embedded pure-Rust Tantivy full-text search index alongside `turso` across entry titles, content, and authors.
- **Clean, safe reading:** Strict HTML sanitization, tracking-pixel stripping, responsive direct-loaded images (`no-referrer`), and on-demand Readability-style full-article extraction (with per-feed auto-extract toggle).
- **Background polling & retention:** Adaptive conditional polling (`ETag` / `Last-Modified` / `Retry-After`) and unread-safe retention pruning.
- **Local-first & sync-ready foundation:** Embedded `turso` DB with deterministic cross-device entry IDs and an append-only `sync_events` log so v2 desktop↔Android sync layers on cleanly without schema rewrites.
- **Single-binary web app:** Rust `axum` backend + server-rendered HTML + lightweight vanilla JS keyboard/scroll engine (zero Node/npm build pipeline), localhost-only by default with optional single-user auth when exposed over LAN/Tailscale.

### Deferred to v2+ (Out of Scope for v1)
- Desktop ↔ Android background sync transport (`ferss sync-server` / Tailscale peer sync)
- Android app packaging (embedding `ferss-core` + WebView/PWA wrapper)
- Starred / saved items (`s`) *(schema reserves `is_starred` column)*
- OPML import & export
- Multi-user accounts / social sharing
- Offline image/media caching on disk
- Mutual TLS (`mTLS`) client-certificate verification between reverse proxies and `ferss` (see Section 8)
- Optional entry triage & relevance filtering (deterministic rules, plus feature-gated `candle` local encoder ML with CPU/GPU probing and feature-gated HTTP adapters for Jev / Gemini Decision 2; see Section 8)

---

## 2. Workspace & Crate Architecture

To keep the core cleanly reusable for both the desktop web app and a future Android app (via Tauri Android or JNI/UniFFI), the repository is organized as a Cargo workspace:

```text
ferss/
├── Cargo.toml                  # Workspace manifest + shared [workspace.lints.clippy]
├── crates/
│   ├── ferss-core/             # Pure domain, storage, feeds, search, scheduler (no web/UI deps)
│   │   └── src/
│   │       ├── domain/         # Newtypes & witness types (FeedId, EntryUid, FeedUrl, ...)
│   │       ├── db/             # Turso connection, migrations, queries, FTS, sync_events
│   │       ├── discovery/      # URL normalization, HTML <link> & well-known feed discovery
│   │       ├── fetch/          # HTTP client, conditional GET, RSS/Atom/JSON Feed parser
│   │       ├── content/        # HTML sanitizer, tracker stripping, Readability extractor
│   │       ├── poller/         # Background adaptive scheduler & retention pruner
│   │       └── service/        # Application services coordinating DB + sync event emission
│   ├── ferss-web/              # Axum router, Maud HTML templates, static CSS & JS, auth
│   └── ferss-cli/              # Thin binary (`ferss`): CLI args, config.toml, XDG paths, startup
├── SPEC.md
├── devenv.nix
└── devenv.yaml
```

### Engineering & Rust Standards
- **Rust Edition 2024**, workspace-level Clippy lints: `pedantic = "deny"`, `nursery = "deny"`, `unwrap_used = "deny"`.
- **Parse, don't validate:** Domain invariants enforced by private-field newtypes (`FeedUrl`, `EntryUid`, `SanitizedHtml`, `FolderName`, `NonEmptyTitle`, `DeviceId`, `HlcTimestamp`).
- **Typed errors:** Per-function error enums via `thiserror` in `ferss-core` and `ferss-web`; `color-eyre` only at the `ferss-cli` boundary.
- **No external JS toolchain:** Frontend CSS and vanilla JS live inside `crates/ferss-web/assets/` and are embedded directly into the compiled binary.

---

## 3. Storage & Local-First Data Model (`turso` + `tantivy`)

`ferss` uses the pure-Rust `turso` crate (SQLite-compatible embedded database) for transactional storage and the pure-Rust `tantivy` crate directly for embedded full-text search.

> **Note:** `turso_core` 0.8.4's optional `fts` feature fails to compile on `rustc 1.101.0` (`DynVec::new_in` allocator mismatch in `index_method/fts/directory.rs`). `ferss` therefore compiles `turso` with `--no-default-features` and embeds `tantivy` directly (`data_dir/fts/` for local databases, RAM directory for in-memory tests).

### 3.1 Tables

#### `meta`
Single-row key/value metadata table (`key TEXT PRIMARY KEY, value TEXT NOT NULL`):
- `schema_version`
- `device_id` (UUIDv4 generated once on DB creation)
- `last_visit_at` (RFC 3339 / Unix ms — watermark for "New since last visit")
- `last_activity_at` (Unix ms — updated throttled during active browsing)

#### `folders`
| Column | Type | Notes |
|---|---|---|
| `id` | `TEXT PRIMARY KEY` | UUIDv7 |
| `name` | `TEXT NOT NULL` | Unique among non-deleted folders |
| `sort_order` | `INTEGER NOT NULL DEFAULT 0` | Manual/alphabetical ordering |
| `created_at` | `INTEGER NOT NULL` | Unix ms |
| `updated_at` | `INTEGER NOT NULL` | Unix ms |
| `deleted_at` | `INTEGER` | Soft-delete tombstone for v2 sync |

#### `feeds`
| Column | Type | Notes |
|---|---|---|
| `id` | `TEXT PRIMARY KEY` | UUIDv7 |
| `feed_url` | `TEXT NOT NULL UNIQUE` | Canonical normalized feed URL |
| `site_url` | `TEXT` | Website homepage URL |
| `title` | `TEXT NOT NULL` | Discovered feed title |
| `custom_title` | `TEXT` | Optional user override |
| `folder_id` | `TEXT REFERENCES folders(id)` | `NULL` = Uncategorized |
| `etag` | `TEXT` | HTTP `ETag` for conditional GET |
| `last_modified` | `TEXT` | HTTP `Last-Modified` header |
| `fetch_full_text` | `INTEGER NOT NULL DEFAULT 0` | Auto-run Readability extractor for new items |
| `poll_interval_secs` | `INTEGER` | Optional per-feed override (`NULL` = global default) |
| `next_poll_at` | `INTEGER NOT NULL` | Next scheduled fetch (Unix ms) |
| `last_fetched_at` | `INTEGER` | Last attempt timestamp |
| `last_success_at` | `INTEGER` | Last HTTP 200/304 timestamp |
| `consecutive_failures` | `INTEGER NOT NULL DEFAULT 0` | Drives exponential backoff |
| `last_error` | `TEXT` | Human-readable error surfaced in UI |
| `pruned_before` | `INTEGER` | Oldest kept timestamp so pruned items aren't re-inserted |
| `created_at` | `INTEGER NOT NULL` | Unix ms |
| `updated_at` | `INTEGER NOT NULL` | Unix ms |
| `deleted_at` | `INTEGER` | Soft-delete tombstone for v2 sync |

#### `entries`
| Column | Type | Notes |
|---|---|---|
| `id` | `TEXT PRIMARY KEY` | UUIDv7 |
| `entry_uid` | `TEXT NOT NULL UNIQUE` | Deterministic cross-device canonical ID |
| `feed_id` | `TEXT NOT NULL REFERENCES feeds(id)` | Parent feed |
| `guid` | `TEXT` | Raw RSS `<guid>` / Atom `<id>` / JSON `id` |
| `url` | `TEXT` | Canonical article link |
| `title` | `TEXT NOT NULL` | Plain-text entry title |
| `author` | `TEXT` | Author name(s) |
| `summary_html` | `TEXT` | Sanitized summary/description |
| `content_html` | `TEXT` | Sanitized feed-provided body |
| `full_text_html` | `TEXT` | Sanitized Readability-extracted full article (cached on demand) |
| `plain_text` | `TEXT NOT NULL` | Stripped plain text for FTS indexing & list-view snippets |
| `published_at` | `INTEGER NOT NULL` | Published/updated timestamp (falls back to `fetched_at`) |
| `fetched_at` | `INTEGER NOT NULL` | First-seen ingestion timestamp (drives "New" indicator) |
| `is_read` | `INTEGER NOT NULL DEFAULT 0` | `0` = unread, `1` = read |
| `read_at` | `INTEGER` | When marked read |
| `is_starred` | `INTEGER NOT NULL DEFAULT 0` | Reserved for v2 |
| `updated_at` | `INTEGER NOT NULL` | Last mutation timestamp |

#### `seen_entry_uids` (Pruning Tombstone)
| Column | Type | Notes |
|---|---|---|
| `entry_uid` | `TEXT PRIMARY KEY` | Retained when an old read entry is pruned |
| `feed_id` | `TEXT NOT NULL` | For cascade cleanup on unsubscribe |
| `pruned_at` | `INTEGER NOT NULL` | Unix ms |

Prevents a feed whose XML still includes older entries from re-inserting pruned entries as brand-new unread items.

#### `sync_events` (Local-First Append-Only Log for v2 Sync)
| Column | Type | Notes |
|---|---|---|
| `event_id` | `TEXT PRIMARY KEY` | UUIDv7 |
| `device_id` | `TEXT NOT NULL` | Originating device |
| `hlc_ts` | `TEXT NOT NULL` | Hybrid Logical Clock string for deterministic LWW ordering |
| `entity_type` | `TEXT NOT NULL` | `feed` \| `folder` \| `entry_state` |
| `entity_id` | `TEXT NOT NULL` | `feed_url` / `folder_id` / `entry_uid` |
| `op` | `TEXT NOT NULL` | e.g. `subscribe`, `unsubscribe`, `rename`, `move_folder`, `mark_read`, `mark_unread`, `mark_feed_read_before` |
| `payload_json` | `TEXT NOT NULL` | Minimal JSON delta |
| `synced_at` | `INTEGER` | `NULL` until acknowledged by v2 sync peer |

Every user-initiated state change writes both the materialized table and a `sync_events` row in the same DB transaction.

### 3.2 Deterministic `EntryUid`
Because v2 sync allows desktop and Android to fetch feeds independently, entry identity cannot depend on local random IDs:
1. Normalize `feed_url` (lowercase scheme & host, strip default ports and fragments).
2. Extract item identity key in priority order:
   1. Raw `guid` / `id` (trimmed)
   2. Normalized item `url`
   3. `sha256(title + "\0" + published_at_or_content_prefix)`
3. Compute `entry_uid = hex(sha256(normalized_feed_url + "\0" + item_key))`.

### 3.3 Full-Text Search Index
Powered by an embedded standalone `tantivy` index (`data_dir/fts/` on disk, RAM directory in tests):
- Indexed fields: `entry_id` (`STRING | STORED`), `feed_id` (`STRING`), `title` (`TEXT | STORED`, boosted), `plain_text` (`TEXT | STORED`), and `author` (`TEXT | STORED`, boosted).
- Queries combine BM25-ranked lenient query parsing with `TermSetQuery` feed/folder scoping and `SnippetGenerator` HTML-escaped highlights (`<mark>...</mark>`).
- Read-state filtering (`UnreadOnly` vs `All`) and entry hydration are joined against `turso` while batching Tantivy candidate pages until the requested limit is satisfied.

---

## 4. Feed Discovery, Parsing, Sanitization & Polling

### 4.1 URL-to-Feed Discovery Pipeline
When the user submits any URL in the Subscribe modal (or CLI):
1. **Normalize input:** Prepend `https://` if no scheme is given; reject non-`http`/`https` schemes.
2. **Well-known platform transforms:**
   - **YouTube:** Resolve channel URLs (`/channel/UC...`, `/@handle`, `/playlist?list=...`) to `https://www.youtube.com/feeds/videos.xml?channel_id=...` / `playlist_id=...`.
   - **Reddit:** Subreddit or user URLs -> append `.rss`.
   - **GitHub:** Repository root -> offer `releases.atom` and `commits.atom`.
3. **Direct feed check:** Fetch the URL; if the response parses as RSS 2.0, Atom, or JSON Feed, return it directly.
4. **HTML `<link>` extraction:** Parse `<head>` for `<link rel="alternate">` with `type` matching `application/rss+xml`, `application/atom+xml`, `application/feed+json`, or `application/json`, resolving relative `href`s against the final post-redirect URL.
5. **Fallback probing:** If no `<link>` tags are found, probe common paths (`/feed`, `/rss`, `/rss.xml`, `/atom.xml`, `/feed.xml`, `/index.xml`, `/feed.json`) concurrently with a short timeout and validate responses.
6. **Candidate selection:**
   - If **1** feed is discovered: show confirmation (editable title + folder picker) and subscribe immediately on confirm.
   - If **multiple** feeds are discovered: show a selectable list of `(title, url, format)` so the user can subscribe to one or more.
   - If **0** feeds are discovered: display a clear actionable error message.

### 4.2 Feed Formats & Normalization
- Supports **RSS 2.0** (and RSS 1.0/RDF), **Atom 1.0**, and **JSON Feed 1.0/1.1** (e.g. via `feed-rs`).
- Maps content bodies preferring full `content:encoded` / Atom `content` over `summary`/`description`, storing both when distinct.
- Preserves podcast/media enclosures as clean inline audio/video links or players when safe.
- Handles relative links and `<img src>` inside entry HTML by resolving them against the entry's URL or feed's `site_url`.

### 4.3 HTML Sanitization & Media Policy
- All feed HTML and extracted full-text HTML pass through a strict allowlist sanitizer (e.g., `ammonia`) before storage/rendering:
  - Strips `<script>`, `<style>`, `<form>`, `<input>`, `<object>`, `<embed>`, event handlers (`on*`), and unsafe URL schemes (`javascript:`, `vbscript:`).
  - Strips known tracking pixels (`width="1"` & `height="1"` or known analytics hosts).
  - Rewrites links to `target="_blank" rel="noopener noreferrer"`.
  - Direct browser image loading with `loading="lazy" referrerpolicy="no-referrer"` and responsive max-width styling.

### 4.4 On-Demand Full-Article Extraction
- Pressing `f` (or clicking "Full text") on an entry fetches `entry.url`, runs Readability-style main-content extraction, sanitizes the HTML, caches it in `entries.full_text_html`, updates `plain_text` (refreshing the FTS index), and swaps the entry body in place.
- Feeds can toggle `fetch_full_text = true` in feed settings so newly ingested entries automatically run extraction during polling.

### 4.5 Background Poller & Retention Pruning
- **Polling cadence:**
  - Global default: **30 minutes** (configurable in `config.toml`; optional per-feed override).
  - Conditional HTTP headers (`If-None-Match`, `If-Modified-Since`) skip body parsing on `304 Not Modified`.
  - Follows permanent redirects (`301`/`308`) and updates `feeds.feed_url`.
  - Enforces bounded concurrency (e.g., max 6 concurrent fetches), 15s request timeout, and 10 MiB max body size.
  - Respects `Retry-After` and `Cache-Control: max-age`.
  - **Adaptive backoff on failures:** `30m → 1h → 2h → 4h → 8h → 24h` cap; records `consecutive_failures` and `last_error` (visible in Home Overview and feed header). Manual Refresh (`r`) bypasses backoff immediately and resets failure counters on success.
- **Retention & Pruning:**
  - Runs periodically (hourly).
  - Default policy (configurable): prune **read** entries older than **90 days** OR exceeding **500 read entries per feed** (oldest first).
  - **Hard invariant:** Unread entries are **never** automatically pruned.
  - Pruned `entry_uid`s are recorded in `seen_entry_uids` so subsequent polls never resurrect them as unread.

---

## 5. Read / Unread & "New Since Last Visit" Semantics

### 5.1 Read / Unread State (`is_read`)
An entry starts **unread** (`is_read = false`) when first ingested and stays unread across sessions until marked read by:
1. Focusing it with `j` / `k` (in Expanded view, or when expanded in List view).
2. Advancing past it with `Space`.
3. Scrolling past its reading threshold in Expanded view (debounced & batched to server; disabled while jumping via `k` upward).
4. Clicking/expanding it in List view.
5. Pressing `Shift+A` (**Mark all as read**) — scoped to the current view (`All Items`, `Folder`, or `Feed`) and bounded by `fetched_at <= view_snapshot_at` so entries fetched in the background while reading are never silently marked read.
6. Pressing `m` toggles read ↔ unread ("Keep Unread").

### 5.2 "New Since Last Visit" Watermark
- `meta.last_activity_at` updates (throttled to 60s) whenever the user interacts with the web UI.
- When a request arrives after an inactivity gap exceeding `session_gap_minutes` (default **30 minutes**, configurable):
  - `meta.last_visit_at` is snapshotted to the previous `last_activity_at`.
  - `meta.last_activity_at` resets to `now`.
- An entry is flagged **New** (`●` subtle accent dot) when `entry.fetched_at > meta.last_visit_at && !entry.is_read`.
- The Home Overview displays both **Unread** and **New** counts per feed, plus a manual "Clear new markers" action (`last_visit_at = now`).

---

## 6. Web UI, Layout & Keyboard Navigation

### 6.1 Visual Design
- **Aesthetic:** Crisp modern Google Reader homage — high-density, utilitarian, distraction-free typography.
- **Themes:** Light and dark modes, respecting `prefers-color-scheme` by default with a manual toggle in the top bar.
- **Active entry indicator:** Distinct classic blue/accent left border on the currently selected entry so your eye never loses track while skimming.

### 6.2 Layout & Views
- **Top bar:** Brand/Home link, full-text Search input (`/`), **Subscribe** button (`a`), **Refresh** (`r`), **Expanded / List** toggle (`1` / `2`), **Unread / All** filter, **Newest / Oldest** sort, **Mark all as read** (`Shift+A`), theme toggle, and `?` shortcut help.
- **Collapsible left sidebar (`u`):**
  - **Home / Overview**
  - **All Items** (total unread badge)
  - Toggle: **Show all feeds** vs **Unread only**
  - Collapsible **Folders** (with aggregated unread counts) and nested feeds (favicon/monogram, title, unread count, warning icon if failing)
  - **Uncategorized** feeds
- **Main pane views:**
  1. **Home / Overview (`/`):** Clean summary table/cards of feeds showing unread count, new-since-last-visit count, last fetched time, and fetch health errors, with one-click jump into any feed or "Read all unread".
  2. **Stream views (`/stream/all`, `/stream/folder/:id`, `/stream/feed/:id`):**
     - **Expanded view:** Full sanitized entry cards stacked vertically with smooth auto-scroll & scroll-to-mark-read.
     - **List view:** Dense single-line rows (`Feed | Title — snippet | Time`) that expand inline on `j`/`k`/`o`/`Enter`/click.
     - Feed header includes inline controls (rename, move folder, toggle auto full-text, refresh, unsubscribe, view last fetch error).
  3. **Search view (`/search?q=...`):** Tantivy BM25-ranked results with highlighted matches and optional feed/folder/unread filter.

### 6.3 Keyboard Shortcuts (Vim / Google Reader)

Shortcuts automatically suspend while focus is inside an input, textarea, or select element (`Esc` blurs or closes modals).

| Key | Action |
|---|---|
| `j` | Next entry (expands in List view, marks read, scrolls into view) |
| `k` | Previous entry (expands in List view, marks read, scrolls into view) |
| `Space` | Scroll down within active entry; at entry bottom, advance to next entry |
| `Shift+Space` | Scroll up within active entry; at entry top, go to previous entry |
| `n` / `p` | Scan next / previous headline in List view without expanding or marking read |
| `o` / `Enter` | Expand / collapse active entry in List view |
| `m` | Toggle active entry Read / Unread ("Keep Unread") |
| `v` | Open active entry's original URL in a new browser tab |
| `f` | Toggle / fetch full-article Readability extraction for active entry |
| `Shift+A` | Mark all entries in current view as read (with brief Undo toast) |
| `r` | Refresh current feed (or all feeds in Home / All Items) |
| `1` / `2` | Switch to Expanded view / List view |
| `u` | Toggle left sidebar visibility |
| `a` | Open Subscribe (Add URL) modal |
| `/` | Focus full-text search input |
| `g` then `h` | Go to Home Overview |
| `g` then `a` | Go to All Items |
| `?` | Toggle keyboard shortcut cheat-sheet overlay |
| `Esc` | Close active modal/overlay or blur search input |

### 6.4 Responsiveness & Optimistic UI
- Navigation (`j`/`k`/`Space`), read toggles (`m`), and view switches update the DOM immediately (<16ms) and synchronize to the local Rust server via lightweight JSON `fetch()` calls (with batching/debouncing for scroll-read).
- Pagination uses cursor-based infinite scroll / "Load more" so streams with thousands of entries stay fast.

---

## 7. CLI, Configuration & Security

### 7.1 CLI Commands (`ferss`)
```text
ferss serve [--bind 127.0.0.1] [--port 8080] [--data-dir PATH] [--config PATH]
ferss add <URL> [--folder NAME]       # Discover & subscribe from CLI
ferss refresh [FEED_ID_OR_URL]        # Trigger immediate poll
ferss search <QUERY>                  # Query Tantivy FTS from terminal
ferss hash-password                   # Generate Argon2 password hash for config.toml
```

### 7.2 Paths & `config.toml`
Uses XDG defaults (`~/.local/share/ferss/ferss.db`, `~/.config/ferss/config.toml`), overridable via CLI flags or `FERSS_*` env vars.

```toml
[server]
bind = "127.0.0.1"
port = 8080

[auth]
# Optional; recommended whenever `bind` is non-loopback (e.g. Tailscale / LAN)
# password_hash = "$argon2id$..."

[poller]
default_interval_minutes = 30
max_concurrent_fetches = 6
request_timeout_seconds = 15

[retention]
max_read_age_days = 90
max_read_per_feed = 500

[session]
new_since_gap_minutes = 30
```

### 7.3 Network & Auth Rules
- **Loopback default (`127.0.0.1`):** Zero authentication friction.
- **Non-loopback binding (LAN / Tailscale):**
  - If `auth.password_hash` is set, all routes except `/login` and static assets require an `HttpOnly`, `SameSite=Lax` session cookie, and state-changing requests validate a CSRF token.
  - If bound to a non-loopback address without `auth.password_hash`, `ferss` logs a clear startup warning.

---

## 8. Follow-Up & v2 Roadmap: Sync, Android & Entry Triage

`ferss` is intentionally structured so v2 adds sync and Android without refactoring the core:
- **Sync:** `ferss-core` already emits `sync_events` keyed by deterministic `feed_url` / `folder_id` / `entry_uid` + HLC timestamps. v2 adds `ferss sync-server` (over Tailscale or VPS) and a background push/pull client in `ferss-core` applying remote events idempotently via LWW.
- **Android:** Because `ferss-core` + `ferss-web` have zero native desktop GUI dependencies and pure-Rust storage (`turso`), Android packaging has three candidate UI paths while reusing the same database and sync logic:
  - **Tauri Android / WebView shell** hosting the local `axum` server on loopback (fastest path, reuses 100% of `ferss-web`).
  - **`frust` (`frust-rs/frust`)** pure-Rust declarative GPU UI calling `ferss-core` directly in-process with zero FFI bridge (recommended to validate via a quick spike for `aarch64-linux-android` cross-compilation of `turso`/`tantivy`/`rustls` and sanitized-HTML article rendering with text selection).
  - **Thin Kotlin / Jetpack Compose UI** calling `ferss-core` via UniFFI (native Android `WorkManager` / Share intent plus Android `WebView` for article bodies).
- **Reverse-Proxy mTLS (Follow-Up):** Optional `rustls` mutual TLS client-certificate verification against a private CA between Caddy and `ferss`, providing cryptographic peer authentication on shared or untrusted networks where TCP IP allowlists or static shared-secret headers are not sufficient.
- **Unsubscribed Feed Cleanup (Follow-Up):** `unsubscribe_feed` currently soft-deletes `feeds.deleted_at` without pruning orphaned unread entries, their Tantivy documents, or per-feed `triage_rules` (the background pruner only removes read entries, leaving unread entries from unsubscribed feeds on disk indefinitely). Candidate fixes: either clean up entries, search documents, and per-feed rules immediately on unsubscribe while retaining the `feeds.deleted_at` tombstone (and optional `seen_entry_uids`) for sync, or purge all entries and per-feed rules for soft-deleted feeds after a configurable grace period (e.g., 7–30 days) in the background pruner to preserve an accidental-unsubscribe safety window.
- **Multi-User Shared Fetch & Triage Score Cache (Follow-Up):** Multi-user mode already shares one outbound HTTP client and one `Arc<TriageEngine>` (model weights loaded once in RAM) across isolated per-user stores, while polling and classification still run per user. To reduce duplicate outbound requests and CPU/GPU work when multiple friends subscribe to the same feed without introducing a shared multi-tenant database: (1) add a shared fetch/parse and Readability extraction cache keyed by `feed_url` + HTTP validators (`ETag`/`Last-Modified`), and (2) add a shared deterministic Tier 1 score cache (in-memory LRU or `<data_dir>/triage_cache.db`) keyed by `(model_id, content_hash, normalized_clause) → score` so identical semantic topic clauses across users (and repeated rule reapplications for one user) reuse scores in 0 ms without leaking subscriptions or rules. Note that cross-encoder NLI models (`ModernBERT`, `mDeBERTa-v3`, `XLM-RoBERTa`) still evaluate distinct personal topics separately; bi-encoder embeddings could trade some zero-shot accuracy for single-pass per-article embeddings if ever needed.

### Entry Triage & Relevance Filtering (v1.1 / v2)
- **Opt-in, zero-cost when disabled:** A pluggable `EntryClassifier` trait in `ferss-core`, off by default so the default single-binary build carries zero ML dependencies.
- **Tier 0 — Deterministic rules (always compiled in, 0 ms, offline):** Per-feed and global rules matching keywords, regexes, authors, or Tantivy queries to mark entries `muted` or `highlighted` with zero external dependencies.
- **Tier 1 — Embedded local ML (feature-gated pure-Rust `candle`, CPU + runtime GPU probing):**
  - Optional Cargo features (`local-ml` for CPU — compatible with the static `x86_64-unknown-linux-musl` Alpine build; `local-ml-metal` for macOS Metal; `local-ml-cuda` for NVIDIA CUDA).
  - Runs compact `.safetensors` bidirectional encoder decision models (e.g., **Laya / ModernBERT** or **DeBERTa-v3 NLI**), stored externally under `<data_dir>/models/` (managed via a future `ferss models pull` helper, never baked into the binary).
  - Runtime probing via `[triage.local]` `device = "auto" | "cpu" | "gpu"` (`auto` probes compiled CUDA/Metal backends and falls back cleanly to CPU; `gpu` fails fast if no GPU is found) plus `idle_unload_seconds` (e.g., `300`) to release model RAM between background poll cycles on small Proxmox containers.
- **Tier 2 — Remote HTTP decision backends (feature-gated `remote-triage`, zero new deps — direct `reqwest` + `serde_json`, no `rig` / no OpenAI chat layer):**
  - Any **Jev-compatible `/v1/systemone` endpoint** (local self-hosted **Kev**, **Decis**, **Curva** with open-weight models like **Cloudflare Clef-flash / Clef**, **NVIDIA Nemotron 3.5 Decision**, **Mammoth-1**, **Perplexity Decider**, or hosted Jev).
  - **Gemini Decisions API (`Gemini Decision 2`)** configured via API key env var (input-only billing, shared-input batch evaluation of multiple criteria per entry).
- **Non-destructive UX & sync:** Store `filter_state` (`normal` | `muted` | `highlighted`), `relevance_score`, and `filter_reason` on `entries`; auto-mark muted entries read without deleting them, expose a "Filtered" stream view/filter to audit false positives, and run classification once at ingest time (propagating outcomes via `sync_events` so mobile/Android clients don't run local models on-device).

---

## 9. Implementation Plan (Vertical Slices)

> **Mandatory Post-Milestone Gate:** After every milestone, perform a dedicated **zero-cruft pass** (remove dead code, unused deps/helpers, redundant allocations, and stray files) and an **idiomatic Rust audit** against the Rust coding standards (type-driven design, parse-don't-validate, expression-oriented style, per-function typed errors, zero `unwrap()`, full `///` docs & `#[must_use]`), followed by clean `cargo fmt --check`, `cargo clippy --all-targets --all-features -- -D warnings`, and `cargo test`.

1. **Milestone 1 — Workspace & Storage Core:** Convert repo to Cargo workspace (`ferss-core`, `ferss-web`, `ferss-cli`), integrate `turso`, migrations, domain newtypes, `sync_events` writer, and Tantivy FTS index with unit/integration tests.
2. **Milestone 2 — Discovery, Ingestion & Sanitization:** Implement URL-to-feed discovery, RSS/Atom/JSON Feed parsing, deterministic `EntryUid`, HTML sanitization + tracker stripping, Readability full-text extraction, and conditional HTTP polling + pruning.
3. **Milestone 3 — Web Server & UI Shell:** Build `axum` server, `maud` HTML templates, light/dark Google Reader CSS, Home Overview, Sidebar with folders & unread counts, Subscribe modal, Expanded & List stream views, and Search view.
4. **Milestone 4 — Keyboard & Scroll Engine:** Implement the vanilla JS Vim/Google Reader navigation engine (`j`/`k`/`Space`/`n`/`p`/`o`/`m`/`v`/`f`/`Shift+A`/`r`/`1`/`2`/`u`/`a`/`/`/`g h`/`g a`/`?`), scroll-to-mark-read, optimistic updates, and Undo toast.
5. **Milestone 5 — Polish, Auth & Config:** Add `config.toml` / XDG support, optional single-user auth for LAN/Tailscale, CLI subcommands, and end-to-end verification tests.
