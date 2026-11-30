//! Platform-agnostic media intelligence: silence skipper, skip segments,
//! Stremio playlists, OpenSubtitles hashing/lookup, Trakt sync, and profiles.

/// Returns the crate identifier and confirms `mpv-bridge` linkage.
pub fn crate_name() -> &'static str {
    let _ = mpv_bridge::crate_name();
    "media-intel"
}

#[cfg(test)]
mod tests {
    use super::crate_name;

    #[test]
    fn stub_exposes_crate_name() {
        assert_eq!(crate_name(), "media-intel");
    }
}
