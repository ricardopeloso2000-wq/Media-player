#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(target_os = "linux")]
fn configure_linux_display_env() {
    let wayland_active = std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty());
    let gdk_unset = std::env::var_os("GDK_BACKEND").is_none_or(|v| v.is_empty());
    let force_wayland = std::env::var("FLOATPLAY_FORCE_WAYLAND").as_deref() == Ok("1");

    if wayland_active && gdk_unset && !force_wayland {
        // Run via XWayland so libmpv `wid` embedding, positioning, and global shortcuts work.
        std::env::set_var("GDK_BACKEND", "x11");
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if floatplay_desktop_lib::native_messaging::is_native_host_invocation(&args) {
        std::process::exit(floatplay_desktop_lib::native_messaging::run_native_host());
    }

    #[cfg(target_os = "linux")]
    configure_linux_display_env();

    let timer = floatplay_desktop_lib::state::StartupTimer::new();
    floatplay_desktop_lib::run_with_timer(timer);
}
