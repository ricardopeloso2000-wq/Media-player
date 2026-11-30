//! Dynamic `libmpv` FFI bridge and real-time video/audio filter graph management.

/// Returns the crate identifier for workspace wiring checks.
pub fn crate_name() -> &'static str {
    "mpv-bridge"
}

#[cfg(test)]
mod tests {
    use super::crate_name;

    #[test]
    fn stub_exposes_crate_name() {
        assert_eq!(crate_name(), "mpv-bridge");
    }
}
