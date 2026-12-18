use std::sync::Arc;

use mpv_bridge::PlaybackBackend;
#[cfg(target_os = "windows")]
use overlay_win32::apply_hwnd_display_affinity;
#[cfg(target_os = "macos")]
use overlay_win32::apply_nswindow_sharing_type;
use tauri::{
    AppHandle, Manager, PhysicalPosition, PhysicalSize, Position, Size, WebviewUrl,
    WebviewWindowBuilder,
};
use tracing::debug;

use crate::state::AppState;

/// Height of the slim overlay top control bar kept unobstructed above the embedded WebView2 player.
pub const WEB_PLAYER_TOP_BAR_PX: i32 = 28;

const DRM_STREAMING_DOMAINS: &[&str] = &[
    "netflix.com",
    "disneyplus.com",
    "primevideo.com",
    "max.com",
    "hbomax.com",
    "tv.apple.com",
    "hulu.com",
    "paramountplus.com",
    "peacocktv.com",
    "crunchyroll.com",
    "globoplay.globo.com",
    "starplus.com",
    "skyshowtime.com",
    "discoveryplus.com",
    "dazn.com",
];

/// Lightweight `<video>` controller bridge injected into the embedded WebView2 DRM player.
pub const WEB_PLAYER_BRIDGE_JS: &str = r#"
(function() {
  if (window.__floatplayWebPlayer) return;
  function findPrimaryVideo() {
    var vids = Array.from(document.querySelectorAll('video'));
    if (!vids.length) return null;
    vids.sort(function(a, b) {
      var ar = a.getBoundingClientRect();
      var br = b.getBoundingClientRect();
      return (br.width * br.height) - (ar.width * ar.height);
    });
    return vids[0];
  }
  function applyInitialSeek(v) {
    var target = window.__floatplayInitialSeekSec;
    if (typeof target === 'number' && isFinite(target) && target > 0 && !v.__fpInitialSeekApplied) {
      try {
        if (v.readyState >= 1) {
          v.currentTime = target;
          v.__fpInitialSeekApplied = true;
        } else {
          v.addEventListener('loadedmetadata', function onMeta() {
            v.removeEventListener('loadedmetadata', onMeta);
            if (!v.__fpInitialSeekApplied) {
              v.currentTime = target;
              v.__fpInitialSeekApplied = true;
            }
          });
        }
      } catch (_) {}
    }
  }
  var observer = new MutationObserver(function() {
    var v = findPrimaryVideo();
    if (v) applyInitialSeek(v);
  });
  if (document.documentElement) {
    observer.observe(document.documentElement, { childList: true, subtree: true });
  }
  window.__floatplayWebPlayer = {
    setPaused: function(paused) {
      var v = findPrimaryVideo();
      if (!v) return;
      if (paused) { v.pause(); } else { void v.play(); }
    },
    togglePause: function() {
      var v = findPrimaryVideo();
      if (!v) return;
      if (v.paused) { void v.play(); } else { v.pause(); }
    },
    seek: function(timeSec, relative) {
      var v = findPrimaryVideo();
      if (!v || typeof timeSec !== 'number' || !isFinite(timeSec)) return;
      var next = relative ? (v.currentTime + timeSec) : timeSec;
      v.currentTime = Math.max(0, next);
    },
    setVolume: function(volPct) {
      var v = findPrimaryVideo();
      if (!v || typeof volPct !== 'number' || !isFinite(volPct)) return;
      var clamped = Math.max(0, Math.min(1, volPct / 100));
      v.muted = clamped === 0;
      v.volume = clamped;
    },
    setSpeed: function(speed) {
      var v = findPrimaryVideo();
      if (!v || typeof speed !== 'number' || !isFinite(speed)) return;
      v.playbackRate = Math.max(0.1, Math.min(8.0, speed));
    }
  };
})();
"#;

/// Commands forwarded from FloatPlay's HUD/RPC controls into the active WebView2 DRM player.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum WebPlayerCommand {
    SetPaused(bool),
    TogglePause,
    Seek { time_sec: f64, relative: bool },
    SetVolume(f64),
    SetSpeed(f64),
}

fn host_matches_domain(host: &str, domain: &str) -> bool {
    host == domain
        || (host.len() > domain.len()
            && host.ends_with(domain)
            && host.as_bytes()[host.len() - domain.len() - 1] == b'.')
}

/// Returns `true` when `raw_url` points to a Widevine/PlayReady DRM streaming site
/// that should open in FloatPlay's embedded Edge WebView2 player rather than `yt-dlp`/`libmpv`.
pub fn is_drm_streaming_url(raw_url: &str) -> bool {
    let Ok(parsed) = url::Url::parse(raw_url.trim()) else {
        return false;
    };
    let scheme = parsed.scheme().to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return false;
    }
    let Some(host) = parsed.host_str().map(str::to_ascii_lowercase) else {
        return false;
    };

    if DRM_STREAMING_DOMAINS
        .iter()
        .any(|domain| host_matches_domain(&host, domain))
    {
        return true;
    }

    // Match regional Amazon Prime Video pages (`amazon.com/gp/video/...`, `amazon.co.uk/dp/...`, etc.)
    let is_amazon = host == "amazon" || host.starts_with("amazon.") || host.contains(".amazon.");
    if is_amazon {
        let path = parsed.path().to_ascii_lowercase();
        if path.contains("/gp/video") || path.contains("/dp/") {
            return true;
        }
    }

    false
}

/// Applies capture-exclusion affinity to a specific Tauri window label if it exists.
pub fn apply_window_affinity_by_label(app: &AppHandle, label: &str, excluded: bool) {
    #[cfg(target_os = "windows")]
    {
        if let Some(win) = app.get_webview_window(label) {
            if let Ok(hwnd) = win.hwnd() {
                if let Err(err) = apply_hwnd_display_affinity(hwnd.0 as isize, excluded) {
                    debug!(label, error = %err, "failed to apply display affinity");
                }
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(win) = app.get_webview_window(label) {
            if let Ok(ns_win) = win.ns_window() {
                if let Err(err) = apply_nswindow_sharing_type(ns_win as isize, excluded) {
                    debug!(label, error = %err, "failed to apply NSWindow sharing type");
                }
            }
        }
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        let _ = (app, label, excluded);
    }
}

/// Applies `WDA_EXCLUDEFROMCAPTURE` / `WDA_NONE` across `main`, `inspector`, and `web-player`.
pub fn apply_capture_affinity_to_tauri_windows(app: &AppHandle, excluded: bool) {
    for label in ["main", "inspector", "web-player"] {
        apply_window_affinity_by_label(app, label, excluded);
    }
}

/// Opens or navigates the embedded `"web-player"` WebView2 window docked below the 28px top bar.
pub fn open_web_player(
    app: &AppHandle,
    state: &Arc<AppState>,
    raw_url: &str,
    start_time_sec: Option<f64>,
) -> Result<(), String> {
    let parsed = url::Url::parse(raw_url.trim())
        .map_err(|e| format!("invalid WebView player URL `{raw_url}`: {e}"))?;
    let scheme = parsed.scheme().to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return Err(format!(
            "embedded web player only supports http/https URLs (got `{scheme}`)"
        ));
    }

    #[cfg(target_os = "linux")]
    if is_drm_streaming_url(raw_url) {
        return Err(
            "Embedded web player on Linux uses WebKitGTK, which does not include Google Widevine CDM for DRM-protected streams. Open this URL in your system browser instead."
                .to_string(),
        );
    }

    let (always_on_top, excluded) = state
        .overlay
        .read()
        .map(|ov| (ov.always_on_top, ov.exclude_from_capture))
        .unwrap_or((true, false));

    let profile_dir = state.app_data_dir.join("web_player_profile");
    let _ = std::fs::create_dir_all(&profile_dir);

    let web_win = match app.get_webview_window("web-player") {
        Some(existing) => {
            existing
                .navigate(parsed)
                .map_err(|e| format!("failed to navigate web-player: {e}"))?;
            existing
        }
        None => WebviewWindowBuilder::new(app, "web-player", WebviewUrl::External(parsed))
            .title("FloatPlay Web Player")
            .data_directory(profile_dir)
            .initialization_script(WEB_PLAYER_BRIDGE_JS)
            .decorations(false)
            .resizable(false)
            .shadow(false)
            .skip_taskbar(true)
            .always_on_top(always_on_top)
            .visible(false)
            .build()
            .map_err(|e| format!("failed to create web-player window: {e}"))?,
    };

    if let Some(sec) = start_time_sec.filter(|s| s.is_finite() && *s > 0.0) {
        let _ = web_win.eval(format!("window.__floatplayInitialSeekSec = {sec:.3};"));
    }

    let click_through = state
        .overlay_host
        .lock()
        .map(|h| h.is_click_through())
        .unwrap_or(false);

    sync_web_player_bounds(app, state);
    apply_window_affinity_by_label(app, "web-player", excluded);
    let _ = web_win.set_always_on_top(always_on_top);
    let _ = web_win.set_ignore_cursor_events(click_through);
    let _ = web_win.show();
    if !click_through {
        let _ = web_win.set_focus();
    }

    Ok(())
}

/// Closes/destroys the embedded `"web-player"` window and restores native `libmpv` backend state.
pub fn close_web_player(app: Option<&AppHandle>, state: &Arc<AppState>) {
    if let Some(app_handle) = app {
        if let Some(web_win) = app_handle.get_webview_window("web-player") {
            let _ = web_win.destroy();
        }
    }
    if let Ok(mut ov) = state.overlay.write() {
        if ov.playback_backend == PlaybackBackend::Webview {
            ov.origin_media_url = None;
            ov.active_media_is_live = false;
        }
        ov.playback_backend = PlaybackBackend::Mpv;
        ov.web_player_url = None;
        ov.web_player_payload = None;
    }
}

/// Docks `"web-player"` inside `"main"`'s bounds below the slim `28px` top control bar.
pub fn sync_web_player_bounds(app: &AppHandle, state: &Arc<AppState>) {
    let is_webview = state
        .overlay
        .read()
        .map(|ov| ov.playback_backend == PlaybackBackend::Webview)
        .unwrap_or(false);
    if !is_webview {
        return;
    }
    let Some(main_win) = app.get_webview_window("main") else {
        return;
    };
    let Some(web_win) = app.get_webview_window("web-player") else {
        return;
    };

    if let (Ok(pos), Ok(size)) = (main_win.outer_position(), main_win.outer_size()) {
        let scale = main_win.scale_factor().unwrap_or(1.0);
        let top_bar_phys = ((WEB_PLAYER_TOP_BAR_PX as f64) * scale).round() as i32;
        let width = i32::try_from(size.width).unwrap_or(480).max(240);
        let height = (i32::try_from(size.height).unwrap_or(270) - top_bar_phys).max(120);

        let _ = web_win.set_position(Position::Physical(PhysicalPosition::new(
            pos.x,
            pos.y + top_bar_phys,
        )));
        let _ = web_win.set_size(Size::Physical(PhysicalSize::new(
            u32::try_from(width).unwrap_or(480),
            u32::try_from(height).unwrap_or(242),
        )));
    }
}

/// Forwards a playback control command into the embedded `"web-player"` WebView2 instance.
pub fn dispatch_web_player_command(app: &AppHandle, cmd: WebPlayerCommand) {
    let Some(web_win) = app.get_webview_window("web-player") else {
        return;
    };
    let script = match cmd {
        WebPlayerCommand::SetPaused(paused) => {
            format!(
                "window.__floatplayWebPlayer && window.__floatplayWebPlayer.setPaused({paused});"
            )
        }
        WebPlayerCommand::TogglePause => {
            "window.__floatplayWebPlayer && window.__floatplayWebPlayer.togglePause();".to_string()
        }
        WebPlayerCommand::Seek { time_sec, relative } => {
            format!(
                "window.__floatplayWebPlayer && window.__floatplayWebPlayer.seek({time_sec:.3}, {relative});"
            )
        }
        WebPlayerCommand::SetVolume(vol_pct) => {
            format!(
                "window.__floatplayWebPlayer && window.__floatplayWebPlayer.setVolume({vol_pct:.2});"
            )
        }
        WebPlayerCommand::SetSpeed(speed) => {
            format!(
                "window.__floatplayWebPlayer && window.__floatplayWebPlayer.setSpeed({speed:.3});"
            )
        }
    };
    if let Err(err) = web_win.eval(&script) {
        debug!(error = %err, "failed to eval web-player control script");
    }
}
