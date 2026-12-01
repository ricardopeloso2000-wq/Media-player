# FloatPlay Compatibility Upgrade Plan (`compatibility_upgrade`)

## Goal Description
Upgrade FloatPlay with two major compatibility pillars while preserving all existing features and startup/video-loading optimizations:

1. **Screen-Sharing & Capture Compatibility (Discord, OBS, Zoom, Teams, Meet)**:
   - **Hide from Screen Capture (Privacy Mode)**: Uses Windows `SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE)` on FloatPlay's windows so users can share their entire monitor without exposing their floating video overlay.
   - **Discord / OBS Single-Window Share Mode**: Exposes the `libmpv` video surface (`FloatPlayMpvSurface`) as a clean, capturable application window (`"FloatPlay Video (Screen Share)"`) by clearing `WS_EX_TOOLWINDOW` and setting `WS_EX_APPWINDOW`, solving the current two-window limitation where Discord's *Share Application* only captures the transparent HUD without video.

2. **DRM Streaming Service Compatibility (Netflix, Disney+, Prime Video, Max, Apple TV+, Hulu, Paramount+, Peacock, Crunchyroll, Globoplay, etc.)**:
   - **Embedded WebView2 DRM Player Mode**: Rather than attempting to extract encrypted streams through `yt-dlp` / `libmpv` (which cannot legally or technically decrypt Widevine/PlayReady EME streams), FloatPlay automatically routes DRM-protected streaming sites to an embedded **Edge WebView2** player window with native PlayReady/Widevine CDM support, a persistent login profile, always-on-top/opacity controls, and a lightweight JS media bridge for play/pause, seek, volume, speed, and close-time sync.

3. **Git Branching**:
   - Create branch `compatibility_upgrade` from `main`, commit this plan as `COMPATIBILITY_UPGRADE_PLAN.md`, push to `origin/compatibility_upgrade`, and implement all changes on `compatibility_upgrade`.

---

## User Review Required

> [!IMPORTANT]
> **First-Time Sign-In for Netflix / Disney+ / Prime Video**: Because FloatPlay's embedded WebView2 player uses its own isolated Edge WebView2 profile (`<app_data_dir>/web_player_profile`), you will sign in to Netflix, Disney+, Prime Video, etc. **once** inside FloatPlay. Cookies and sessions are then persisted across restarts — FloatPlay never reads or copies cookies from your Chrome/Firefox profile.

> [!WARNING]
> **DRM Content & Discord Screen Sharing**: Streaming services like Netflix and Disney+ enforce hardware PlayReady / HDCP protected video paths in Edge WebView2. Just like in regular Microsoft Edge, Discord/OBS screen capture of **DRM-protected** streams may appear black due to OS-level HDCP enforcement. Non-DRM content (YouTube, Stremio, Twitch, local files, direct HLS/MP4) will share cleanly in both Entire Screen and Single-Window Share modes.

> [!NOTE]
> **Mutually Exclusive Screen-Capture Toggles**: Enabling **Discord / OBS Single-Window Share Mode** automatically turns off **Hide from Screen Capture**, and vice versa.

---

## Open Questions

1. **WebView2 DRM Player Window Layout**: Should the embedded DRM player open as a **docked borderless view synchronized to the main overlay window** (with a slim hoverable top bar for dragging, opacity, always-on-top, and returning to native player), or as a **separate pop-out window**? *(Recommended: docked borderless overlay with slim hoverable top bar so it feels identical to FloatPlay's native overlay.)*
2. **Additional Regional Streaming Sites**: Beyond `netflix.com`, `disneyplus.com`, `primevideo.com`, `amazon.com/gp/video`, `max.com`, `tv.apple.com`, `hulu.com`, `paramountplus.com`, `peacocktv.com`, `crunchyroll.com`, `globoplay.globo.com`, `starplus.com`, and `dazn.com`, are there any specific sites you want included in the default DRM Web Player list?
3. **Commit Plan Before Implementation**: Should I create `compatibility_upgrade`, commit & push `COMPATIBILITY_UPGRADE_PLAN.md` immediately upon approval, and then proceed straight into implementation on that branch?

---

## Architecture Overview

```mermaid
flowchart TD
    Ext["Browser Extension<br/>(sniffer.ts + popoutResolver.ts)"]
    RPC["local-rpc / deep-link<br/>OpenMediaPayload"]
    Router["desktop-tauri: open_media_unified()"]
    Mpv["Native libmpv Surface<br/>(YouTube, Stremio, HLS/DASH, Local)"]
    Web["Embedded WebView2 DRM Player<br/>('web-player', PlayReady/Widevine CDM)"]
    Win32["overlay-win32: Win32OverlayHost<br/>WDA_EXCLUDEFROMCAPTURE / Screen-Share Mode"]

    Ext -->|"Non-DRM URL / Stream"| RPC
    Ext -->|"DRM Host Detected<br/>playbackBackend: 'webview'"| RPC
    RPC --> Router
    Router -->|"playbackBackend == 'mpv'"| Mpv
    Router -->|"playbackBackend == 'webview'"| Web
    Mpv --- Win32
    Web --- Win32
```

---

## Proposed Changes

### 1. Shared Protocol (`packages/protocol` & `crates/mpv-bridge`)

#### [MODIFY] [index.ts](file:///c:/Users/Rick/Desktop/cuck%20folder/project2/packages/protocol/src/index.ts)
- Add `PLAYBACK_BACKENDS = ['mpv', 'webview'] as const` and `export type PlaybackBackend = (typeof PLAYBACK_BACKENDS)[number]`.
- Add optional `playbackBackend?: PlaybackBackend` to `OpenMediaPayload` and `PlaybackState` (defaults to `'mpv'`).
- Add optional `excludeFromCapture?: boolean` and `screenShareMode?: boolean` to `PlaybackState`.

#### [MODIFY] [types.rs](file:///c:/Users/Rick/Desktop/cuck%20folder/project2/crates/mpv-bridge/src/types.rs)
- Mirror `PlaybackBackend` (`Mpv`, `Webview` with `#[serde(rename_all = "lowercase")]`), `playback_backend: PlaybackBackend` (`#[serde(default)]`) on `OpenMediaPayload` and `PlaybackState`, plus `exclude_from_capture: bool` and `screen_share_mode: bool` on `PlaybackState`.

---

### 2. Win32 Screen-Capture Privacy & Single-Window Share (`crates/overlay-win32`)

#### [MODIFY] [compositor.rs](file:///c:/Users/Rick/Desktop/cuck%20folder/project2/crates/overlay-win32/src/compositor.rs)
- Extend `OverlayHost` trait with default-safe methods:
  ```rust
  fn set_exclude_from_capture(&mut self, _excluded: bool) -> Result<(), OverlayError> { Ok(()) }
  fn is_excluded_from_capture(&self) -> bool { false }
  fn set_screen_share_mode(&mut self, _enabled: bool) -> Result<(), OverlayError> { Ok(()) }
  fn is_screen_share_mode(&self) -> bool { false }
  ```
- Implement on `Win32OverlayHost` (using `Win32_UI_WindowsAndMessaging`, already enabled in root [Cargo.toml](file:///c:/Users/Rick/Desktop/cuck%20folder/project2/Cargo.toml)):
  - **`set_exclude_from_capture(excluded)`**: Calls `SetWindowDisplayAffinity` with `WDA_EXCLUDEFROMCAPTURE` (`0x00000011`) or `WDA_NONE` (`0x00000000`) on both `parent_hwnd` and `child_hwnd`. Export a reusable helper `pub fn apply_hwnd_display_affinity(hwnd_raw: isize, excluded: bool) -> Result<(), OverlayError>` so Tauri can also apply it to the `"inspector"` and `"web-player"` windows.
  - **`set_screen_share_mode(enabled)`**:
    - When `enabled == true`: disables `exclude_from_capture`, removes `WS_EX_TOOLWINDOW` and adds `WS_EX_APPWINDOW` on `child_hwnd` via `GetWindowLongW`/`SetWindowLongW(GWL_EXSTYLE, ...)`, sets its window title to `"FloatPlay Video (Screen Share)"` via `SetWindowTextW`, forces alpha to `255`, and refreshes frame styles via `SetWindowPos(..., SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE)`.
    - When `enabled == false`: restores `WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE`, resets title to `"FloatPlayMpvSurface"`, and restores the user's `opacity_alpha`.
- Implement deterministic state tracking on `NoopOverlayHost` for unit tests.

---

### 3. Browser Extension DRM Site Detection (`apps/browser-extension`)

#### [MODIFY] [sniffer.ts](file:///c:/Users/Rick/Desktop/cuck%20folder/project2/apps/browser-extension/src/lib/sniffer.ts)
- Add `DRM_STREAMING_HOSTS` and `export function isDrmStreamingSite(url: string): boolean` matching:
  - `netflix.com`, `disneyplus.com`, `primevideo.com`, `max.com`, `hbomax.com`, `tv.apple.com`, `hulu.com`, `paramountplus.com`, `peacocktv.com`, `crunchyroll.com`, `globoplay.globo.com`, `starplus.com`, `skyshowtime.com`, `discoveryplus.com`, `dazn.com`, plus `amazon.*` paths containing `/gp/video` or `/dp/` video playback.

#### [MODIFY] [popoutResolver.ts](file:///c:/Users/Rick/Desktop/cuck%20folder/project2/apps/browser-extension/src/lib/popoutResolver.ts)
- Before `yt-dlp` / sniffed-stream fallback, check `isDrmStreamingSite(pageUrl)`:
  - When `true` (and no explicit unencrypted `preferredStreamUrl` was manually picked), return:
    ```ts
    {
      payload: {
        url: pageUrl,
        title: explicitPayload?.title ?? pageTitle,
        startTimeSec,
        sourceOrigin: deriveSourceOrigin(pageUrl),
        playbackBackend: 'webview',
      },
      resolveWithYtdlp: false,
    }
    ```

#### [MODIFY] [Popup.tsx](file:///c:/Users/Rick/Desktop/cuck%20folder/project2/apps/browser-extension/src/popup/Popup.tsx) & [background.ts](file:///c:/Users/Rick/Desktop/cuck%20folder/project2/apps/browser-extension/src/background.ts)
- Surface `drmStreamingSite: boolean` in `TabInspectionResponse` so the extension popup displays a `"DRM Web Overlay"` chip when on Netflix, Disney+, Prime Video, etc.

---

### 4. Desktop Host: Screen-Share Commands & Embedded WebView2 DRM Player (`apps/desktop/src-tauri`)

#### [NEW] [web_player.rs](file:///c:/Users/Rick/Desktop/cuck%20folder/project2/apps/desktop/src-tauri/src/web_player.rs)
- Manages the embedded `"web-player"` Tauri WebView2 window for DRM streaming sites:
  - `is_drm_streaming_url(url: &str) -> bool` (mirrors extension host list so direct URL pastes / `floatplay://play` links also auto-route to WebView2).
  - `open_web_player(app, state, url, start_time_sec)`:
    - Lazily creates `"web-player"` via `WebviewWindowBuilder::new(app, "web-player", WebviewUrl::External(parsed_url))` with:
      - Persistent profile: `.data_directory(state.app_data_dir.join("web_player_profile"))`
      - Frameless, resizable, always-on-top synced with `main`, positioned inside `main`'s bounds below a slim 28px top control bar (or docked cleanly with `main` move/resize listeners).
      - `.initialization_script(WEB_PLAYER_BRIDGE_JS)` injecting a lightweight `<video>` controller for play/pause, seek, volume, mute, playbackRate, and initial `startTimeSec` seek.
    - Applies current `exclude_from_capture` affinity via `apply_hwnd_display_affinity`.
  - `close_web_player(app, state)`: hides/closes `"web-player"`, restores `libmpv` `child_hwnd` visibility, and resets `playback_backend = PlaybackBackend::Mpv`.
  - `dispatch_web_player_command(app, cmd)`: forwards Play/Pause, Seek, Volume, Mute, and Speed commands via `web_win.eval(...)` so FloatPlay keybinds and RPC work in Web Player mode too.

#### [MODIFY] [state.rs](file:///c:/Users/Rick/Desktop/cuck%20folder/project2/apps/desktop/src-tauri/src/state.rs)
- Add `playback_backend: PlaybackBackend`, `exclude_from_capture: bool`, `screen_share_mode: bool`, and `web_player_url: Option<String>` to `OverlayRuntimeState`, included in `compose_playback_state()`.

#### [MODIFY] [player.rs](file:///c:/Users/Rick/Desktop/cuck%20folder/project2/apps/desktop/src-tauri/src/player.rs)
- In `open_media_unified()`: if `payload.playback_backend == PlaybackBackend::Webview` or `web_player::is_drm_streaming_url(&payload.url)`, pause/close `libmpv`, hide `overlay_host` video surface, and invoke `web_player::open_web_player(...)`. Otherwise, close any active `"web-player"`, show `overlay_host`, and run the existing `libmpv` pipeline.
- Sync `"web-player"` bounds/visibility alongside `"main"` in window move/resize/hide events.

#### [MODIFY] [commands.rs](file:///c:/Users/Rick/Desktop/cuck%20folder/project2/apps/desktop/src-tauri/src/commands.rs) & [lib.rs](file:///c:/Users/Rick/Desktop/cuck%20folder/project2/apps/desktop/src-tauri/src/lib.rs)
- Add and register Tauri commands:
  - `set_exclude_from_capture(excluded: bool)` (updates `overlay_host`, `"inspector"`, `"web-player"`, persists to `ProfileStore`)
  - `set_screen_share_mode(enabled: bool)` (updates `overlay_host`, disables `exclude_from_capture` when enabled)
  - `close_web_player()` (returns to native `libmpv` mode)
- Forward `toggle_pause`, `set_paused`, `seek_media`, and `set_modifiers` (volume/speed) to `web_player::dispatch_web_player_command` when `playback_backend == PlaybackBackend::Webview`.

#### [MODIFY] [profiles.rs](file:///c:/Users/Rick/Desktop/cuck%20folder/project2/crates/media-intel/src/profiles.rs)
- Add `#[serde(default)] pub exclude_from_capture: bool` to `StoreSnapshot` with getter/setter on `ProfileStore`.

---

### 5. Desktop React UI (`apps/desktop/src`)

#### [MODIFY] [ipc.ts](file:///c:/Users/Rick/Desktop/cuck%20folder/project2/apps/desktop/src/lib/ipc.ts)
- Expose `setExcludeFromCapture(excluded: boolean)`, `setScreenShareMode(enabled: boolean)`, and `closeWebPlayer()` on `FloatPlayDesktopBridge`.

#### [MODIFY] [InspectorPopover.tsx](file:///c:/Users/Rick/Desktop/cuck%20folder/project2/apps/desktop/src/views/InspectorPopover.tsx)
- Add a **Screen Sharing & Privacy** section inside the **Sync** tab with:
  - **Hide from Screen Capture** toggle (`WDA_EXCLUDEFROMCAPTURE`)
  - **Discord / OBS Single-Window Share Mode** toggle (with inline hint: *"Select `FloatPlay Video (Screen Share)` in Discord or OBS Window Capture"*)

#### [MODIFY] [PlayerOverlay.tsx](file:///c:/Users/Rick/Desktop/cuck%20folder/project2/apps/desktop/src/views/PlayerOverlay.tsx)
- When `state.playbackBackend === 'webview'`, display a slim top bar with site title, drag handle, opacity/pin toggles, and a **"Return to Native Player"** button so the WebView2 DRM player remains unobstructed while keeping overlay controls accessible.

---

## Verification Plan

### Automated Tests
1. **Rust workspace**:
   ```powershell
   cargo fmt --all -- --check
   cargo clippy --workspace --all-targets --offline -- -D warnings
   cargo test --workspace --offline
   ```
   - New unit tests:
     - `overlay-win32`: `NoopOverlayHost` & state transitions for `exclude_from_capture` and `screen_share_mode` (including mutual exclusion).
     - `media-intel`: `exclude_from_capture` persistence round-trip in `ProfileStore`.
     - `floatplay-desktop`: `is_drm_streaming_url()` classification (Netflix, Disney+, Prime Video, Max, Apple TV+, non-DRM YouTube/MP4).
2. **TypeScript workspace**:
   ```powershell
   pnpm -r typecheck
   pnpm -r test
   pnpm -r --if-present build
   ```
   - New unit tests:
     - `apps/browser-extension/test/extension.test.ts`: `isDrmStreamingSite()` + `resolvePopOutPayload()` routing Netflix/Disney+/Prime Video to `playbackBackend: 'webview'` with `resolveWithYtdlp: false`.
     - `apps/desktop/test/ipc.test.ts`: `setExcludeFromCapture` and `setScreenShareMode` state transitions.

### Manual Verification
1. **Hide from Screen Capture**: Start a Discord screen share of your entire monitor, enable **Hide from Screen Capture** in **Inspector → Sync**, and confirm FloatPlay disappears from the Discord preview while remaining visible on your monitor.
2. **Discord Single-Window Share**: Disable Hide from Screen Capture, enable **Discord / OBS Single-Window Share Mode**, open Discord's *Share Application* picker, select **`FloatPlay Video (Screen Share)`**, and verify video + audio stream cleanly.
3. **DRM Streaming (Netflix / Disney+ / Prime Video)**: Open Netflix or Disney+ in Chrome/Firefox, click the FloatPlay extension **Pop out Current Tab** button, sign in once inside the floating WebView2 window if prompted, verify video plays smoothly inside the always-on-top overlay, and test Play/Pause and opacity controls.
