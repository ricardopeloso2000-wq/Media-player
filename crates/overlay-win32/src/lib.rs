//! Windows overlay compositor, magnetic snap geometry, anti-cheat blocklist,
//! and fullscreen game hook integration (with non-Windows no-op stubs).

/// Returns the crate identifier for workspace wiring checks.
pub fn crate_name() -> &'static str {
    "overlay-win32"
}

#[cfg(test)]
mod tests {
    use super::crate_name;

    #[test]
    fn stub_exposes_crate_name() {
        assert_eq!(crate_name(), "overlay-win32");
    }
}
