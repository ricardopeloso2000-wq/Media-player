use std::fs;
use std::path::Path;

fn main() {
    // Ensure `frontendDist` ("../dist") exists on fresh checkouts (e.g. Rust CI jobs)
    // without touching or overwriting real built assets when already present.
    let dist_dir = Path::new("../dist");
    if !dist_dir.exists() {
        let _ = fs::create_dir_all(dist_dir);
    }
    let index_html = dist_dir.join("index.html");
    if !index_html.exists() {
        let _ = fs::write(
            &index_html,
            "<!doctype html><html><head><title>FloatPlay</title></head><body></body></html>\n",
        );
    }

    tauri_build::build();
}
