# Overlay Media Player ("FloatPlay") — Development Plan

## Goal Description

Build a high-compatibility, ultra-smooth floating overlay media player targeting **Windows first** on a cross-platform **Tauri v2 (Rust) + React/TypeScript + `libmpv`** monorepo architecture (keeping OS-specific windowing and DirectX/Vulkan hooking isolated so macOS and Linux backends can plug in later).

The system delivers two core pillars:
1. **Universal Website & Stremio Compatibility**:
   - Native **`libmpv`** playback (`MKV`, `HEVC` 10-bit/HDR, `AV1`, `EAC3`/`TrueHD`/`DTS`, `HLS`/`DASH`, `libass`/`PGS` subtitles, custom HTTP `Cookie`/`Referer`/`Authorization` headers, and local torrent streams on `127.0.0.1:11470`).
   - **Smart Stremio External Player**: `.m3u`/`.m3u8` file association, custom `floatplay://` URI protocol, Stremio Web extension adapter, HTTP range-based OpenSubtitles 64KB hash + filename identification (`Cinemeta` / `OpenSubtitles` auto-subtitles), **AniSkip**, and **Trakt** resume/scrobble sync.
   - **Website Application Ecosystem**: Manifest V3 **Browser Extension** (`<video>` & `.m3u8`/`.mpd` header sniffer + 1-click pop-out with tab timestamp sync), managed **`yt-dlp`** extractor/updater, and a publishable **Web JS SDK** (`@floatplay/web-sdk`) communicating over a localhost HTTP/WebSocket RPC server (`127.0.0.1:21470`) with URI wake-up fallback.
2. **Smooth Overlay & Real-Time Video/Audio Modification UI**:
   - **Dual-Mode Windowing**: Launches external/web streams directly in a frameless, rounded-corner **Floating Overlay** (`HWND_TOPMOST`) with magnetic corner/edge snapping, uniform frame+video opacity (`15%–100%`), global hotkeys, and 1-click switching to **Standard Window** and **Fullscreen**.
   - **Hybrid Exclusive Fullscreen Game Overlay**: Uses safe OS `Always-on-Top` automatically on desktop & borderless/DX12 games, plus an **opt-in DirectX 9/11/12, OpenGL & Vulkan Game Hook** (`asdf-overlay` + GPU-resident `ID3D11Texture2D` shared surface) guarded by an **anti-cheat process/service blocklist** and an **in-game cursor/HUD toggle hotkey** (`Ctrl+Shift+Space`).
   - **Speed & Modification Toolkit**: Pitch-corrected speed (`0.1x–8.0x` via `scaletempo2`/`rubberband`), Hold-to-Boost, **Smart Silence Skipper** (`lavfi` `silencedetect`), **SponsorBlock / AniSkip / MKV Chapter Auto-Skip**, A–B loop, frame-step, timestamp bookmarks, cursor-focal **Zoom & Pan**, manual + **Auto Black-Bar Crop**, rotate/flip, live color/deband/sharpen filters, **Anime4K / AMD FSR / FSRCNNX** GLSL shaders, night-mode loudness normalization (`dynaudnorm`), `300%` volume boost, 10-band EQ, and A/V + subtitle sync delay.
   - **Overlay-First HUD**: Zero-chrome when idle, minimal hover pill + mouse-wheel edge gestures (left = opacity/brightness, right = volume, top = speed), a **side-anchored Popover Inspector window** so controls never cover a mini-overlay, and a `Ctrl+K` command palette.

---

## System Architecture

```mermaid
flowchart TB
    subgraph External["External Sources & Web Apps"]
        StremioApp["Stremio Desktop v5 (.m3u / 127.0.0.1:11470)"]
        StremioWeb["Stremio Web & Streaming Sites"]
        BrowserExt["MV3 Browser Extension (Video/HLS Sniffer)"]
        ThirdPartyWeb["Third-Party Web Apps (@floatplay/web-sdk)"]
    end

    subgraph CoreHost["Tauri v2 Rust Host (apps/desktop/src-tauri)"]
        DeepLink["Single-Instance .m3u & floatplay:// Handler"]
        LocalRPC["crates/local-rpc (Axum HTTP/WS 127.0.0.1:21470 + yt-dlp)"]
        MediaIntel["crates/media-intel (Silence DSP, SponsorBlock, AniSkip, OpenSubtitles, Trakt)"]
        MpvBridge["crates/mpv-bridge (Dynamic libloading FFI -> libmpv-2.dll)"]
        WinOverlay["crates/overlay-win32 (Child HWND, Magnetic Snap, Anti-Cheat Guard)"]
    end

    subgraph Windows["GPU Composited Windows & Game Surface"]
        ChildMpv["Native Child HWND (libmpv d3d11 gpu-next)"]
        HudWebview["Transparent WebView2 HUD (Hover Pill, Edge Gestures, Ctrl+K)"]
        InspectorWin["Side-Anchored Popover WebView2 (Speed, Crop, Shaders, EQ)"]
        GameHook["asdf-overlay DX9/11/12/VK Shared Texture + In-Game Cursor Toggle"]
    end

    StremioApp -->|".m3u / URI"| DeepLink
    StremioWeb --> BrowserExt
    BrowserExt -->|"WS / HTTP + Cookies"| LocalRPC
    ThirdPartyWeb -->|"Origin-Approved WS + floatplay:// wake"| LocalRPC

    DeepLink --> MpvBridge
    LocalRPC --> MediaIntel
    LocalRPC --> MpvBridge
    MediaIntel <-->|"Property Observe & Filter Events"| MpvBridge

    MpvBridge --> ChildMpv
    WinOverlay --> ChildMpv
    WinOverlay --> HudWebview
    HudWebview <-->|"Tauri IPC State"| InspectorWin
    ChildMpv -.->|"Zero-Copy D3D11 Capture"| GameHook
    HudWebview -.->|"Composited HUD"| GameHook
```

---

## Key Safety & Packaging Notes

> [!WARNING]
> **Exclusive Fullscreen Game Hook & Anti-Cheat Safety**: Injecting a graphics hook (`asdf-overlay`) into protected multiplayer games can trigger account penalties. Our `anticheat.rs` module will **never auto-inject** on launch—it is strictly user-triggered ("Attach to Game" menu or hotkey) and hard-blocks attachment whenever kernel/user-mode anti-cheat signatures (`vgk`/`vgc` Vanguard, `EasyAntiCheat`, `BEService` BattlEye, `Randgrid`, `EAAntiCheat`, `faceit`) are detected in the target process or active Windows services.

Regular desktop apps, browsers, and Borderless Windowed / modern DX12 flip-model games use zero-injection `HWND_TOPMOST` windowing automatically.

> [!IMPORTANT]
> **Runtime Native Binaries (`libmpv-2.dll` & `yt-dlp.exe`)**: `libmpv` is loaded dynamically via `libloading` so the workspace compiles cleanly without static C `.lib` dependencies, and `yt-dlp` is managed in the app data directory with a built-in updater so website extractors stay working when sites update their player scripts. A GitHub Actions workflow (`.github/workflows/release-windows.yml`) will produce ready-to-install Windows `.msi` / NSIS `.exe` builds with `libmpv-2.dll` bundled.

---

## Planned Monorepo Structure & Components

### 1. Workspace Root & Shared Protocol Package
Hybrid Cargo + `pnpm` monorepo so the Rust backend, Tauri React HUD, MV3 Browser Extension, and Web JS SDK share a single source of truth for commands, state events, filter models, and URI/RPC payloads.

- `Cargo.toml`
- `pnpm-workspace.yaml`
- `package.json`
- `packages/protocol/src/index.ts`

```typescript
export type WindowMode = 'overlay' | 'standard' | 'fullscreen' | 'game_hook';

export interface OpenMediaPayload {
  url: string;
  title?: string;
  headers?: Record<string, string>; // Cookie, Referer, User-Agent, Authorization
  subtitles?: Array<{ url: string; lang: string; label: string }>;
  imdbId?: string;
  season?: number;
  episode?: number;
  startTimeSec?: number;
  sourceOrigin?: string; // e.g. 'stremio-m3u' | 'stremio-web' | 'youtube.com'
}

export interface VideoModifiers {
  speed: number;              // 0.10 .. 8.00
  pitchCorrection: 'scaletempo2' | 'rubberband';
  silenceSkip: { enabled: boolean; thresholdDb: number; minSilenceSec: number; skipSpeed: number };
  zoom: number;               // log2 scale, 0 = 100%
  panX: number;
  panY: number;
  crop?: { w: number; h: number; x: number; y: number } | 'auto';
  aspectOverride?: string;    // 'auto' | '16:9' | '21:9' | '4:3'
  rotateDeg: number;          // 0..359
  flipH: boolean;
  flipV: boolean;
  color: { brightness: number; contrast: number; saturation: number; gamma: number; hue: number };
  sharpen: number;
  deband: boolean;
  shaderPreset: 'none' | 'anime4k-fast' | 'anime4k-hq' | 'fsr' | 'fsrcnnx';
  audio: { volume: number; nightMode: boolean; eqBandsDb: [number, number, number, number, number, number, number, number, number, number]; delayMs: number };
  subDelayMs: number;
}
```

---

### 2. Dynamic `libmpv` Engine & Filter Pipeline (`crates/mpv-bridge`)
Wraps `libmpv` dynamically via `libloading` (`libmpv-2.dll` on Windows, `libmpv.so.2` on Linux, `libmpv.2.dylib` on macOS) behind an async `MediaEngine` trait, plus a deterministic `MockMpvEngine` for headless unit/CI tests.

- `crates/mpv-bridge/Cargo.toml`
- `crates/mpv-bridge/src/ffi.rs`
- `crates/mpv-bridge/src/engine.rs`
- `crates/mpv-bridge/src/filters.rs`

Key `libmpv` configuration and real-time filter graph management in `filters.rs`:
- **Hardware Decoding & Embedding**: Sets `wid=<child_hwnd>`, `vo=gpu-next`, `gpu-api=d3d11` (Windows), `hwdec=auto-safe`, `keep-open=yes`, `volume-max=300`, `sub-ass-override=scale`.
- **HTTP Headers Injection**: Translates `OpenMediaPayload.headers` into `http-header-fields` and `referrer` / `user-agent` per `loadfile` options so authenticated web streams and Debrid CDN links play seamlessly.
- **Labeled Filter Chains** (allowing individual tools to toggle in `<5ms` without rebuilding unrelated filters):
  - Speed & Pitch: `af add @pitch:scaletempo2=max-speed=8.0:min-speed=0.1` (or `@pitch:rubberband=pitch=quality`).
  - Silence Detection: `af add @silence:lavfi=[silencedetect=n=-35dB:d=0.35]`, streaming `MPV_EVENT_LOG_MESSAGE` / `af-metadata` to `media-intel`.
  - Night Mode & 10-Band EQ: `@nightmode:lavfi=[dynaudnorm=f=150:g=15:p=0.95]` and `@eq:lavfi=[superequalizer=...]`.
  - Auto Black-Bar Crop: Temporarily attaches `@cropdetect:lavfi=[cropdetect=24:2:0]`, reads `vf-metadata/cropdetect` (`lavfi.cropdetect.w/h/x/y`), removes `@cropdetect`, and applies `@crop:crop=w:h:x:y`.
  - Cursor-Focal Zoom & Pan: Computes exact `video-zoom`, `video-pan-x`, and `video-pan-y` deltas from normalized cursor coordinates `(cx, cy)` so zooming focuses directly on the hovered region.
  - Shaders: Resolves bundled `.glsl` files (`Anime4K`, `AMD FSR`, `FSRCNNX`) via `change-list glsl-shaders set ...`.

---

### 3. Media Intelligence, Stremio Sync & Auto-Skip (`crates/media-intel`)
Implements all platform-agnostic smart media features, parsers, and third-party API integrations.

- `crates/media-intel/Cargo.toml`
- `crates/media-intel/src/silence_skipper.rs`
- `crates/media-intel/src/segments.rs`
- `crates/media-intel/src/stremio.rs`
- `crates/media-intel/src/subtitles.rs`
- `crates/media-intel/src/trakt.rs`
- `crates/media-intel/src/profiles.rs`

Key behaviors:
- **`silence_skipper.rs`**: Deterministic state machine tracking `base_speed`, `silence_active`, `hold_boost_active`, and `40ms` speech-return attack guard so Hold-to-Boost, manual speed changes, and Silence Skipper compose cleanly without overwriting the user's base speed.
- **`stremio.rs` & `subtitles.rs`**:
  - Parses Stremio `.m3u` / `.m3u8` files (`#EXTINF` metadata + `http://127.0.0.1:11470/...` or HTTPS Debrid stream URLs).
  - Computes **OpenSubtitles 64KB MovieHash** over local files *or* HTTP `Range: bytes=0-65535` + tail `65536` bytes, parses release titles (`SxxExx`, year), resolves canonical IMDb ID via Stremio **Cinemeta** (`https://v3-cinemeta.strem.io`), and fetches external subtitles automatically from Stremio's OpenSubtitles v3 endpoint + OpenSubtitles REST API.
- **`segments.rs`**: Queries **SponsorBlock** (`sponsor.ajay.app`), **AniSkip** (`api.aniskip.com/v2`), and MKV `chapter-list` regexes (`Intro|OP|Recap|Preview|ED|Credits`), emitting unified `SkipSegment` ranges for timeline rendering and auto-seek (with 5-second `"Undo Skip"` support).
- **`trakt.rs`**: OAuth2 device-code flow (`trakt.tv/activate`), lookup of saved playback progress on load, and `scrobble/start`, `scrobble/pause`, `scrobble/stop` sync back to Trakt (which syncs with Stremio).
- **`profiles.rs`**: SQLite/JSON persistence for Smart Context Profiles (keyed by domain or IMDb series ID), named user presets, timestamp bookmarks, queue, and local watch resume positions.

---

### 4. Windows Overlay Compositor & Fullscreen Game Hook (`crates/overlay-win32`)
Isolates all Win32/DWM windowing, child `HWND` synchronization, anti-cheat verification, and `asdf-overlay` DirectX/Vulkan game rendering behind clean traits (`#[cfg(target_os = "windows")]` with no-op/desktop stubs on other OSes).

- `crates/overlay-win32/Cargo.toml`
- `crates/overlay-win32/src/compositor.rs`
- `crates/overlay-win32/src/snap.rs`
- `crates/overlay-win32/src/anticheat.rs`
- `crates/overlay-win32/src/game_hook.rs`

```rust
// crates/overlay-win32/src/compositor.rs (Core Win32 Parent/Child Layering)
pub struct Win32OverlayHost {
    parent_hwnd: HWND,
    mpv_child_hwnd: HWND, // WS_CHILD | WS_VISIBLE | WS_CLIPSIBLINGS at Z-bottom
    opacity_alpha: u8,    // Applied via SetLayeredWindowAttributes(parent_hwnd, 0, alpha, LWA_ALPHA)
}
```

- **Zero-Copy Desktop Composition (`compositor.rs`)**: Creates a dedicated `WS_CHILD` `HWND` positioned behind Tauri's transparent WebView2 (`DefaultBackgroundColor = {0,0,0,0}`), resizing both atomically via `BeginDeferWindowPos`/`DeferWindowPos` on `WM_SIZE`, applying `DWMWA_WINDOW_CORNER_PREFERENCE = DWMWCP_ROUND` in Overlay mode, and `SetWindowPos(..., HWND_TOPMOST, ..., SWP_NOACTIVATE)`.
- **Magnetic Corner & Edge Snapping (`snap.rs`)**: DPI-aware monitor work-area calculation (`20px` snap threshold to all 4 corners + screen edges, keeping a `16px` margin from screen borders) and smart side calculation (`left` vs `right`) for positioning the Popover Inspector window so it never clips off-screen.
- **Anti-Cheat Scanner (`anticheat.rs`)**: Enumerates Windows services and target PID modules before allowing game attachment; blocks `vgk.sys`, `vgc.exe`, `EasyAntiCheat*`, `BEService*`, `BEDaisy*`, `EAAntiCheat*`, `faceit*`, `Randgrid.sys`, and user-configured exclusions.
- **Fullscreen Game Hook (`game_hook.rs`)**: Integrates `asdf-overlay-client` + `asdf-overlay-surface-util` to attach to opted-in DX9/DX11/DX12/OpenGL/Vulkan processes, shares the player's D3D11 frame via `Windows.Graphics.Capture` GPU texture (`ID3D11Texture2D` shared handle, zero CPU copy), and toggles `asdf-overlay` input capture when pressing `Ctrl+Shift+Space` so mouse clicks/wheel inside the fullscreen game route directly into our player controls.

---

### 5. Localhost RPC Server, URI Handler & `yt-dlp` Manager (`crates/local-rpc`)
Powers both the MV3 Browser Extension and third-party Web Applications via `@floatplay/web-sdk`.

- `crates/local-rpc/Cargo.toml`
- `crates/local-rpc/src/server.rs`
- `crates/local-rpc/src/auth.rs`
- `crates/local-rpc/src/ytdlp.rs`
- `crates/local-rpc/src/uri.rs`

```mermaid
sequenceDiagram
    participant Web as Web App / Browser Extension
    participant URI as OS Protocol (floatplay://)
    participant RPC as Local RPC (127.0.0.1:21470)
    participant App as FloatPlay Overlay + libmpv

    Web->>RPC: WS Connect /v1/ws (Origin + Token)
    alt Player Not Running Yet
        Web->>URI: Trigger floatplay://wake
        URI->>App: Launch Single-Instance Overlay
        Web->>RPC: Retry WS Connect /v1/ws
    end
    alt Unknown Third-Party Web Origin
        RPC->>App: Show 1-Time "Allow <domain>?" Toast
        App-->>RPC: Approved (Persist Origin Token)
    end
    Web->>RPC: openMedia({ url, headers, startTimeSec })
    RPC->>App: Resolve via yt-dlp (if page URL) & Load in libmpv
    App-->>Web: Live Events (timePos, paused, speed, closed)
```

- **Security Boundary (`auth.rs`)**: Rejects `file://` URLs from remote/web callers, auto-trusts the paired Browser Extension token, and prompts the user once on the overlay HUD before granting third-party `https://` web apps control over playback.
- **`ytdlp.rs`**: Downloads/updates `yt-dlp` in `<app_data>/bin`, invokes `--dump-single-json --no-playlist` to extract best video+audio formats, HTTP headers, chapters, and subtitle URLs, and maps YouTube IDs directly into SponsorBlock.

---

### 6. Tauri v2 Desktop Application & Overlay HUD (`apps/desktop`)
Implements the Tauri v2 Rust host, multi-window orchestration (`main` overlay + `inspector` side popover), bundled GLSL shaders, and React 19 + Tailwind CSS v4 frontend.

- `apps/desktop/src-tauri/tauri.conf.json`
- `apps/desktop/src-tauri/src/main.rs`
- `apps/desktop/src-tauri/src/commands.rs`
- `apps/desktop/src-tauri/shaders/`
- `apps/desktop/src/views/PlayerOverlay.tsx`
- `apps/desktop/src/views/InspectorPopover.tsx`
- `apps/desktop/src/components/CommandPalette.tsx`
- `apps/desktop/src/components/TimelineScrubber.tsx`
- `apps/desktop/src/components/EdgeGestureZone.tsx`

Key UI & Tauri features:
- **OS Associations in `tauri.conf.json`**: Registers `.m3u` and `.m3u8` file associations, `floatplay` deep-link scheme, system tray menu, and two transparent windows (`main` at `480×270` always-on-top frameless by default; `inspector` at `340×440` hidden until toggled).
- **`PlayerOverlay.tsx` & `EdgeGestureZone.tsx`**:
  - Completely invisible (`opacity: 0`, cursor hidden) after `1.8s` idle—showing pure edge-to-edge video.
  - Hover reveals a frosted-glass bottom pill (`TimelineScrubber` with SponsorBlock/AniSkip/Chapter/Bookmark/A–B segments, Play/Pause, fine speed badge, Silence-Skip pulse badge, Opacity slider, and Inspector toggle) and top-right window-posture/Game-Attach pill.
  - Mouse-wheel edge zones: Left 12% = Opacity (`Shift+Wheel` = Brightness), Right 12% = Volume (`0–300%`), Top 15% = Speed (`±0.05x`), plus `Ctrl+Wheel` anywhere = Cursor-Focal Zoom and `Space` / Right-Click hold (`>180ms`) = Hold-to-Boost.
- **`InspectorPopover.tsx`**: Docked cleanly *beside* the overlay window with 5 tabs:
  1. **Speed & Skip**: Fine slider (`0.1x–8x`), Hold-to-Boost multiplier, Silence Skipper dB/duration/speed controls, SponsorBlock/AniSkip toggles, A–B loop & Bookmarks.
  2. **Transform & Crop**: Zoom/Pan reset, interactive Crop toggle + **1-Click Auto Black-Bar Crop**, Aspect Ratio pills, Rotate dial, Flip H/V.
  3. **Color & Shaders**: Brightness/Contrast/Saturation/Gamma/Hue/Sharpen sliders, Deband toggle, and 1-click **Anime4K / FSR / FSRCNNX** shader cards.
  4. **Audio & EQ**: Volume `0–300%`, Night-Mode (`dynaudnorm`) switch, 10-band EQ sliders + presets, Audio Delay (`±50ms`).
  5. **Tracks, Subs & Sync**: Audio/Subtitle track switcher, OpenSubtitles 1-click search, Subtitle Delay (`±50ms`), Trakt connect, and Fullscreen Game Process Picker.

---

### 7. Website JS SDK (`packages/web-sdk`) & MV3 Browser Extension (`apps/browser-extension`)
Completes website compatibility for both end-users and third-party web developers.

- `packages/web-sdk/src/client.ts`
- `apps/browser-extension/public/manifest.json`
- `apps/browser-extension/src/background.ts`
- `apps/browser-extension/src/content/videoDetector.ts`
- `apps/browser-extension/src/content/stremioWebAdapter.ts`
- `apps/browser-extension/src/popup/Popup.tsx`

- **`@floatplay/web-sdk` (`client.ts`)**: Lightweight TypeScript SDK (`connect()`, `isAvailable()`, `open(payload)`, `setModifiers(partial)`, `seek(sec)`, `on('state' | 'closed', cb)`) that connects to `ws://127.0.0.1:21470/v1/ws` and automatically falls back to `floatplay://play?...` to wake/launch the desktop app if closed.
- **MV3 Browser Extension (`apps/browser-extension`)**:
  - Sniffs `.m3u8` / `.mpd` / `.mp4` media requests per tab along with `Referer` and session `Cookie` headers so protected HLS streams open directly in `libmpv`.
  - Injects a Shadow-DOM isolated *"Pop out to FloatPlay"* pill on `<video>` elements; clicking pauses the tab video, opens the stream at the exact `currentTime` in the desktop overlay, and seeks the tab `<video>` to your latest position when you close the overlay.
  - **`stremioWebAdapter.ts`**: Detects `web.stremio.com`, extracts the active `tt...` IMDb ID, episode info, stream URL, and addon subtitles, and hands them directly to the desktop player.

---

### 8. CI/CD & Windows Installer Packaging
Automates cross-platform testing and builds ready-to-install Windows `.msi` and NSIS `.exe` packages bundling `libmpv-2.dll`, GLSL shaders, and the MV3 extension archive.

- `.github/workflows/ci.yml`
- `.github/workflows/release-windows.yml`
- `scripts/setup-mpv-windows.ps1`

---

## Verification Plan

### Automated Tests
1. **Rust Workspace Unit & Integration Tests** (`mpv-bridge`, `media-intel`, `local-rpc`, `overlay-win32`):
   ```bash
   cargo test --workspace
   ```
   Covers `.m3u` Stremio playlist parsing, `floatplay://` URI encoding/decoding, OpenSubtitles 64KB moviehash math, PTN filename/episode extraction, Silence Skipper + Hold-to-Boost state transitions, cursor-focal Zoom/Pan math, magnetic corner/inspector snap geometry, anti-cheat blocklist matching, and live Axum HTTP/WebSocket RPC + origin auth handshakes.
2. **TypeScript Typecheck, Unit Tests, and Production Bundles**:
   ```bash
   pnpm install
   pnpm -r typecheck
   pnpm -r test
   pnpm --filter @floatplay/web-sdk build
   pnpm --filter @floatplay/desktop build
   pnpm --filter @floatplay/browser-extension build
   ```

### Manual Verification (Windows)
1. **Stremio v5 & Stremio Web Handoff**: Configure Stremio v5 `Settings -> Player -> Play in external player -> M3U Playlist`, verify FloatPlay launches directly as a rounded-corner Always-on-Top overlay, auto-loads subtitles via media ID, and syncs resume position. Test 1-click pop-out from `web.stremio.com` and YouTube via the MV3 extension.
2. **Speed & Video Modifiers**: Verify `0.1x–8x` pitch-corrected speed, Hold-to-Boost (`Space`), Smart Silence Skipper, `Ctrl+Wheel` focal zoom, Auto Black-Bar Crop, Anime4K/FSR shaders, and the side-anchored Inspector Popover.
3. **Desktop & Exclusive Fullscreen Game Overlay**: Verify magnetic corner snapping, opacity (`15%–100%`), edge-scroll gestures, global hotkeys, and opt-in **Attach to Game** with `Ctrl+Shift+Space` in-game cursor/HUD toggle on a non-anti-cheat DirectX/Vulkan fullscreen game.
