#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    let timer = floatplay_desktop_lib::state::StartupTimer::new();
    floatplay_desktop_lib::run_with_timer(timer);
}
