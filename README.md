# FloatPlay

A high-compatibility, ultra-smooth floating overlay media player for **Windows (x64 & x86)**, **macOS (Apple Silicon & Intel)**, and **Linux (X11 & XWayland)** — built with **Tauri v2**, **Rust**, **`libmpv`**, and **React 19 + TypeScript + Tailwind CSS v4**.

## Features

- **Cross-Platform Floating Always-on-Top Overlay**:
  - **Windows**: Frameless, rounded-corner `HWND_TOPMOST` overlay with a synced Win32 video backdrop (`WS_POPUP` behind transparent WebView2), `15%–100%` opacity, magnetic corner/edge snapping, and 1-click **Overlay / Standard / Fullscreen** switching.
  - **macOS**: Native AppKit/Cocoa compositor (`MacOsOverlayHost`) embedding a layer-backed `NSView` beneath transparent `WKWebView`, floating across macOS Spaces and full-screen apps (`CanJoinAllSpaces` + `FullScreenAuxiliary`) with hardware-accelerated `VideoToolbox` playback.
  - **Linux**: Native X11/GTK3 compositor (`LinuxX11OverlayHost`, automatically bridging Wayland sessions via XWayland `GDK_BACKEND=x11`) with `_NET_WM_STATE_ABOVE`, `_NET_WM_WINDOW_OPACITY`, and hardware-accelerated `VA-API` / `NVDEC` playback.
- **Screen-Sharing Privacy**:
  - **Hide from Screen Capture**: Excludes FloatPlay from OBS, Discord, Zoom, and OS screen recordings using `WDA_EXCLUDEFROMCAPTURE` on Windows and `NSWindowSharingNone` on macOS. *(On Linux, where X11/Wayland do not provide an app-callable capture-exclusion API, the toggle is clearly disabled with an explanatory tooltip.)*
  - **Discord / OBS Single-Window Share Mode** *(Windows)*: Composites the HUD and video surface for single-window sharing on Windows. On macOS and Linux, FloatPlay is directly capturable via standard Window Capture.
- **Embedded DRM Web Player**:
  - Open web streaming services inside FloatPlay's embedded web player: full Widevine/PlayReady DRM on **Windows (`WebView2`)**, Apple FairPlay support on **macOS (`WKWebView`)**, and a clear notice with one-click external browser fallback on **Linux (`WebKitGTK`)** where Widevine CDM is unavailable.
- **Minimal Hover HUD & Edge Gestures**:
  - Auto-hides after `1.8s` of inactivity.
  - **Left edge wheel**: Opacity (`Shift+Wheel`: Brightness) · **Right edge wheel**: Volume (`0–300%`) · **Top edge wheel**: Speed (`±0.05x`) · **`Ctrl+Wheel` / `Cmd+Wheel`**: Cursor-focal zoom · **`Space` / Right-click hold**: Hold-to-Boost.
  - **`Ctrl+K` / `Cmd+K`** fuzzy Command Palette + side-anchored **Inspector** (`Speed & Skip`, `Crop & Transform`, `GLSL Shaders`, `Tracks, Subs & Sync`).
  - Volume slider directly on the main player bar.
- **Smart Playback & Auto-Skip**:
  - Pitch-corrected speed (`0.1x–8.0x` via `scaletempo2` / `rubberband`), Smart Silence Skipper (`silencedetect` with 40ms speech-return guard), SponsorBlock / AniSkip / MKV Chapter auto-skip with 5-second Undo.
  - GLSL shader presets (`Anime4K Fast`, `Anime4K HQ`, `AMD FSR`, `FSRCNNX`), Auto Black-Bar Crop, rotate/flip.
- **Universal Website & Stremio Support**:
  - **`libmpv` + `yt-dlp`**: Plays `MKV`, `HEVC`, `AV1`, `HLS`/`DASH`, `libass`/`PGS` subtitles, authenticated HTTP streams, and Stremio `.m3u`/`.m3u8` playlists.
  - **OpenSubtitles & Trakt**: 64KB MovieHash + Cinemeta subtitle matching and Trakt OAuth2 device-code scrobbling.
  - **Browser Companion Extension (Chrome/Edge & Firefox MV3)**: Sniffs `.m3u8`/`.mpd`/`.mp4` streams & HTTP headers, syncs `web.stremio.com` timestamps, intercepts site Picture-in-Picture triggers, and supports **`Alt+Shift+P`** pop-out with automatic `floatplay://` launch.
  - **Opt-In Fullscreen Game Overlay** *(Windows only)*: DirectX/OpenGL/Vulkan hook (`Ctrl+Shift+Space` cursor toggle) guarded by a strict anti-cheat blocklist (Vanguard, EAC, BattlEye, FACEIT, EAAntiCheat, Randgrid).

---

## Quick Start (Prebuilt Installers)

Download the latest release assets from **GitHub Releases**:

### 1. Desktop App
- **Windows (x64 & x86)**: Run the `.msi` or `-setup.exe` installer for your architecture (`x64` or `x86`). FloatPlay bundles `libmpv-2.dll`, GLSL shaders, and registers the `floatplay://` protocol handler automatically.
- **macOS (Apple Silicon `arm64` & Intel `x64`)**: Open the `.dmg` for your architecture and drag **FloatPlay** to Applications. `libmpv.2.dylib` and its dependencies are bundled inside `FloatPlay.app/Contents/Frameworks` (no Homebrew setup required). Grant **Accessibility** permission in System Settings if you use global shortcuts (`Cmd+Shift+Space`, `Cmd+Shift+H`).
- **Linux**: Install the `.deb` (Debian/Ubuntu), `.rpm` (Fedora/RHEL), or run the `.AppImage`. For `.deb`/`.rpm`, system `libmpv` (`libmpv2`/`libmpv1` or `mpv-libs`) is declared as a package dependency.

### 2. Browser Companion Extension
- **Chrome / Edge**:
  1. Download and extract `floatplay-browser-extension-chrome-mv3.zip` (or build locally into `apps/browser-extension/dist`).
  2. Open `chrome://extensions` (or `edge://extensions`), enable **Developer mode**, click **Load unpacked**, and select the extracted folder.
- **Firefox**:
  - **Direct `.xpi` install**: Download `floatplay-browser-extension-firefox-mv3.xpi` and drag it into Firefox (or install via `about:addons` → gear icon → **Install Add-on From File…**).
  - **Temporary unpacked install (`.zip`)**: Extract `floatplay-browser-extension-firefox-mv3.zip`, open `about:debugging#/runtime/this-firefox`, click **Load Temporary Add-on…**, and select `manifest.json`.
- **Usage**: Hover any `<video>` and click **Pop out to FloatPlay**, press **`Alt+Shift+P`**, or click a player's PiP button.

---

## Building from Source

### Common Prerequisites
- **Node.js** `>= 20` and **`pnpm`**
- **Rust** (`rustup`, `rustc`, `cargo`)

### Windows (x64 & x86)
Requires Visual Studio C++ Build Tools & Windows SDK.
```powershell
# 1. Install JS/TS workspace dependencies
pnpm install

# 2. Download libmpv-2.dll (and optionally yt-dlp.exe) into apps/desktop/src-tauri/resources/
#    Use -Arch x64 (default) or -Arch x86
powershell -ExecutionPolicy Bypass -File scripts/setup-mpv-windows.ps1 -Arch x64 -IncludeYtDlp

# 3. Verify TypeScript & Rust workspace
pnpm -r typecheck
pnpm -r test
pnpm -r --if-present build
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# 4. Build Windows installers (.msi & NSIS .exe)
pnpm --filter @floatplay/desktop exec tauri build --bundles msi,nsis
```

### macOS (Apple Silicon & Intel)
Requires Xcode Command Line Tools and Homebrew.
```bash
# 1. Install JS/TS workspace dependencies
pnpm install

# 2. Stage libmpv.2.dylib and non-system dependencies into apps/desktop/src-tauri/frameworks/
bash scripts/setup-mpv-macos.sh

# 3. Build macOS .dmg installer
pnpm --filter @floatplay/desktop exec tauri build --bundles dmg --config apps/desktop/src-tauri/tauri.macos.conf.json
```

### Linux (Debian/Ubuntu, Fedora/RHEL, AppImage)
Install Tauri + `libmpv` development dependencies (example for Debian/Ubuntu):
```bash
sudo apt-get update
sudo apt-get install -y \
  libwebkit2gtk-4.1-dev build-essential curl wget file libxdo-dev \
  libssl-dev libayatana-appindicator3-dev librsvg2-dev patchelf libmpv-dev rpm

# 1. Install JS/TS workspace dependencies
pnpm install

# 2. Verify system libmpv (add --bundle-appimage to stage libmpv.so.2 into resources/)
bash scripts/setup-mpv-linux.sh

# 3. Build Linux packages (.deb, .rpm, .AppImage)
pnpm --filter @floatplay/desktop exec tauri build --config apps/desktop/src-tauri/tauri.linux.conf.json
```

---

## Monorepo Layout

| Path | Description |
|---|---|
| `packages/protocol` | Shared TypeScript contracts, `PlatformCapabilities`, `VideoModifiers`, RPC & `floatplay://` URI helpers |
| `packages/web-sdk` | `@floatplay/web-sdk` WebSocket/URI client for web apps |
| `crates/mpv-bridge` | Dynamic `libloading` `libmpv` FFI, OS-aware GPU/hwdec init & discovery, `MockMpvEngine`, filters & shaders |
| `crates/media-intel` | Silence Skipper, SponsorBlock/AniSkip, Stremio M3U, OpenSubtitles, Trakt, profiles |
| `crates/overlay-win32` | Cross-platform native overlay hosts (`Win32OverlayHost`, `MacOsOverlayHost`, `LinuxX11OverlayHost`), snapping, anti-cheat guard |
| `crates/local-rpc` | Axum HTTP/WS RPC (`127.0.0.1:21470`), origin auth, `yt-dlp` manager, URI parser |
| `apps/desktop` | Tauri v2 host (`src-tauri`) and React 19 + Tailwind v4 overlay HUD (`src`) |
| `apps/browser-extension` | Chrome/Edge (`dist`) and Firefox (`dist-firefox`) MV3 companion extensions |
