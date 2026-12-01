# FloatPlay

A high-compatibility, ultra-smooth floating overlay media player for Windows (built with **Tauri v2**, **Rust**, **`libmpv`**, and **React 19 + TypeScript + Tailwind CSS v4**).

## Features

- **Floating Always-on-Top Overlay**: Frameless, rounded-corner `HWND_TOPMOST` overlay with a synced Win32 video backdrop (`WS_POPUP` behind transparent WebView2), `15%–100%` opacity, magnetic corner/edge snapping, and 1-click **Overlay / Standard / Fullscreen** switching.
- **Minimal Hover HUD & Edge Gestures**:
  - Auto-hides after `1.8s` of inactivity.
  - **Left edge wheel**: Opacity (`Shift+Wheel`: Brightness) · **Right edge wheel**: Volume (`0–300%`) · **Top edge wheel**: Speed (`±0.05x`) · **`Ctrl+Wheel`**: Cursor-focal zoom · **`Space` / Right-click hold**: Hold-to-Boost.
  - **`Ctrl+K`** fuzzy Command Palette + side-anchored **Inspector** (`Speed & Skip`, `Crop & Transform`, `GLSL Shaders`, `Tracks, Subs & Sync`).
  - Volume slider directly on the main player bar.
- **Smart Playback & Auto-Skip**:
  - Pitch-corrected speed (`0.1x–8.0x` via `scaletempo2` / `rubberband`), Smart Silence Skipper (`silencedetect` with 40ms speech-return guard), SponsorBlock / AniSkip / MKV Chapter auto-skip with 5-second Undo.
  - GLSL shader presets (`Anime4K Fast`, `Anime4K HQ`, `AMD FSR`, `FSRCNNX`), Auto Black-Bar Crop, rotate/flip.
- **Universal Website & Stremio Support**:
  - **`libmpv` + `yt-dlp`**: Plays `MKV`, `HEVC`, `AV1`, `HLS`/`DASH`, `libass`/`PGS` subtitles, authenticated HTTP streams, and Stremio `.m3u`/`.m3u8` playlists.
  - **OpenSubtitles & Trakt**: 64KB MovieHash + Cinemeta subtitle matching and Trakt OAuth2 device-code scrobbling.
  - **Browser Companion Extension (Chrome/Edge & Firefox MV3)**: Sniffs `.m3u8`/`.mpd`/`.mp4` streams & HTTP headers, syncs `web.stremio.com` timestamps, intercepts site Picture-in-Picture triggers, and supports **`Alt+Shift+P`** pop-out with automatic `floatplay://` launch.
  - **Opt-In Fullscreen Game Overlay**: DirectX/OpenGL/Vulkan hook (`Ctrl+Shift+Space` cursor toggle) guarded by a strict anti-cheat blocklist (Vanguard, EAC, BattlEye, FACEIT, EAAntiCheat, Randgrid).

---

## Quick Start (Prebuilt / Portable)

### 1. Desktop App (Windows)
1. Download the Windows release zip/installer from **GitHub Releases** (or run your local `dist\FloatPlay\floatplay-desktop.exe` alongside `libmpv-2.dll` and `yt-dlp.exe`).
2. Launch `floatplay-desktop.exe` once—on Windows it automatically registers the `floatplay://` protocol handler in `HKCU` so browser pop-outs can launch FloatPlay automatically when closed.

### 2. Browser Extension
- **Chrome / Edge**:
  1. Open `chrome://extensions` (or `edge://extensions`) and enable **Developer mode**.
  2. Click **Load unpacked** and select `apps/browser-extension/dist` (or extract `floatplay-browser-extension-chrome-mv3.zip`).
- **Firefox (v121+)**:
  1. Open `about:debugging#/runtime/this-firefox`.
  2. Click **Load Temporary Add-on…** and select `apps/browser-extension/dist-firefox/manifest.json` (or extract `floatplay-browser-extension-firefox-mv3.zip`).
- **Usage**: Hover any `<video>` and click **Pop out to FloatPlay**, press **`Alt+Shift+P`**, or click a player's PiP button.

---

## Building from Source (Windows)

### Prerequisites
- **Node.js** `>= 20` and **`pnpm`**
- **Rust** (`rustup`, `rustc`, `cargo`) with `x86_64-pc-windows-msvc` + Visual Studio C++ Build Tools & Windows SDK

### Setup & Verification
```powershell
# 1. Install JS/TS workspace dependencies
pnpm install

# 2. Download libmpv-2.dll and yt-dlp.exe into apps/desktop/src-tauri/resources/
powershell -ExecutionPolicy Bypass -File scripts/setup-mpv-windows.ps1 -IncludeYtDlp

# 3. Run TypeScript typechecks, unit tests, and frontend/extension builds
pnpm -r typecheck
pnpm -r test
pnpm --filter @floatplay/web-sdk build
pnpm --filter @floatplay/desktop build
pnpm --filter @floatplay/browser-extension build

# 4. Run Rust formatting, Clippy, and workspace tests
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# 5. Build the standalone Windows release executable
cargo build --release -p floatplay-desktop --features custom-protocol
```

The compiled executable is output to `target/release/floatplay-desktop.exe` (keep `libmpv-2.dll` and `yt-dlp.exe` alongside it).

---

## Monorepo Layout

| Path | Description |
|---|---|
| `packages/protocol` | Shared TypeScript contracts, `VideoModifiers`, RPC & `floatplay://` URI helpers |
| `packages/web-sdk` | `@floatplay/web-sdk` WebSocket/URI client for web apps |
| `crates/mpv-bridge` | Dynamic `libloading` `libmpv` FFI, `MockMpvEngine`, labeled filters & shaders |
| `crates/media-intel` | Silence Skipper, SponsorBlock/AniSkip, Stremio M3U, OpenSubtitles, Trakt, profiles |
| `crates/overlay-win32` | Win32 backdrop compositor, DPI snapping, anti-cheat guard, game hook |
| `crates/local-rpc` | Axum HTTP/WS RPC (`127.0.0.1:21470`), origin auth, `yt-dlp` manager, URI parser |
| `apps/desktop` | Tauri v2 host (`src-tauri`) and React 19 + Tailwind v4 overlay HUD (`src`) |
| `apps/browser-extension` | Chrome/Edge (`dist`) and Firefox (`dist-firefox`) MV3 companion extensions |
