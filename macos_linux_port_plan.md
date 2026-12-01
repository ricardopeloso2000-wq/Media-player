# FloatPlay macOS & Linux Port Plan

## Goal Description

Extend FloatPlay from Windows-only to a first-class cross-platform desktop application supporting **macOS (Apple Silicon & Intel)** and **Linux (x86_64 & aarch64)** while keeping Windows behavior and performance completely intact.

Today, FloatPlay's core Rust crates (`mpv-bridge`, `media-intel`, `local-rpc`) and TypeScript packages (`@floatplay/protocol`, `@floatplay/web-sdk`, `@floatplay/browser-extension`, `@floatplay/desktop`) already compile and pass unit tests on macOS and Linux in CI. However, runtime desktop execution on macOS and Linux currently falls back to `NoopOverlayHost`, lacks native `libmpv` video-surface embedding, lacks cross-platform monitor enumeration for snapping/inspector docking, omits macOS/Linux Tauri bundle targets/icons/scripts, and exposes Windows-only UI options unconditionally.

This plan closes every remaining gap across five layers:
1. **Native Compositor & Video Surface Embedding** (`MacOsOverlayHost` via AppKit/Cocoa, `LinuxX11OverlayHost` via GTK3/X11 with XWayland support).
2. **Cross-Platform `libmpv` Discovery & GPU Backend Selection** (`gpu-next`/`gpu` + `videotoolbox`/`vaapi`/`nvdec`, Homebrew & `.app/Contents/Frameworks` discovery, multiarch Linux library paths).
3. **Platform Capabilities API & UI Adaptation** (capability flags for capture exclusion, single-window screen share, game hook, and DRM WebView support; macOS `Cmd` shortcut labels).
4. **Cross-Platform Monitor Enumeration, Deep Links, Tray & Shortcuts** (bridging Tauri's `available_monitors()` into `snap.rs` so magnetic snapping and inspector placement work identically on all OSes).
5. **Packaging, Setup Scripts & Release Automation** (`icon.icns`, `tauri.macos.conf.json`, `tauri.linux.conf.json`, `scripts/setup-mpv-macos.sh`, `scripts/setup-mpv-linux.sh`, and macOS/Linux release workflows).

---

## User Review Required

> [!IMPORTANT]
> **Linux Wayland vs. XWayland**: `libmpv`'s `wid` embedding is **not supported natively on Wayland** (Wayland deliberately forbids foreign window IDs and client-side `set_position()`). Under Wayland sessions, FloatPlay will default to launching via **XWayland (`GDK_BACKEND=x11`)** so `wid` video embedding, always-on-top overlay, magnetic snapping, inspector docking, and global hotkeys all work out of the box. A native Wayland `GtkGLArea` + `mpv_render_context` backend can be added in a follow-up phase if desired.

> [!WARNING]
> **DRM Streaming (Netflix / Disney+ / Prime Video) on Linux & macOS**:
> - **Linux (WebKit2GTK 4.1)**: WebKitGTK does **not** ship Google Widevine CDM, so encrypted DRM streams cannot decrypt inside the embedded web player. On Linux, FloatPlay will report `supportsWebviewDrm: false` and display a clear explanation (with a quick "Open in Browser" fallback) instead of a broken player.
> - **macOS (WKWebView)**: `WKWebView` supports **Apple FairPlay** (e.g., Apple TV+ and Safari-compatible DRM), while Widevine-only streams may behave like Safari. FloatPlay will report `webviewDrmMode: 'fairplay'` on macOS.

> [!WARNING]
> **Linux Screen-Capture Privacy (`Hide from Screen Capture`)**: Neither X11 nor Wayland/PipeWire provides an application-callable OS equivalent to Windows `WDA_EXCLUDEFROMCAPTURE` or macOS `NSWindowSharingNone`. On Linux, this toggle will be visibly disabled with an explanatory tooltip rather than silently failing.

> [!NOTE]
> **macOS Permissions & Code Signing**:
> - Global shortcuts (`Cmd+Shift+Space`, `Cmd+Shift+H`) on macOS require **Accessibility** permission; FloatPlay will handle registration failure gracefully and guide the user to System Settings.
> - Distributing signed/notarized `.dmg` builds requires an Apple Developer certificate (`APPLE_SIGNING_IDENTITY`, `APPLE_ID`, `APPLE_PASSWORD`, `APPLE_TEAM_ID`). Without those secrets, CI can still produce ad-hoc signed `.dmg`/`.app` artifacts for local testing.

---

## Open Questions

1. **Linux Wayland Strategy**: Should Phase 1 force XWayland (`GDK_BACKEND=x11`) on Wayland sessions for full feature parity (recommended), or do you also want a native Wayland `mpv_render_context` (`GtkGLArea`) backend in this same milestone?
2. **Crate Naming (`overlay-win32`)**: Should we keep the existing crate name `crates/overlay-win32` and add `macos.rs` + `linux.rs` modules inside it (minimal diff/churn), or rename it to `crates/overlay-host` (cleaner long-term naming)?
3. **macOS `libmpv` Distribution**: Should the macOS `.app`/`.dmg` bundle self-contain `libmpv.2.dylib` + its dylib dependencies inside `Contents/Frameworks/` (larger `.dmg` ~40–60 MB, zero user setup — recommended), or require users to run `brew install mpv`?
4. **Linux Distribution Formats**: Which Linux packages should CI produce by default? *(Recommended: `.AppImage`, `.deb`, and `.rpm`, dynamically linking system `libmpv2`/`mpv-libs` for `.deb`/`.rpm` and bundling `libmpv.so.2` inside `.AppImage`.)*

---

## Architecture Overview

```mermaid
flowchart TD
    UI["Desktop React UI<br/>(InspectorPopover / PlayerOverlay / Keybinds)"]
    Host["apps/desktop/src-tauri<br/>(AppState + PlatformCapabilities)"]
    Bridge["crates/mpv-bridge<br/>(OS-aware vo/gpu-api/hwdec + libmpv discovery)"]
    Trait["OverlayHost Trait<br/>(child_hwnd/wid, bounds, opacity, topmost, capture)"]

    Win["Win32OverlayHost<br/>HWND child + D3D11 + WDA_EXCLUDEFROMCAPTURE"]
    Mac["MacOsOverlayHost<br/>NSView/NSWindow + Metal/Cocoa + NSWindowSharingNone"]
    Lin["LinuxX11OverlayHost<br/>GTK3/X11 XID + EGL/Vulkan (XWayland fallback)"]

    UI <-->|"PlaybackState + PlatformCapabilities"| Host
    Host --> Bridge
    Host --> Trait
    Trait -->|"cfg(windows)"| Win
    Trait -->|"cfg(macos)"| Mac
    Trait -->|"cfg(linux)"| Lin
```

---

## Proposed Changes

### 1. Shared Protocol & Platform Capabilities (`packages/protocol` & `crates/mpv-bridge`)

Expose runtime OS capabilities so the React UI and browser extension can adapt controls cleanly without hardcoding OS checks in TypeScript.

#### [MODIFY] [index.ts](file:///c:/Users/Rick/Desktop/cuck%20folder/project2/packages/protocol/src/index.ts)
- Add `PlatformOs = 'windows' | 'macos' | 'linux'`, `DisplayServer = 'win32' | 'cocoa' | 'x11' | 'wayland' | 'unknown'`, and `WebviewDrmSupport = 'full' | 'fairplay' | 'none'`.
- Add `PlatformCapabilities` interface:
  ```ts
  export interface PlatformCapabilities {
    os: PlatformOs;
    displayServer: DisplayServer;
    supportsExcludeFromCapture: boolean;
    supportsScreenShareMode: boolean;
    supportsGameHook: boolean;
    webviewDrmSupport: WebviewDrmSupport;
    primaryModifierLabel: 'Ctrl' | 'Cmd';
  }
  ```

#### [MODIFY] [types.rs](file:///c:/Users/Rick/Desktop/cuck%20folder/project2/crates/mpv-bridge/src/types.rs)
- Mirror `PlatformOs`, `DisplayServer`, `WebviewDrmSupport`, and `PlatformCapabilities` with `#[serde(rename_all = "camelCase")]`.

---

### 2. Cross-Platform `libmpv` Initialization & Discovery (`crates/mpv-bridge`)

#### [MODIFY] [filters.rs](file:///c:/Users/Rick/Desktop/cuck%20folder/project2/crates/mpv-bridge/src/filters.rs)
- Replace the boolean `is_windows` parameter in `build_init_options_for_platform` with an explicit `MpvTargetOs` enum (`Windows`, `MacOs`, `Linux`):
  - **Windows**: `vo=gpu-next`, `gpu-api=d3d11`, `hwdec=auto-safe`.
  - **macOS**: `vo=gpu-next` (or `gpu` fallback if MoltenVK unavailable), `gpu-api=vulkan` / `auto`, `hwdec=auto-safe` (uses `videotoolbox`), `macos-fs-animation-duration=0`.
  - **Linux**: `vo=gpu-next`, `hwdec=auto-safe` (uses `vaapi` / `nvdec` / `vdpau`), `gpu-context=auto` (or `x11egl`/`x11vk` when `wid` is an X11 XID).
- Update and expand unit tests in `filters.rs` covering all three platforms.

#### [MODIFY] [ffi.rs](file:///c:/Users/Rick/Desktop/cuck%20folder/project2/crates/mpv-bridge/src/ffi.rs)
- Expand `build_priority_candidates()` and `platform_app_data_bin_dirs()`:
  - **macOS**: probe `<exe_dir>/../Frameworks` (standard `.app` bundle layout), `<exe_dir>/../Resources`, `/opt/homebrew/lib`, `/usr/local/lib`, and `~/Library/Application Support/FloatPlay/bin`.
  - **Linux**: probe `<exe_dir>/../lib` (standard AppImage/FHS layout), `/usr/lib/x86_64-linux-gnu`, `/usr/lib/aarch64-linux-gnu`, `/usr/lib64`, `/usr/lib`, and `$XDG_DATA_HOME/floatplay/bin`.
- Add unit tests verifying macOS and Linux candidate ordering.

---

### 3. Native Overlay Compositor Backends (`crates/overlay-win32`)

*(If you choose to rename `crates/overlay-win32` → `crates/overlay-host`, all module paths below apply identically under the renamed crate.)*

#### [MODIFY] [Cargo.toml](file:///c:/Users/Rick/Desktop/cuck%20folder/project2/crates/overlay-win32/Cargo.toml)
- Add platform-scoped dependencies:
  ```toml
  [target.'cfg(target_os = "macos")'.dependencies]
  objc2 = "0.5"
  objc2-foundation = { version = "0.2", features = ["NSGeometry", "NSString"] }
  objc2-app-kit = { version = "0.2", features = ["NSWindow", "NSView", "NSColor", "NSApplication", "NSScreen"] }

  [target.'cfg(target_os = "linux")'.dependencies]
  x11rb = "0.13"
  ```

#### [NEW] `crates/overlay-win32/src/macos.rs` (`#[cfg(target_os = "macos")]`)
- Implement `MacOsOverlayHost` implementing `OverlayHost`:
  - **Surface embedding**: Takes the raw `NSWindow*` (via Tauri `main_win.ns_window()`), creates a layer-backed `NSView` (`wantsLayer = true`, `autoresizingMask = WidthSizable | HeightSizable`) inserted into `contentView` *below* Tauri's transparent `WKWebView` (`addSubview:positioned:NSWindowBelow`), and returns that `NSView*` as `child_hwnd() -> Option<isize>` for `libmpv`'s `wid`.
  - **Floating over fullscreen apps / Spaces**: Sets `NSWindowCollectionBehaviorCanJoinAllSpaces | NSWindowCollectionBehaviorFullScreenAuxiliary | NSWindowCollectionBehaviorStationary` and `NSFloatingWindowLevel` when `always_on_top == true`.
  - **Opacity**: Calls `NSWindow::setAlphaValue(opacity)` on the main thread (via `dispatch_sync` / `MainThreadMarker`).
  - **Screen-Capture Privacy (`set_exclude_from_capture`)**: Sets `NSWindow::setSharingType(NSWindowSharingNone)` vs `NSWindowSharingReadOnly`. Export `pub fn apply_nswindow_sharing_type(ns_window_raw: isize, excluded: bool)` for `inspector` and `web-player` windows.
  - **Window Mode**: Toggles rounded corners (`contentView.layer.cornerRadius`), shadow, and floating level for `Overlay`, `Standard`, and `Fullscreen`.

#### [NEW] `crates/overlay-win32/src/linux.rs` (`#[cfg(target_os = "linux")]`)
- Implement `LinuxX11OverlayHost` implementing `OverlayHost`:
  - **Display Server Detection**: `pub fn detect_linux_display_server() -> DisplayServer` checking `WAYLAND_DISPLAY`, `XDG_SESSION_TYPE`, and `GDK_BACKEND`.
  - **X11 Video Surface**: Creates an unmapped/mapped borderless X11 child window (`x11rb::protocol::xproto::create_window`) parented to the Tauri GTK window's X11 XID (or managed sibling stacked below the transparent WebKitGTK window with `_NET_WM_STATE_ABOVE` and `_NET_WM_STATE_SKIP_TASKBAR`), returning its XID as `child_hwnd() -> Option<isize>` for `libmpv`'s `wid`.
  - **Bounds & Visibility**: Synchronizes `configure_window` (x, y, width, height) and `map_window`/`unmap_window` with the parent Tauri window.
  - **Opacity**: Sets `_NET_WM_WINDOW_OPACITY` (`u32` cardinal `0x0000_0000..=0xFFFF_FFFF`) on the X11 window.
  - **Always-on-top**: Sends `_NET_WM_STATE` ClientMessage for `_NET_WM_STATE_ABOVE`.
  - **Unsupported features**: Returns `Err(OverlayError::UnsupportedPlatform(...))` or no-ops cleanly for `set_exclude_from_capture` and `set_screen_share_mode`, matching `PlatformCapabilities`.

#### [MODIFY] [lib.rs](file:///c:/Users/Rick/Desktop/cuck%20folder/project2/crates/overlay-win32/src/lib.rs)
- Export `MacOsOverlayHost` under `#[cfg(target_os = "macos")]` and `LinuxX11OverlayHost` under `#[cfg(target_os = "linux")]`.

---

### 4. Desktop Host Integration (`apps/desktop/src-tauri`)

#### [MODIFY] [main.rs](file:///c:/Users/Rick/Desktop/cuck%20folder/project2/apps/desktop/src-tauri/src/main.rs)
- On Linux (`#[cfg(target_os = "linux")]`), before initializing GTK/Tauri:
  - If `WAYLAND_DISPLAY` is set and `GDK_BACKEND` is unset (unless `FLOATPLAY_FORCE_WAYLAND=1`), set `GDK_BACKEND=x11` so GTK/Tauri runs under XWayland for full `wid`, snapping, and global-hotkey support.
  - Set `WEBKIT_DISABLE_DMABUF_RENDERER=1` fallback guard if needed for transparent WebKitGTK surfaces on NVIDIA/Mesa drivers (documented and overridable via env var).

#### [MODIFY] [lib.rs](file:///c:/Users/Rick/Desktop/cuck%20folder/project2/apps/desktop/src-tauri/src/lib.rs)
- Update `create_platform_overlay_host(app)`:
  - `#[cfg(target_os = "windows")]` → `Win32OverlayHost::attach_new_child(...)`
  - `#[cfg(target_os = "macos")]` → `MacOsOverlayHost::attach_to_nswindow(main_win.ns_window()?)`
  - `#[cfg(target_os = "linux")]` → extract X11 XID via `raw_window_handle::HasWindowHandle` (`RawWindowHandle::Xlib` / `Xcb`) and initialize `LinuxX11OverlayHost::attach_to_xid(...)`, falling back cleanly to `NoopOverlayHost` if running pure Wayland.
- Update default global shortcuts on macOS to use `Modifiers::SUPER | Modifiers::SHIFT` (`Cmd+Shift+Space`, `Cmd+Shift+H`) while keeping `Ctrl+Shift+...` on Windows/Linux.
- Register new `commands::get_platform_capabilities` command.

#### [MODIFY] [player.rs](file:///c:/Users/Rick/Desktop/cuck%20folder/project2/apps/desktop/src-tauri/src/player.rs)
- Replace `overlay_win32::enumerate_monitors()` calls in `sync_inspector_window` and `reposition_inspector_if_open` with a cross-platform helper `enumerate_tauri_monitors(app: &AppHandle) -> Vec<MonitorWorkArea>` using Tauri's `main_win.available_monitors()` (falling back to `overlay_win32::enumerate_monitors()` on Windows for taskbar-aware work areas). This enables magnetic snapping and smart inspector placement on macOS and Linux.

#### [MODIFY] [web_player.rs](file:///c:/Users/Rick/Desktop/cuck%20folder/project2/apps/desktop/src-tauri/src/web_player.rs)
- Update `apply_window_affinity_by_label`:
  - `#[cfg(target_os = "windows")]` → `apply_hwnd_display_affinity`
  - `#[cfg(target_os = "macos")]` → `apply_nswindow_sharing_type` (`NSWindowSharingNone` / `NSWindowSharingReadOnly`)
  - `#[cfg(target_os = "linux")]` → no-op.
- On Linux, if `open_web_player` is invoked for a DRM streaming URL where Widevine is unavailable in WebKitGTK, return a clear, actionable error or state notice so the UI can offer opening the URL externally.

#### [MODIFY] [commands.rs](file:///c:/Users/Rick/Desktop/cuck%20folder/project2/apps/desktop/src-tauri/src/commands.rs)
- Add `#[tauri::command] pub fn get_platform_capabilities() -> PlatformCapabilities`.

---

### 5. Desktop React UI Adaptation (`apps/desktop/src`)

#### [MODIFY] [ipc.ts](file:///c:/Users/Rick/Desktop/cuck%20folder/project2/apps/desktop/src/lib/ipc.ts)
- Add `getPlatformCapabilities(): Promise<PlatformCapabilities>` to `FloatPlayDesktopBridge` (with sensible defaults in mock mode).

#### [MODIFY] [InspectorPopover.tsx](file:///c:/Users/Rick/Desktop/cuck%20folder/project2/apps/desktop/src/views/InspectorPopover.tsx)
- Read `capabilities` from `bridge.getPlatformCapabilities()`:
  - **Hide from Screen Capture**: Enabled on Windows & macOS; disabled with *"Not supported by Linux display servers"* tooltip on Linux.
  - **Discord / OBS Single-Window Share Mode**: Shown on Windows (where the 2-window HUD/mpv architecture needs it); on macOS/Linux, show a concise note that standard Window Capture already captures FloatPlay directly.
  - **Game Overlay Hook** section: Hidden or marked *"Windows only (DirectX/Vulkan)"* on macOS/Linux.
  - **Shortcut hints**: Render `Cmd` instead of `Ctrl` on macOS.

#### [MODIFY] [PlayerOverlay.tsx](file:///c:/Users/Rick/Desktop/cuck%20folder/project2/apps/desktop/src/views/PlayerOverlay.tsx) & [keybinds.ts](file:///c:/Users/Rick/Desktop/cuck%20folder/project2/apps/desktop/src/lib/keybinds.ts)
- Update hardcoded `Ctrl+K` / `WebView2` copy to be platform-aware (`Cmd+K` on macOS, `"Embedded Web Player"` instead of Windows-only `"WebView2"`).
- Support `Meta` (`Cmd`) modifier cleanly in `keybinds.ts` on macOS.

---

### 6. Packaging, Icons, Setup Scripts & CI/Release Workflows

#### [MODIFY] [tauri.conf.json](file:///c:/Users/Rick/Desktop/cuck%20folder/project2/apps/desktop/src-tauri/tauri.conf.json)
- Add `"icons/icon.icns"` to `bundle.icon` (and generate `apps/desktop/src-tauri/icons/icon.icns` from `icon.png`).
- Keep `"targets": "all"` (or override per-OS in platform configs below) and add `bundle.macOS` (`minimumSystemVersion: "12.0"`, `frameworks: []`) and `bundle.linux.deb` (`depends: ["libmpv2 | libmpv1", "libwebkit2gtk-4.1-0", "libayatana-appindicator3-1"]`).

#### [NEW] `apps/desktop/src-tauri/tauri.macos.conf.json` & `apps/desktop/src-tauri/tauri.linux.conf.json`
- Platform-specific Tauri bundle overlays:
  - **macOS**: `targets: ["dmg", "app"]`, `frameworks` for bundled `libmpv.2.dylib` + transitive dylibs, `Info.plist` URL scheme & camera/accessibility usage descriptions if needed.
  - **Linux**: `targets: ["deb", "rpm", "appimage"]`, desktop entry categories (`AudioVideo;Video;Player;`), MIME types for `m3u`/`m3u8` and `x-scheme-handler/floatplay`.

#### [NEW] `scripts/setup-mpv-macos.sh`
- Installs/locates `libmpv.2.dylib` (from Homebrew `mpv` for `arm64` or `x86_64`), copies `libmpv.2.dylib` and its non-system Homebrew dependencies into `apps/desktop/src-tauri/frameworks/`, and rewrites install names / `@loader_path` via `install_name_tool` + `dylibbundler` so the `.app` bundle is portable without Homebrew installed.

#### [NEW] `scripts/setup-mpv-linux.sh`
- Verifies `libmpv.so.2` (and optional `yt-dlp`) is installed on the host for dev/AppImage bundling, and stages `libmpv.so.2` into `apps/desktop/src-tauri/resources/` when `--bundle-appimage` is passed.

#### [MODIFY] [ci.yml](file:///c:/Users/Rick/Desktop/cuck%20folder/project2/.github/workflows/ci.yml)
- Add `libmpv-dev` (Linux) and `brew install mpv` (macOS) in the Rust matrix so `mpv-bridge` integration tests can optionally verify real `libmpv` loading in CI.
- Verify `cargo check --workspace --all-targets` and `cargo test --workspace` continue to pass on all three OSes (`ubuntu-latest`, `macos-latest`, `windows-latest`).

#### [NEW] `.github/workflows/release-macos.yml` & `.github/workflows/release-linux.yml`
- **release-macos.yml**: Matrix over `macos-14` (`aarch64-apple-darwin`) and `macos-13` (`x86_64-apple-darwin`), runs `scripts/setup-mpv-macos.sh`, builds `.dmg`/`.app` via `tauri-apps/tauri-action@v0` with `--config apps/desktop/src-tauri/tauri.macos.conf.json`, and uploads to the GitHub Release on `v*` tags (with optional signing/notarization env vars when secrets are configured).
- **release-linux.yml**: Runs on `ubuntu-22.04` (for broad glibc compatibility), installs Tauri + `libmpv-dev` packages, builds `.deb`, `.rpm`, and `.AppImage` via `tauri-apps/tauri-action@v0` with `--config apps/desktop/src-tauri/tauri.linux.conf.json`, and uploads to the GitHub Release.

---

## Verification Plan

### Automated Tests
1. **Cross-platform Rust checks (run locally on Windows and in GitHub Actions on `ubuntu-latest` and `macos-latest`)**:
   ```bash
   cargo fmt --all -- --check
   cargo clippy --workspace --all-targets -- -D warnings
   cargo test --workspace
   ```
   - New unit tests:
     - `mpv-bridge`: `build_init_options_for_platform` for `Windows`, `MacOs`, `Linux`; `build_priority_candidates` for macOS `.app/Contents/Frameworks` & Homebrew paths and Linux multiarch paths.
     - `overlay-win32`: `PlatformCapabilities` matrix tests, `detect_linux_display_server` env parsing tests, and `MacOsOverlayHost` / `LinuxX11OverlayHost` unit tests on their respective CI runners.
     - `floatplay-desktop`: `get_platform_capabilities` serialization & monitor-conversion tests.
2. **TypeScript workspace**:
   ```bash
   pnpm -r typecheck
   pnpm -r test
   pnpm -r --if-present build
   ```
   - New unit tests:
     - `apps/desktop/test/ipc.test.ts`: `getPlatformCapabilities` mock/bridge tests and UI capability gating tests.
     - `apps/desktop/test/keybinds.test.ts` (or existing test): `Cmd` vs `Ctrl` formatting on macOS.

### Manual Verification
1. **macOS (Apple Silicon & Intel)**:
   - Install from `.dmg`, launch FloatPlay without Homebrew `mpv` installed, and play a YouTube/local/Stremio stream.
   - Verify transparent HUD overlays the `libmpv` `NSView` cleanly, opacity slider adjusts window alpha smoothly, and overlay stays visible above full-screen macOS Spaces.
   - Toggle **Hide from Screen Capture** and verify FloatPlay disappears from Discord / OBS / QuickTime screen recording (`NSWindowSharingNone`).
   - Test `floatplay://play?...` deep link, tray icon menu, magnetic corner snapping, and Apple TV+ / web playback in the embedded WebView.
2. **Linux (X11 & Wayland via XWayland)**:
   - Install `.deb` (Ubuntu/Debian) or run `.AppImage` on both an X11 session and a GNOME/KDE Wayland session.
   - Verify `libmpv` renders inside the borderless overlay window beneath the transparent HUD, opacity and always-on-top work, and inspector popover docks accurately on multi-monitor setups.
   - Verify **Hide from Screen Capture** and **Game Hook** show clear Linux-unsupported states instead of errors, and DRM sites show the Linux WebKitGTK notice cleanly.
   - Test `floatplay://` deep link via `xdg-open`, system tray icon, and browser extension pop-out over `127.0.0.1:21470`.
