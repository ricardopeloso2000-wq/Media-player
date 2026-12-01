# FloatPlay Startup & Video Loading Optimization Plan

Branch: `optimizations` (branched from `main`)  
Constraint: **Zero cut features** — every playback, filter, shader, subtitle, skip-segment, Trakt, Stremio, game-hook, browser-extension, and local-RPC capability must remain 100% functional and tested.

---

## 1. Performance Targets

| Metric | Target | Stretch Target | Scope |
| :--- | :--- | :--- | :--- |
| **App Startup (Time-to-Interactive Overlay)** | **≤ 500 ms** | **≤ 1,000 ms** | Process entry (`main.rs`) -> `main` WebView2 window visible & responsive (`get_playback_state` ready) |
| **Video Loading (Time-to-First-Frame / `loadfile` dispatch)** | **≤ 500 ms** | **≤ 1,000 ms** | `open_media` / RPC `/v1/open` / WS `openMedia` / `floatplay://play` -> `MediaEngine::load_media()` dispatched + stream open |

---

## 2. Current Bottleneck Audit (Observed Hot Paths)

### 2.1 App Startup Bottlenecks
1. **Synchronous `libmpv` discovery + `mpv_initialize` on the main thread** (`apps/desktop/src-tauri/src/lib.rs` -> `build_media_engine()` in `player.rs`, `MpvLibrary::discover_and_load()` in `crates/mpv-bridge/src/ffi.rs`, `LibMpvEngine::from_library()` in `crates/mpv-bridge/src/engine.rs`):
   - `setup()` blocks the Tauri main thread while walking `PATH` / directories, calling `LoadLibraryW("libmpv-2.dll")`, `mpv_create()`, `mpv_initialize()`, and executing initial filter/shader `MpvOp`s before the `main` window renders.
2. **Eager creation of hidden `inspector` WebView2 window at boot** (`apps/desktop/src-tauri/tauri.conf.json`):
   - Both `"main"` and `"inspector"` (`"visible": false`) are declared in `app.windows`, forcing WebView2 to spawn a second Chromium renderer process and load `index.html?window=inspector` at boot even when the user never opens the inspector.
3. **Unconditional Windows registry writes for `floatplay://`** (`apps/desktop/src-tauri/src/lib.rs`):
   - `app.deep_link().register_all()` runs synchronously inside `setup()` on every launch even when `HKCU\Software\Classes\floatplay\shell\open\command` already matches `std::env::current_exe()`.
4. **Sequential synchronous startup stores, 5x `reqwest::Client` TLS init, and eager frontend IPC** (`apps/desktop/src-tauri/src/{lib.rs,state.rs}`, `apps/desktop/src/lib/ipc.ts`):
   - `ProfileStore::load_or_init` and `OriginAuthStore::load_or_init` run sequentially on the `setup()` thread.
   - `AppState::new()` builds 5 separate `reqwest::Client` instances (`opensubs_rest`, `stremio_subs`, `sponsorblock`, `aniskip`, `cinemeta`), initializing TLS root stores repeatedly.
   - `initTauri()` in `apps/desktop/src/lib/ipc.ts` awaits 6 `listen(...)` calls sequentially, then `get_playback_state`, `get_bookmarks`, and `list_game_processes` (which enumerates OS processes and anti-cheat services at startup even though the `sync` tab is closed).
5. **Eager React UI bundle imports** (`apps/desktop/src/App.tsx`, `apps/desktop/src/views/PlayerOverlay.tsx`):
   - `InspectorPopover.tsx` (990 lines) and `CommandPalette.tsx` (296 lines) are statically imported in the main overlay entrypoint, increasing initial JS parse/eval cost.

### 2.2 Video Loading Bottlenecks
1. **Unconditional `yt-dlp.exe` subprocess spawn on direct streams** (`apps/desktop/src-tauri/src/player.rs` `open_media_unified`, `crates/local-rpc/src/server.rs` `dispatch_open_media`):
   - When `resolve_with_ytdlp` is `true` (overlay URL input, Command Palette, `floatplay://play?...`, or extension fallback), `ytdlp.extract()` spawns `yt-dlp.exe` (PyInstaller Python startup = 1.5–4.0 s) even for direct `.m3u8`, `.mpd`, `.mp4`, `.mkv`, `.webm`, `file://`, or local Stremio `127.0.0.1:11470/...` URLs.
2. **No `yt-dlp` caching or fast extractor flags** (`crates/local-rpc/src/ytdlp.rs`):
   - Every `extract()` walks directories to find `yt-dlp.exe` and spawns a fresh process with no in-memory TTL cache, no concurrent request coalescing, and without `--ignore-config` / `--no-cache-dir` / `--skip-download`.
3. **`libmpv` init/demuxer/config overhead** (`crates/mpv-bridge/src/{filters.rs,engine.rs}`):
   - `build_init_options_for_platform` does not disable `libmpv` user config/script scanning (`config=no`, `load-scripts=no`, `ytdl=no`), allowing `libmpv` to probe `ytdl_hook` or local config files.
   - Missing fast streaming demuxer/cache options (`cache=yes`, bounded `demuxer-readahead-secs`, `network-timeout`), redundant `load_media` header property clears (`referrer`, `user-agent`, `http-header-fields`) when already empty, and constant `"v"` log level even when Silence Skipper is disabled.
4. **Lock contention during `ProfileStore::save_async()` and redundant HTTP client creation** (`apps/desktop/src-tauri/src/player.rs`):
   - `handle_engine_event` (`TimePos` resume autosave) holds `state.profile_store.lock().await` across `store.save_async().await` disk I/O, which can stall `open_media_unified` when reading Smart Context Profiles / resume timestamps before `load_media()`.
   - `compute_hash_for_url()` in `enrich_loaded_media()` constructs a fresh `reqwest::Client` on every playback open instead of reusing a shared client, and runs SponsorBlock + Cinemeta/OpenSubtitles sequentially inside the background task.
5. **Slow WebSocket wake retry & cold RPC connection in SDK/Extension** (`packages/web-sdk/src/client.ts`, `apps/browser-extension/src/background.ts`):
   - `DEFAULT_WAKE_RETRY_INTERVAL_MS = 250` polls slowly after `floatplay://` wake, and `open()` waits on a full WebSocket `connect()` timeout (up to 3,000 ms / Windows loopback SYN retry) before triggering `floatplay://`.
   - `apps/browser-extension/src/background.ts` connects on-demand instead of warming the WebSocket when media tabs are active, and `handleGetTabInfo` / `handlePopOut` await tab queries and RPC calls sequentially.

---

## 3. Measurable Baseline & Benchmark Harness

All workers must measure **before** and **after** using reproducible timing instrumentation and automated benchmark tests (gated or structured so normal `cargo test` / `pnpm test` remains fast and deterministic while printing structured timing metrics).

### 3.1 Startup Timing Instrumentation (`apps/desktop/src-tauri`)
Add a lightweight `StartupTimer` helper (gated by `tracing::info!` + optional `FLOATPLAY_BENCH_STARTUP=1` JSON line output to stderr/log) recording `Instant::now()` deltas from `run()` entry:
- `t_tracing_ms`: `init_tracing()`
- `t_overlay_host_ms`: `Win32OverlayHost::attach_new_child()`
- `t_stores_ms`: `ProfileStore::load_or_init()` + `OriginAuthStore::load_or_init()`
- `t_app_state_ms`: `AppState::new()`
- `t_engine_ready_ms`: `build_media_engine()` (before: synchronous in `setup()`; after: `setup()` returns ~0 ms while background warmup reports `t_mpv_warmup_ms` asynchronously)
- `t_deep_link_ms`: `deep_link` check / `register_all()`
- `t_shortcuts_tray_ms`: global shortcuts + `setup_tray()`
- `t_setup_total_ms`: total `setup()` duration before Tauri enters event loop
- `t_ui_interactive_ms`: time from `main.rs` launch until frontend `initTauri()` completes initial state hydration (measured via an optional `mark_ui_ready` command or `performance.now()` log in `ipc.ts`).

### 3.2 Reproducible Benchmark Tests
1. **`crates/mpv-bridge`**:
   - Unit/integration timing test in `crates/mpv-bridge/src/engine.rs` (or `tests/bench_timing.rs`):
     - `MockMpvEngine::load_media()` dispatch latency (target < 5 ms).
     - `LazyMpvEngine` non-blocking construction latency (< 5 ms) + concurrent warmup completion + `load_media()` awaiting warmup.
     - Conditional real `libmpv-2.dll` benchmark (runs when `libmpv-2.dll` is discoverable; skips gracefully in headless CI without DLL) reporting `discover_and_load`, `mpv_initialize`, and warm vs cold `load_media` time.
2. **`crates/local-rpc`**:
   - Timing tests in `crates/local-rpc/src/ytdlp.rs` and `server.rs`:
     - `is_direct_stream_url()` bypass latency for `.m3u8`, `.mpd`, `.mp4`, `.mkv`, `.webm`, `http://127.0.0.1:11470/...` (target < 1 ms, 0 subprocess spawns).
     - `YtDlpManager::extract()` with a mock executable/script: cold extract vs TTL cache hit (< 1 ms) vs 4x concurrent singleflight deduplication.
     - End-to-end localhost `/v1/open` and WS `openMedia` dispatch latency using `EngineBridgeAdapter(MockMpvEngine)`.
3. **`apps/desktop/src-tauri`**:
   - Integration timing tests in `apps/desktop/src-tauri/src/lib.rs`:
     - `open_media_unified` with `resolve_with_ytdlp = true` on direct `.m3u8` / `127.0.0.1:11470` URL (verifying 0 `yt-dlp` spawns and < 5 ms dispatch).
     - `open_media_unified` non-blocking guarantee: mock slow enrichment / resume save must NOT delay `open_media_unified` return past < 20 ms.
     - Parallel `ProfileStore` + `OriginAuthStore` load timing and Windows registry fast-path check unit test.
4. **Frontend & Bundle Metrics (`apps/desktop`)**:
   - Record `pnpm --filter @floatplay/desktop build` chunk sizes (`dist/assets/*.js`): compare main entry chunk size before/after `React.lazy()` splitting of `InspectorPopover` and `CommandPalette`.
   - Unit test in `apps/desktop/test/ipc.test.ts` verifying `initTauri` / bridge startup does not block on `list_game_processes`.
5. **Web SDK & Extension (`packages/web-sdk`, `apps/browser-extension`)**:
   - Unit timing test in `packages/web-sdk/test/client.test.ts` comparing wake-retry latency at `50 ms` backoff vs `250 ms` over simulated 2–3 failed reconnects before server comes up, plus preconnected `open()` fast path (`0` extra handshake round-trips).

---

## 4. App Startup Optimizations

### 4.1 Async / Deferred `libmpv` + `mpv_initialize` Warmup
- **Owner**: `mpv-bridge` + `desktop-tauri`
- **Design**:
  - Introduce `LazyMpvEngine` (implementing `MediaEngine`) in `crates/mpv-bridge/src/engine.rs` (exported from `mpv-bridge`).
  - `LazyMpvEngine::spawn_warmup(cfg: LibMpvConfig, fallback_shader_dir: PathBuf)` immediately returns a ready `Arc<LazyMpvEngine>` backed by `Arc<tokio::sync::OnceCell<WarmupOutcome>>` (or `Arc<tokio::sync::RwLock<Option<Arc<dyn MediaEngine>>>>` + `Notify` so `state()` is non-blocking synchronous/fast).
  - `setup()` acquires `wid` from `Win32OverlayHost::attach_new_child` and calls `LazyMpvEngine::spawn_warmup(...)` which runs `MpvLibrary::discover_and_load` + `LibMpvEngine::from_library` inside `tokio::task::spawn_blocking` concurrently with WebView2 boot.
  - While warming up:
    - `state()` immediately returns default idle `PlaybackState` (non-blocking) so `get_playback_state` in `initTauri()` never stalls on `libmpv`.
    - `subscribe_events()` forwards events from a stable `broadcast::Sender<EngineEvent>` wired once warmup completes (forwarding the inner engine's event stream).
    - Commands (`load_media`, `apply_modifiers`, `set_paused`, `seek`, etc.) `.await` warmup completion first (`ensure_ready().await`).
    - If `libmpv` is missing or fails to initialize, warmup falls back to `MockMpvEngine` and emits `EngineEvent::StateChanged` with `error` populated so `PlaybackState.error` still surfaces identically in the HUD.
  - In `crates/mpv-bridge/src/ffi.rs`, make `discover_and_load` probe `search_dirs`, `<exe_dir>`, `<exe_dir>/resources`, and `<app_data>/bin` **before** splitting/scanning `PATH` (avoiding allocating dozens of `PATH` candidate paths when `libmpv-2.dll` is bundled beside the executable).

### 4.2 Lazy-Create the Hidden `inspector` WebView2 Window
- **Owner**: `desktop-tauri`
- **Design**:
  - Remove the `"inspector"` window object from `apps/desktop/src-tauri/tauri.conf.json` `app.windows` (keep only `"main"`).
  - In `apps/desktop/src-tauri/src/player.rs` -> `sync_inspector_window()`:
    - When `open == false` and `"inspector"` does not exist yet: update `state.overlay`, emit `floatplay://inspector-changed`, and return immediately (no window created).
    - When `open == true` and `app.get_webview_window("inspector").is_none()`: create it on demand via `tauri::WebviewWindowBuilder::new(app, "inspector", tauri::WebviewUrl::App("index.html?window=inspector".into()))` with exact parity settings (`title("FloatPlay Inspector")`, `inner_size(340.0, 440.0)`, `resizable(false)`, `decorations(false)`, `transparent(true)`, `always_on_top(true)`, `skip_taskbar(true)`, `shadow(false)`, `visible(false)` before positioning, then `set_position`, `set_size`, `show()`, `set_focus()`).
    - Attach the same `CloseRequested` `prevent_close()` + `hide()` semantics (already handled in `lib.rs` `on_window_event` by `window.label() == "inspector"`!).
  - Result: Zero second WebView2 renderer process at startup; first inspector open pays the single creation cost once and reuses `show()`/`hide()` thereafter.

### 4.3 Skip Redundant Windows Registry Writes for `floatplay://`
- **Owner**: `desktop-tauri`
- **Design**:
  - Add `Win32` feature `"Win32_System_Registry"` to root `Cargo.toml` `windows` dependencies (under Windows only, or workspace `windows` features).
  - In `apps/desktop/src-tauri/src/lib.rs`, before calling `app.deep_link().register_all()`, check `HKCU\Software\Classes\floatplay\shell\open\command` (default value) using `RegGetValueW`.
  - Normalize/compare the registered command string against `std::env::current_exe()`. If it already references the current executable path, skip `app.deep_link().register_all()`.
  - If registration IS needed (first run or moved portable `.exe`), run it inside a background `tauri::async_runtime::spawn` / `spawn_blocking` task after `setup()` finishes so it never blocks initial window display.

### 4.4 Parallelize & Defer Non-Critical Startup Work
- **Owner**: `desktop-tauri` + `desktop-ui`
- **Design**:
  - **Shared `reqwest::Client` in `AppState` / `media-intel`**:
    - Add `with_client(client: reqwest::Client, ...)` constructors (or `Client::clone()`) across `media-intel` HTTP clients (`SponsorBlockClient`, `AniSkipClient`, `CinemetaClient`, `StremioOpenSubtitlesClient`, `OpenSubtitlesRestClient`, `TraktClient`) and build **one** shared `reqwest::Client` lazily or once in `AppState::new()`, reusing it everywhere including `compute_hash_for_url()`. Eliminates 5x redundant TLS root store initializations at boot.
  - **Parallel Store Loading**:
    - Load `ProfileStore::load_or_init` and `OriginAuthStore::load_or_init` concurrently via `std::thread::scope` (or async tasks) alongside `shader_dir` resolution & `AppState` construction.
  - **Non-blocking `setup_tray` & `global_shortcut` registration**:
    - Keep shortcut handler registered on builder, and run `global_shortcut().register(...)` + `deep_link` check without blocking `libmpv` warmup.
  - **Parallelize `initTauri()` & defer `list_game_processes` (`apps/desktop/src/lib/ipc.ts`)**:
    - Run all 6 `listen(...)` registrations concurrently with `Promise.all(...)`.
    - Run `get_playback_state` and `get_bookmarks` concurrently with `Promise.all(...)` (or after `listen`s register).
    - **Do NOT call `list_game_processes` at startup** inside `initTauri()`. Instead, populate `games` lazily when `refreshGameProcesses()` is called (already invoked by `openGamePicker()` in `PlayerOverlay.tsx`, when opening the Inspector `sync` tab in `InspectorPopover.tsx`, or opening Command Palette).

### 4.5 React `lazy()` Code Splitting & Vite Build Tuning
- **Owner**: `desktop-ui`
- **Design**:
  - In `apps/desktop/src/App.tsx`:
    - Replace static `import { InspectorPopover } from './views/InspectorPopover.tsx'` with `const InspectorPopover = lazy(() => import('./views/InspectorPopover.tsx').then(m => ({ default: m.InspectorPopover })))` wrapped in `<Suspense fallback={null}>`. The `main` Tauri window never loads `InspectorPopover` at startup.
  - In `apps/desktop/src/views/PlayerOverlay.tsx`:
    - Replace static `import { CommandPalette } from '../components/CommandPalette.tsx'` with `lazy()` + `<Suspense fallback={null}>`, and track `paletteMounted` state (set `true` on first `paletteOpen`, or preload on idle/hover) so the Command Palette chunk is skipped on initial render and stays instant once opened.
  - In `apps/desktop/vite.config.ts`:
    - Add `manualChunks` if helpful to separate shared vendor/Tauri chunks cleanly without breaking Vite/Tauri single-origin loading.

### 4.6 `[profile.release]` Tuning
- **Owner**: `desktop-tauri`
- **Design**:
  - Add `[profile.release]` to root `Cargo.toml`:
    ```toml
    [profile.release]
    lto = "thin"
    codegen-units = 1
    opt-level = 3
    strip = "debuginfo"
    ```
  - Reduces Windows release binary size and improves cold page-in + runtime throughput without slowing down debug builds.

---

## 5. Video Loading Optimizations

### 5.1 Direct-Stream Fast Path (Zero `yt-dlp` Spawn for Direct Streams)
- **Owner**: `local-rpc` + `desktop-tauri`
- **Design**:
  - Implement a single pure helper `pub fn is_direct_stream_url(raw_url: &str) -> bool` in `crates/local-rpc/src/ytdlp.rs` and reuse it in both:
    - `crates/local-rpc/src/server.rs` -> `dispatch_open_media()`
    - `apps/desktop/src-tauri/src/player.rs` -> `open_media_unified()`
  - `is_direct_stream_url()` returns `true` when:
    1. Scheme is `file`, `rtsp`, `rtmp`, `rtmps`, `srt`, `udp`, `mms`, or `mmsh`.
    2. URL points to the local Stremio torrent streaming server (`127.0.0.1` or `localhost` on port `11470`, excluding `/stats`, `/settings`, `/subtitles`, `/thumb`, `.json`).
    3. Path (ignoring query string and fragment) ends with a direct media/manifest extension (case-insensitive): `.m3u8`, `.m3u`, `.mpd`, `.mp4`, `.m4v`, `.mkv`, `.webm`, `.mov`, `.avi`, `.ts`, `.m2ts`, `.flv`, `.mp3`, `.flac`, `.ogg`, `.opus`, `.aac`, `.m4a`, `.wav`.
  - When `is_direct_stream_url(&payload.url)` is `true`, **bypass `yt-dlp` completely** even if `resolve_with_ytdlp == true`! Preserves all caller-supplied `headers`, `subtitles`, `title`, `imdb_id`, `season`, `episode`, and `start_time_sec`.

### 5.2 `yt-dlp` In-Memory TTL Cache, Singleflight Coalescing & Fast Extractor Flags
- **Owner**: `local-rpc`
- **Design**:
  - In `crates/local-rpc/src/ytdlp.rs` (`YtDlpManager`):
    - **Cached Binary Path**: Cache the discovered `PathBuf` (`Arc<RwLock<Option<PathBuf>>>` or `OnceLock` with `.is_file()` verification and re-probe fallback) so `extract()` doesn't walk `PATH` on every invocation.
    - **In-Memory TTL Cache**: Add a bounded cache (e.g., max 64 entries, default TTL 5 minutes — configurable for tests) keyed by `(normalized_url, sorted_headers)`. Cache hits clone `YtDlpMediaInfo` in < 1 ms without spawning `yt-dlp.exe`. Do not cache live streams (`is_live == true`) for long (or skip caching live streams / short 15 s TTL) so live manifest URLs stay fresh.
    - **In-Flight Deduplication (Singleflight)**: Track active extractions by cache key (`tokio::sync::Mutex<HashMap<CacheKey, SharedFuture / broadcast/watch>>`) so duplicate clicks or simultaneous extension + deep-link opens share one subprocess.
    - **Faster `yt-dlp` CLI Args**: Add `--ignore-config`, `--no-cache-dir`, `--skip-download`, `--socket-timeout`, `"10"`, alongside existing `--dump-single-json --no-playlist --no-warnings --format bv*+ba/b`. Avoid `--no-check-formats` or stripping metadata that would drop `chapters` or `subtitles`.

### 5.3 Pre-Warmed `libmpv` + Fast Demuxer/Cache/Probe Options
- **Owner**: `mpv-bridge`
- **Design**:
  - Because `LazyMpvEngine` warms `LibMpvEngine` at startup (`idle=yes`, D3D11/gpu-next context ready), subsequent `load_media()` calls skip DLL/context creation completely.
  - In `crates/mpv-bridge/src/filters.rs` (`build_init_options_for_platform`):
    - Add `("config", "no")`, `("load-scripts", "no")`, `("ytdl", "no")` so `libmpv` never scans user mpv config directories or executes `ytdl_hook.lua` on `loadfile`.
    - Add fast, format-safe streaming cache & demuxer options:
      - `("cache", "yes")`
      - `("demuxer-max-bytes", "67108864")` (64 MiB forward buffer)
      - `("demuxer-max-back-bytes", "16777216")` (16 MiB seek-back buffer)
      - `("demuxer-readahead-secs", "5")` (fast start without waiting for large buffers)
      - `("network-timeout", "10")`
      - `("stream-lavf-o", "reconnect=1,reconnect_streamed=1,reconnect_delay_max=2")`
    - Note: Keep `demuxer-lavf-probesize` / `analyzeduration` at safe defaults so multi-track MKVs, ASS subtitles, and HEVC HDR streams are never mis-probed.
  - In `crates/mpv-bridge/src/engine.rs` (`LibMpvEngine::load_media`):
    - Track whether custom HTTP headers (`referrer`, `user-agent`, `http-header-fields`) were previously set; skip resetting all 3 header properties on `load_media` when both previous and current payloads have no headers.
    - Dynamically set `request_log_messages("info")` only when `silence_skip.enabled` is true (and `"error"` otherwise) to reduce `mpv_wait_event` log traffic during normal playback.

### 5.4 Strictly Post-`load_media()` Enrichment & Non-Blocking Resume Persistence
- **Owner**: `desktop-tauri` (includes `crates/media-intel`)
- **Design**:
  - **Fix `ProfileStore` lock-across-I/O contention**:
    - In `crates/media-intel/src/profiles.rs`, add `prepare_save_bytes(&self) -> Result<(PathBuf, Vec<u8>)>` (or `snapshot()` + `write_snapshot_bytes_async(path, bytes)`).
    - In `apps/desktop/src-tauri/src/player.rs` (`handle_engine_event` resume autosave) and `commands.rs` (`add_bookmark` / `remove_bookmark`), serialize/clone under the lock, **drop the `MutexGuard`**, and perform file I/O outside the lock! This guarantees `open_media_unified()` never waits behind disk I/O to check Smart Context Profiles / resume position.
  - **Strict Async Enrichment**:
    - `open_media_unified` must never `.await` SponsorBlock, AniSkip, OpenSubtitles, Cinemeta, or Trakt before `state.engine.load_media()`.
    - Inside `enrich_loaded_media()` (already spawned after `load_media()`), run SponsorBlock lookup and Cinemeta+OpenSubtitles resolution concurrently via `tokio::join!`, wire `state.aniskip` when anime metadata/title applies, and reuse `AppState`'s shared `reqwest::Client` in `compute_hash_for_url()`.

### 5.5 Faster WebSocket Wake Retry & Extension Preconnect
- **Owner**: `web-ext`
- **Design**:
  - **`packages/web-sdk/src/client.ts`**:
    - Reduce `DEFAULT_WAKE_RETRY_INTERVAL_MS` from `250` to `50`.
    - Enhance `connectWithRetry()` with fast initial polling (`50 ms` for the first 1,000 ms, stepping to `100 ms` up to 3,000 ms, capped at `200 ms`) while still respecting caller-supplied `wakeRetryIntervalMs` overrides.
    - In `open()`: when `!this.isConnected()` and `wakeFallback !== 'none'`, if `this.fetchImpl` is available, perform a fast `isAvailable(150)` health probe before attempting a full WebSocket connect — if `127.0.0.1:21470` isn't listening yet, fail fast in ≤ 150 ms instead of waiting up to 3,000 ms on a Windows TCP SYN retry before launching `floatplay://play?...`. (When `fetchImpl` is absent in unit tests with mocked WebSocket, fall back cleanly to `this.connect()`.)
  - **`apps/browser-extension/src/background.ts`**:
    - Add a throttled `warmRpcConnection()` helper triggered on extension startup (`chrome.runtime.onStartup`), popup open (`getTabInfo`), and when a playable stream / video tab is detected — keeping `rpcClient` pre-connected so `Pop Out` sends `openMedia` immediately with 0 handshake delay.
    - Parallelize independent async calls in `handleGetTabInfo()` (`isAvailable` + `getActiveTab` + `queryTabVideoState`) and `handlePopOut()` (`queryTabVideoState` + `pauseVideo` + `collectStremioMedia` via `Promise.all` / concurrent awaits).

---

## 6. Disjoint Worker Assignments (Wave 2)

Every file belongs to **exactly one** worker to eliminate merge conflicts and duplicate edits:

| Worker | Owned Files / Directories | Key Deliverables |
| :--- | :--- | :--- |
| **`mpv-bridge`** | `crates/mpv-bridge/src/{engine.rs,ffi.rs,filters.rs,lib.rs}`, `crates/mpv-bridge/tests/**` | `LazyMpvEngine` async warmup wrapper; prioritized `discover_and_load` without eager `PATH` walk; `config=no`/`load-scripts=no`/`ytdl=no` + fast streaming demuxer/cache init options; header-clear skip + dynamic log level; timing bench tests |
| **`local-rpc`** | `crates/local-rpc/src/{ytdlp.rs,server.rs,lib.rs}`, `crates/local-rpc/tests/**` | `is_direct_stream_url()` shared fast-path helper; bypass `yt-dlp` in `dispatch_open_media` for direct streams; `YtDlpManager` binary path cache + TTL cache + singleflight dedup + faster CLI flags; timing bench tests |
| **`desktop-tauri`** | `Cargo.toml`, `crates/media-intel/src/{lib.rs,profiles.rs,segments.rs,stremio.rs,subtitles.rs,trakt.rs}`, `apps/desktop/src-tauri/{Cargo.toml,tauri.conf.json,src/{main.rs,lib.rs,player.rs,state.rs,commands.rs}}` | `[profile.release]` + `Win32_System_Registry`; shared `reqwest::Client` & lock-free `ProfileStore` disk save in `media-intel`; `LazyMpvEngine` warmup in `setup()`; lazy `inspector` `WebviewWindowBuilder` (remove from `tauri.conf.json`); Windows registry check before `deep_link().register_all()`; `is_direct_stream_url` fast path in `open_media_unified`; concurrent `enrich_loaded_media` + shared HTTP client; `StartupTimer` instrumentation & unit/integration tests |
| **`desktop-ui`** | `apps/desktop/src/{App.tsx,views/PlayerOverlay.tsx,lib/ipc.ts}`, `apps/desktop/vite.config.ts`, `apps/desktop/test/**` | `React.lazy()` + `<Suspense>` for `InspectorPopover` & `CommandPalette`; parallel `listen()` + `get_playback_state`/`get_bookmarks` in `initTauri()`; defer `list_game_processes` until Sync tab / Command Palette; Vite chunking & bundle metrics check; updated IPC tests |
| **`web-ext`** | `packages/web-sdk/src/client.ts`, `packages/web-sdk/test/**`, `apps/browser-extension/src/background.ts`, `apps/browser-extension/test/**` | `50 ms` wake retry backoff + fast `isAvailable(150)` probe in `FloatPlayClient.open()`; lazy WebSocket preconnect (`warmRpcConnection`) + parallelized `handleGetTabInfo`/`handlePopOut` in `background.ts`; timing & behavior tests |
| **`verifier`** | Read-only across workspace (reports issues to owning workers) | Verify zero cut features; run `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `pnpm -r typecheck`, `pnpm -r test`, `pnpm -r build`; capture before/after benchmark numbers & bundle sizes against the ≤ 500 ms (stretch ≤ 1 s) targets |

---

## 7. Verification Gate Checklist

Before merging `optimizations` back to `main`:
1. `cargo fmt --all -- --check` passes with exit code `0`.
2. `cargo clippy --workspace --all-targets -- -D warnings` passes with `0` warnings.
3. `cargo test --workspace` passes all existing + new benchmark/timing tests (`0` failed, `0` ignored).
4. `pnpm -r typecheck`, `pnpm -r test`, and `pnpm -r build` all pass with exit code `0`.
5. No feature regressions: `LibMpvEngine`/`MockMpvEngine`, filters/shaders/crop/silence-skip, `inspector` lazy window open/close/reposition, `CommandPalette`, `floatplay://` deep-link + Windows registry check, `ProfileStore` bookmarks/resume, SponsorBlock/AniSkip/OpenSubtitles/Cinemeta/Trakt, `yt-dlp` extraction & direct-stream bypass, and browser extension + Web SDK wake/control all verified.
