# runefin

Native Rust + Rune desktop client, local sync/cache daemon (`runefind`), and agent-first CLI (`runefin`) for Jellyfin.

## Architecture

- **`crates/runefin-core`** — Jellyfin API client (catalog, playback progress, MediaSegments, Sessions/Cast, SyncPlay, full Admin API), `pplx-decider` track picker (`~perplexity/pplx-decider-flash-latest` via OpenRouter `/api/alpha/decisions` with anime/cinema heuristic fallback), SponsorBlock, Seerr, `mal-sync`, and `ffmpeg` + `zipline` clip export.
- **`crates/runefind`** — local daemon (`axum` on `127.0.0.1:7878` + `$XDG_RUNTIME_DIR/runefin.sock`) with SQLite WAL + FTS5 catalog search, DPR-exact local artwork cache, loopback HTTP range-cache/offline stream proxy (`/proxy/stream/{id}`), background MKV header/cues pre-warmer, offline downloader, and SSE event stream.
- **`crates/runefin-player`** — single-window zero-copy video engine: `libmpv` (`vaapi-copy` matched to Rune's Vulkan DRM render node) -> headless EGL -> GBM DMA-BUF (`ABGR2101010` 10-bit / `ABGR8888`) -> `EGL_SYNC_NATIVE_FENCE_ANDROID` -> `rune::NativeSurface` (~0.39ms GPU render pass at 1080p 10-bit, ~1.1ms at 4K; automatic `SW` fallback for headless `--out`/`--snap`).
- **`crates/runefin-cli`** (`runefin`) — first-class human & agent CLI with `--json` parity across library browsing, search, playback control, line-accurate subtitle rewind, track brain, PipeWire audio switching, queues, offline downloads, clip export, SyncPlay, remote Jellyfin session casting, Seerr, `mal-sync`, `runefin://` deeplinks, and Admin controls.
- **`crates/runefin-app`** (`runefin-app`) — native Rune + `rune-ui` desktop app with a bespoke **Screening Room** `ThemeDraft` (dark default + light mode + switchable `rune-ui` directions), in-window fullscreen cinema player + corner PiP, and two-tier native Jellyfin Admin workspace.

## Stack

- UI: `rune` (`080b627`) + `rune-ui` (`ThemeDraft`, `AppShell`, `CommandPalette`, `TabBar`, `SettingsSection`, `ConfirmButton`, `ToastOverlay`, `ChordBar`)
- Daemon: `axum` + `rusqlite` (WAL + FTS5) + `reqwest` (`rustls-tls`) + `tokio`
- Media: `libmpv` + `libgbm` + `EGL` + `rune::NativeSurface` Linux DMA-BUF zero-copy import

## Quick start

```sh
# 1. Start the local daemon (syncs from Jellyfin via JELLYFIN_API_KEY, ~/.config/runefin/config.json, or `opa`)
cargo run --release -p runefind

# 2. Launch the desktop app
cargo run --release -p runefin-app

# 3. Drive anything from the CLI (add --json for agents)
cargo run --release -p runefin-cli -- status
cargo run --release -p runefin-cli -- search villeneuve
cargo run --release -p runefin-cli -- tracks decide <item-id>
cargo run --release -p runefin-cli -- room-filter --unwatched-by arav --max-mins 120
cargo run --release -p runefin-cli -- admin overview
```

## Verification

```sh
./check
```
