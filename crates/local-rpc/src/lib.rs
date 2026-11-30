//! Localhost HTTP/WebSocket RPC server, origin authorization, `floatplay://` URI
//! parser, and managed `yt-dlp` extractor integration.

/// Returns the crate identifier and confirms upstream crate linkage.
pub fn crate_name() -> &'static str {
    let _ = media_intel::crate_name();
    let _ = mpv_bridge::crate_name();
    "local-rpc"
}

#[cfg(test)]
mod tests {
    use super::crate_name;

    #[test]
    fn stub_exposes_crate_name() {
        assert_eq!(crate_name(), "local-rpc");
    }
}
