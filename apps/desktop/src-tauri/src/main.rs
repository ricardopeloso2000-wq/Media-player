#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! Tauri v2 desktop host stub for FloatPlay.

fn workspace_crates() -> [&'static str; 4] {
    [
        mpv_bridge::crate_name(),
        media_intel::crate_name(),
        overlay_win32::crate_name(),
        local_rpc::crate_name(),
    ]
}

fn main() {
    let _ = workspace_crates();
}

#[cfg(test)]
mod tests {
    use super::workspace_crates;

    #[test]
    fn links_all_workspace_crates() {
        assert_eq!(
            workspace_crates(),
            ["mpv-bridge", "media-intel", "overlay-win32", "local-rpc"]
        );
    }
}
