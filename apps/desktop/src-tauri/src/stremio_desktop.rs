use std::collections::HashSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};

pub const FLOATPLAY_EXTERNAL_PLAYER_START: &str = "/* FLOATPLAY_EXTERNAL_PLAYER_START */";
pub const FLOATPLAY_EXTERNAL_PLAYER_END: &str = "/* FLOATPLAY_EXTERNAL_PLAYER_END */";

static SERVER_JS_MODIFIED_THIS_SESSION: AtomicBool = AtomicBool::new(false);

/// Status of FloatPlay's Stremio Desktop right-click external-player integration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StremioDesktopIntegrationStatus {
    pub stremio_installed: bool,
    pub server_js_paths: Vec<String>,
    pub installed: bool,
    pub m3u_associated: bool,
    pub needs_stremio_restart: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// Builds candidate `server.js` paths from explicit environment directory inputs (pure, testable).
pub fn candidate_server_js_paths_from_env(
    local_app_data: Option<&Path>,
    app_data: Option<&Path>,
    program_files: Option<&Path>,
    program_files_x86: Option<&Path>,
    home: Option<&Path>,
    os: &str,
) -> Vec<PathBuf> {
    let mut out = Vec::new();
    match os {
        "windows" => {
            if let Some(lad) = local_app_data {
                out.push(
                    lad.join("Programs")
                        .join("LNV")
                        .join("Stremio-4")
                        .join("server.js"),
                );
                out.push(lad.join("Programs").join("Stremio").join("server.js"));
                out.push(
                    lad.join("Programs")
                        .join("stremio-service")
                        .join("server.js"),
                );
                out.push(
                    lad.join("Programs")
                        .join("Stremio Service")
                        .join("server.js"),
                );
                out.push(
                    lad.join("Programs")
                        .join("StremioService")
                        .join("server.js"),
                );
                out.push(lad.join("Stremio").join("server.js"));
                out.push(lad.join("stremio-service").join("server.js"));
            }
            if let Some(ad) = app_data {
                out.push(ad.join("stremio").join("stremio-server").join("server.js"));
                out.push(ad.join("stremio-server").join("server.js"));
            }
            if let Some(pf) = program_files {
                out.push(pf.join("LNV").join("Stremio-4").join("server.js"));
                out.push(pf.join("Stremio").join("server.js"));
                out.push(pf.join("Stremio Service").join("server.js"));
            }
            if let Some(pf86) = program_files_x86 {
                out.push(pf86.join("LNV").join("Stremio-4").join("server.js"));
                out.push(pf86.join("Stremio").join("server.js"));
            }
        }
        "macos" => {
            out.push(PathBuf::from(
                "/Applications/Stremio.app/Contents/MacOS/server.js",
            ));
            out.push(PathBuf::from(
                "/Applications/Stremio.app/Contents/Resources/server.js",
            ));
            out.push(PathBuf::from(
                "/Applications/StremioService.app/Contents/MacOS/server.js",
            ));
            out.push(PathBuf::from(
                "/Applications/StremioService.app/Contents/Resources/server.js",
            ));
            if let Some(h) = home {
                out.push(h.join("Applications/Stremio.app/Contents/MacOS/server.js"));
                out.push(h.join("Applications/Stremio.app/Contents/Resources/server.js"));
                out.push(h.join("Library/Application Support/stremio-server/server.js"));
            }
        }
        _ => {
            out.push(PathBuf::from("/opt/stremio/server.js"));
            out.push(PathBuf::from("/usr/lib/stremio/server.js"));
            out.push(PathBuf::from("/usr/share/stremio/server.js"));
            out.push(PathBuf::from("/app/extra/stremio/server.js"));
            if let Some(h) = home {
                out.push(h.join(".local/share/stremio/server.js"));
                out.push(h.join(".local/share/stremio-server/server.js"));
                out.push(h.join(".var/app/com.stremio.Stremio/data/stremio/server.js"));
            }
        }
    }
    out
}

/// Builds candidate Stremio Desktop install directories from explicit env paths (pure, testable).
pub fn candidate_stremio_install_dirs_from_env(
    local_app_data: Option<&Path>,
    app_data: Option<&Path>,
    program_files: Option<&Path>,
    program_files_x86: Option<&Path>,
    home: Option<&Path>,
    os: &str,
) -> Vec<PathBuf> {
    let mut out = Vec::new();
    match os {
        "windows" => {
            if let Some(lad) = local_app_data {
                out.push(lad.join("Programs").join("LNV").join("Stremio-4"));
                out.push(lad.join("Programs").join("Stremio"));
                out.push(lad.join("Programs").join("stremio-service"));
                out.push(lad.join("Programs").join("Stremio Service"));
                out.push(lad.join("Stremio"));
            }
            if let Some(ad) = app_data {
                out.push(ad.join("stremio"));
            }
            if let Some(pf) = program_files {
                out.push(pf.join("LNV").join("Stremio-4"));
                out.push(pf.join("Stremio"));
            }
            if let Some(pf86) = program_files_x86 {
                out.push(pf86.join("LNV").join("Stremio-4"));
                out.push(pf86.join("Stremio"));
            }
        }
        "macos" => {
            out.push(PathBuf::from("/Applications/Stremio.app"));
            out.push(PathBuf::from("/Applications/StremioService.app"));
            if let Some(h) = home {
                out.push(h.join("Applications/Stremio.app"));
            }
        }
        _ => {
            out.push(PathBuf::from("/opt/stremio"));
            out.push(PathBuf::from("/usr/lib/stremio"));
            if let Some(h) = home {
                out.push(h.join(".local/share/stremio"));
                out.push(h.join(".var/app/com.stremio.Stremio"));
            }
        }
    }
    out
}

/// Filters candidate paths to existing `server.js` files and deduplicates them.
pub fn discover_stremio_server_js_paths_in(candidates: &[PathBuf]) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    let mut found = Vec::new();
    for cand in candidates {
        if !cand.is_file() {
            continue;
        }
        let canonical = std::fs::canonicalize(cand).unwrap_or_else(|_| cand.clone());
        let key = if cfg!(target_os = "windows") {
            canonical
                .to_string_lossy()
                .strip_prefix(r"\\?\")
                .unwrap_or(&canonical.to_string_lossy())
                .replace('/', "\\")
                .to_ascii_lowercase()
        } else {
            canonical.to_string_lossy().to_string()
        };
        if seen.insert(key) {
            found.push(cand.clone());
        }
    }
    found
}

fn env_path(var: &str) -> Option<PathBuf> {
    std::env::var_os(var)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn current_os_tag() -> &'static str {
    if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_os = "macos") {
        "macos"
    } else {
        "linux"
    }
}

pub fn discover_stremio_server_js_paths() -> Vec<PathBuf> {
    let lad = env_path("LOCALAPPDATA");
    let ad = env_path("APPDATA");
    let pf = env_path("ProgramFiles");
    let pf86 = env_path("ProgramFiles(x86)");
    let home = env_path("HOME").or_else(|| env_path("USERPROFILE"));
    let candidates = candidate_server_js_paths_from_env(
        lad.as_deref(),
        ad.as_deref(),
        pf.as_deref(),
        pf86.as_deref(),
        home.as_deref(),
        current_os_tag(),
    );
    discover_stremio_server_js_paths_in(&candidates)
}

fn detect_stremio_installed(server_js_paths: &[PathBuf]) -> bool {
    if !server_js_paths.is_empty() {
        return true;
    }
    let lad = env_path("LOCALAPPDATA");
    let ad = env_path("APPDATA");
    let pf = env_path("ProgramFiles");
    let pf86 = env_path("ProgramFiles(x86)");
    let home = env_path("HOME").or_else(|| env_path("USERPROFILE"));
    let dirs = candidate_stremio_install_dirs_from_env(
        lad.as_deref(),
        ad.as_deref(),
        pf.as_deref(),
        pf86.as_deref(),
        home.as_deref(),
        current_os_tag(),
    );
    dirs.into_iter().any(|d| d.exists())
}

const WINDOWS_STREMIO_EXE_NAMES: &[&str] = &[
    "stremio-shell-ng.exe",
    "stremio.exe",
    "Stremio.exe",
    "stremio-service.exe",
    "StremioService.exe",
];

fn push_windows_stremio_exes(out: &mut Vec<PathBuf>, dir: PathBuf) {
    for exe in WINDOWS_STREMIO_EXE_NAMES {
        out.push(dir.join(exe));
    }
}

/// Builds candidate Stremio Desktop executable paths from explicit environment inputs (pure, testable).
pub fn candidate_stremio_executable_paths_from_env(
    local_app_data: Option<&Path>,
    _app_data: Option<&Path>,
    program_files: Option<&Path>,
    program_files_x86: Option<&Path>,
    home: Option<&Path>,
    os: &str,
) -> Vec<PathBuf> {
    let mut out = Vec::new();
    match os {
        "windows" => {
            if let Some(lad) = local_app_data {
                let programs = lad.join("Programs");
                push_windows_stremio_exes(&mut out, programs.join("Stremio"));
                push_windows_stremio_exes(&mut out, programs.join("Stremio-5"));
                push_windows_stremio_exes(&mut out, programs.join("LNV").join("Stremio-4"));
                push_windows_stremio_exes(&mut out, programs.join("stremio-service"));
                push_windows_stremio_exes(&mut out, programs.join("Stremio Service"));
                push_windows_stremio_exes(&mut out, programs.join("StremioService"));
                push_windows_stremio_exes(&mut out, lad.join("Stremio"));
                push_windows_stremio_exes(&mut out, lad.join("stremio-service"));
            }
            if let Some(pf) = program_files {
                push_windows_stremio_exes(&mut out, pf.join("Stremio"));
                push_windows_stremio_exes(&mut out, pf.join("LNV").join("Stremio-4"));
                push_windows_stremio_exes(&mut out, pf.join("Stremio Service"));
            }
            if let Some(pf86) = program_files_x86 {
                push_windows_stremio_exes(&mut out, pf86.join("Stremio"));
                push_windows_stremio_exes(&mut out, pf86.join("LNV").join("Stremio-4"));
            }
        }
        "macos" => {
            out.push(PathBuf::from("/Applications/Stremio.app"));
            out.push(PathBuf::from("/Applications/StremioService.app"));
            if let Some(h) = home {
                out.push(h.join("Applications").join("Stremio.app"));
                out.push(h.join("Applications").join("StremioService.app"));
            }
        }
        _ => {
            out.push(PathBuf::from("/opt/stremio/stremio"));
            out.push(PathBuf::from("/usr/bin/stremio"));
            out.push(PathBuf::from("/usr/local/bin/stremio"));
            out.push(PathBuf::from("/usr/bin/stremio-service"));
            if let Some(h) = home {
                out.push(h.join(".local/bin/stremio"));
            }
        }
    }
    out
}

/// Returns the first existing `.app` bundle directory on macOS or executable file on Windows/Linux.
pub fn discover_stremio_executable_in(candidates: &[PathBuf], os: &str) -> Option<PathBuf> {
    if os == "macos" {
        candidates
            .iter()
            .find(|cand| {
                let is_app = cand
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("app"));
                if is_app {
                    cand.is_dir()
                } else {
                    cand.is_file()
                }
            })
            .cloned()
    } else {
        candidates.iter().find(|cand| cand.is_file()).cloned()
    }
}

/// Discovers the installed Stremio Desktop executable, checking standard locations and `server.js` parents.
pub fn discover_stremio_executable() -> Option<PathBuf> {
    let lad = env_path("LOCALAPPDATA");
    let ad = env_path("APPDATA");
    let pf = env_path("ProgramFiles");
    let pf86 = env_path("ProgramFiles(x86)");
    let home = env_path("HOME").or_else(|| env_path("USERPROFILE"));
    let os = current_os_tag();
    let mut candidates = candidate_stremio_executable_paths_from_env(
        lad.as_deref(),
        ad.as_deref(),
        pf.as_deref(),
        pf86.as_deref(),
        home.as_deref(),
        os,
    );
    for server_js in discover_stremio_server_js_paths() {
        if let Some(parent) = server_js.parent() {
            match os {
                "windows" => push_windows_stremio_exes(&mut candidates, parent.to_path_buf()),
                "macos" => {
                    if let Some(app_bundle) = server_js.ancestors().find(|p| {
                        p.extension()
                            .and_then(|ext| ext.to_str())
                            .is_some_and(|ext| ext.eq_ignore_ascii_case("app"))
                    }) {
                        candidates.push(app_bundle.to_path_buf());
                    }
                }
                _ => {
                    candidates.push(parent.join("stremio"));
                    candidates.push(parent.join("stremio-service"));
                }
            }
        }
    }
    discover_stremio_executable_in(&candidates, os)
}

/// Spawns Stremio Desktop detached so its local streaming server can start in the background.
pub fn launch_stremio_desktop() -> Result<String, String> {
    use std::process::{Command, Stdio};

    #[cfg(target_os = "windows")]
    {
        if let Some(exe) = discover_stremio_executable() {
            let mut cmd = Command::new(&exe);
            if let Some(parent) = exe.parent() {
                if !parent.as_os_str().is_empty() {
                    cmd.current_dir(parent);
                }
            }
            cmd.stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|e| format!("failed to launch {}: {e}", exe.display()))?;
            return Ok(exe.display().to_string());
        }
        Command::new("stremio")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("Stremio executable not found and fallback spawn failed: {e}"))?;
        Ok("stremio".to_string())
    }

    #[cfg(target_os = "macos")]
    {
        if let Some(app_bundle) = discover_stremio_executable() {
            Command::new("open")
                .arg("-a")
                .arg(&app_bundle)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|e| format!("failed to launch {}: {e}", app_bundle.display()))?;
            return Ok(app_bundle.display().to_string());
        }
        Command::new("open")
            .args(["-a", "Stremio"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("failed to launch Stremio via open: {e}"))?;
        Ok("Stremio".to_string())
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        if let Some(exe) = discover_stremio_executable() {
            let mut cmd = Command::new(&exe);
            if let Some(parent) = exe.parent() {
                if !parent.as_os_str().is_empty() {
                    cmd.current_dir(parent);
                }
            }
            cmd.stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|e| format!("failed to launch {}: {e}", exe.display()))?;
            return Ok(exe.display().to_string());
        }
        if Command::new("stremio")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .is_ok()
        {
            return Ok("stremio".to_string());
        }
        Command::new("flatpak")
            .args(["run", "com.stremio.Stremio"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("failed to launch stremio or flatpak com.stremio.Stremio: {e}"))?;
        Ok("com.stremio.Stremio".to_string())
    }
}

/// Finds the byte offset of the `vlc` key in Stremio's external-players dictionary.
/// Supports unquoted `vlc:`, double-quoted `"vlc":`, single-quoted `'vlc':`, and
/// both formatted and minified JS.
pub fn find_vlc_entry_insertion_index(content: &str) -> Option<usize> {
    let bytes = content.as_bytes();
    let mut best: Option<(i32, usize)> = None;
    let mut i = 0usize;

    while i + 4 < bytes.len() {
        // Match either `vlc` or `"vlc"` or `'vlc'`
        let (key_start, key_end) =
            if bytes[i..].starts_with(b"\"vlc\"") || bytes[i..].starts_with(b"'vlc'") {
                (i, i + 5)
            } else if bytes[i..].starts_with(b"vlc") {
                let before_ident = i > 0
                    && (bytes[i - 1].is_ascii_alphanumeric()
                        || bytes[i - 1] == b'_'
                        || bytes[i - 1] == b'$');
                let after_ident = bytes
                    .get(i + 3)
                    .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'$');
                if before_ident || after_ident {
                    i += 1;
                    continue;
                }
                (i, i + 3)
            } else {
                i += 1;
                continue;
            };

        // Must be preceded by `{` or `,` (or end of a block comment `*/`) ignoring ASCII whitespace.
        let mut back = key_start;
        while back > 0 && bytes[back - 1].is_ascii_whitespace() {
            back -= 1;
        }
        let valid_prefix = back > 0
            && (bytes[back - 1] == b'{'
                || bytes[back - 1] == b','
                || (back >= 2 && bytes[back - 2] == b'*' && bytes[back - 1] == b'/'));

        if !valid_prefix {
            i = key_end;
            continue;
        }

        // Must be followed by optional whitespace, `:`, optional whitespace, `{`.
        let mut fwd = key_end;
        while fwd < bytes.len() && bytes[fwd].is_ascii_whitespace() {
            fwd += 1;
        }
        if bytes.get(fwd) != Some(&b':') {
            i = key_end;
            continue;
        }
        fwd += 1;
        while fwd < bytes.len() && bytes[fwd].is_ascii_whitespace() {
            fwd += 1;
        }
        if bytes.get(fwd) != Some(&b'{') {
            i = key_end;
            continue;
        }

        let lookahead_end = (fwd + 1200).min(content.len());
        let snippet = &content[fwd..lookahead_end];
        let mut score = 0i32;
        if snippet.contains("subArg") {
            score += 4;
        }
        if snippet.contains("timeArg") {
            score += 4;
        }
        if snippet.contains("args") {
            score += 2;
        }
        if snippet.contains("win32") || snippet.contains("darwin") || snippet.contains("linux") {
            score += 2;
        }
        if snippet.contains("title") {
            score += 1;
        }
        if snippet.contains("VLC") || snippet.contains("--no-video-title-show") {
            score += 2;
        }

        match best {
            Some((best_score, _)) if score <= best_score => {}
            _ => best = Some((score, key_start)),
        }

        i = key_end;
    }

    best.map(|(_, idx)| idx)
}

fn format_external_player_path(exe_path: &Path, force_quotes: bool) -> Result<String, String> {
    let exe_str = exe_path.to_string_lossy();
    let clean_exe = exe_str.trim().trim_matches('"');
    let formatted = if force_quotes || clean_exe.chars().any(char::is_whitespace) {
        format!("\"{clean_exe}\"")
    } else {
        clean_exe.to_string()
    };
    serde_json::to_string(&formatted)
        .map_err(|e| format!("failed to serialize executable path: {e}"))
}

fn build_floatplay_external_player_snippet(
    exe_path: &Path,
    indent: Option<&str>,
) -> Result<String, String> {
    // Wrap Windows paths in literal double quotes so `server.js` `child.exec(fullCmd)`
    // (`cmd.exe`) does not split paths containing spaces (e.g. `Program Files` or repo dirs).
    // Note: Stremio's `server.js` concatenates `subArg + subsFile` with no suffix hook, so
    // `subArg` stays `--sub-file=` (an unclosed quote would swallow `playCmd`'s opening quote);
    // space-split or quoted `--sub-file` values are handled in `parse_external_player_cli_options`.
    let posix_exe_json = format_external_player_path(exe_path, false)?;
    let win32_exe_json = format_external_player_path(exe_path, true)?;

    if let Some(ind) = indent {
        let inner = format!("{ind}    ");
        Ok(format!(
            "{FLOATPLAY_EXTERNAL_PLAYER_START}floatplay: {{\n\
{inner}title: \"FloatPlay\",\n\
{inner}args: [\"--stremio-desktop\"],\n\
{inner}subArg: \"--sub-file=\",\n\
{inner}timeArg: \"--start-time=\",\n\
{inner}playArg: \"\",\n\
{inner}darwin: {{ path: [{posix_exe_json}] }},\n\
{inner}linux: {{ path: [{posix_exe_json}] }},\n\
{inner}win32: {{ path: [{win32_exe_json}] }}\n\
{ind}}},\n\
{ind}{FLOATPLAY_EXTERNAL_PLAYER_END}"
        ))
    } else {
        Ok(format!(
            "{FLOATPLAY_EXTERNAL_PLAYER_START}floatplay:{{title:\"FloatPlay\",args:[\"--stremio-desktop\"],subArg:\"--sub-file=\",timeArg:\"--start-time=\",playArg:\"\",darwin:{{path:[{posix_exe_json}]}},linux:{{path:[{posix_exe_json}]}},win32:{{path:[{win32_exe_json}]}}}},{FLOATPLAY_EXTERNAL_PLAYER_END}"
        ))
    }
}

fn line_indent_at(content: &str, idx: usize) -> Option<&str> {
    let prefix = &content[..idx];
    let line_start = prefix.rfind('\n').map(|pos| pos + 1)?;
    let between = &content[line_start..idx];
    if between.bytes().all(|b| b == b' ' || b == b'\t') {
        Some(between)
    } else {
        None
    }
}

/// Inserts FloatPlay into Stremio's external-players dictionary right before `vlc:`.
/// Re-patching strips any prior delimited FloatPlay block first.
pub fn patch_stremio_server_js(content: &str, exe_path: &Path) -> Result<String, String> {
    let clean = unpatch_stremio_server_js(content);
    let insert_idx = find_vlc_entry_insertion_index(&clean).ok_or_else(|| {
        "Could not find external players (`vlc:`) definition in server.js".to_string()
    })?;
    let indent = line_indent_at(&clean, insert_idx);
    let snippet = build_floatplay_external_player_snippet(exe_path, indent)?;

    let mut out = String::with_capacity(clean.len() + snippet.len());
    out.push_str(&clean[..insert_idx]);
    out.push_str(&snippet);
    out.push_str(&clean[insert_idx..]);
    Ok(out)
}

/// Removes any FloatPlay delimited external-player block from `server.js`.
pub fn unpatch_stremio_server_js(content: &str) -> String {
    let mut current = content.to_string();
    while let Some(start) = current.find(FLOATPLAY_EXTERNAL_PLAYER_START) {
        let search_from = start + FLOATPLAY_EXTERNAL_PLAYER_START.len();
        let Some(rel_end) = current[search_from..].find(FLOATPLAY_EXTERNAL_PLAYER_END) else {
            break;
        };
        let end = search_from + rel_end + FLOATPLAY_EXTERNAL_PLAYER_END.len();
        current.replace_range(start..end, "");
    }
    current
}

/// Returns `true` when `content` contains the FloatPlay external-player block matching `exe_path`.
pub fn is_stremio_server_js_patched(content: &str, exe_path: &Path) -> bool {
    let Some(start) = content.find(FLOATPLAY_EXTERNAL_PLAYER_START) else {
        return false;
    };
    let search_from = start + FLOATPLAY_EXTERNAL_PLAYER_START.len();
    let Some(rel_end) = content[search_from..].find(FLOATPLAY_EXTERNAL_PLAYER_END) else {
        return false;
    };
    let block = &content[search_from..search_from + rel_end];
    if !block.contains("floatplay") || !block.contains("FloatPlay") {
        return false;
    }
    let Ok(win32_exe_json) = format_external_player_path(exe_path, true) else {
        return false;
    };
    if cfg!(target_os = "windows") {
        block
            .to_ascii_lowercase()
            .contains(&win32_exe_json.to_ascii_lowercase())
    } else {
        let Ok(posix_exe_json) = format_external_player_path(exe_path, false) else {
            return false;
        };
        block.contains(&posix_exe_json) && block.contains(&win32_exe_json)
    }
}

fn backup_path_for(path: &Path) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(".floatplay.bak");
    PathBuf::from(os)
}

fn write_file_atomic(target: &Path, content: &str) -> Result<(), String> {
    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let file_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("server.js");
    let unique = format!("{file_name}.floatplay.tmp.{}", std::process::id());
    let tmp_path = parent.join(unique);

    {
        let mut file = std::fs::File::create(&tmp_path)
            .map_err(|e| format!("failed to create temp file {}: {e}", tmp_path.display()))?;
        file.write_all(content.as_bytes())
            .map_err(|e| format!("failed to write temp file {}: {e}", tmp_path.display()))?;
        file.sync_all()
            .map_err(|e| format!("failed to sync temp file {}: {e}", tmp_path.display()))?;
    }

    if let Err(err) = std::fs::rename(&tmp_path, target) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(format!("failed to replace {}: {err}", target.display()));
    }
    Ok(())
}

/// Applies the FloatPlay patch to a `server.js` file on disk, creating `.floatplay.bak` first.
/// Returns `Ok(true)` if the file was updated or `Ok(false)` if already up-to-date.
pub fn patch_server_js_file(path: &Path, exe_path: &Path) -> Result<bool, String> {
    let content = std::fs::read_to_string(path)
        .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    if is_stremio_server_js_patched(&content, exe_path) {
        return Ok(false);
    }

    let bak_path = backup_path_for(path);
    if !bak_path.exists() {
        let clean_backup = unpatch_stremio_server_js(&content);
        write_file_atomic(&bak_path, &clean_backup)?;
    }

    let patched = patch_stremio_server_js(&content, exe_path)?;
    write_file_atomic(path, &patched)?;
    Ok(true)
}

/// Removes the FloatPlay patch from a `server.js` file on disk.
/// Returns `Ok(true)` if the file was modified.
pub fn unpatch_server_js_file(path: &Path) -> Result<bool, String> {
    let content = std::fs::read_to_string(path)
        .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    if !content.contains(FLOATPLAY_EXTERNAL_PLAYER_START) {
        return Ok(false);
    }
    let clean = unpatch_stremio_server_js(&content);
    write_file_atomic(path, &clean)?;
    Ok(true)
}

#[cfg(any(target_os = "windows", test))]
fn resolve_m3u_user_choice_prog_id(
    user_choice_latest: Option<&str>,
    user_choice: Option<&str>,
) -> Option<String> {
    user_choice_latest
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| user_choice.map(str::trim).filter(|s| !s.is_empty()))
        .map(str::to_string)
}

#[cfg(any(target_os = "windows", test))]
fn is_external_m3u_user_choice(prog_id: Option<&str>) -> bool {
    prog_id.is_some_and(|prog| {
        let p = prog.trim();
        !p.is_empty()
            && !p.eq_ignore_ascii_case("FloatPlay.M3U")
            && !p.eq_ignore_ascii_case("M3U Media Playlist")
    })
}

#[cfg(target_os = "windows")]
mod win_m3u_registry {
    use std::path::Path;

    use windows::core::PCWSTR;
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyW, RegDeleteTreeW, RegDeleteValueW, RegGetValueW, RegOpenKeyExW,
        RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_NONE, REG_SZ,
        RRF_RT_ANY, RRF_RT_REG_SZ,
    };

    #[link(name = "shell32")]
    extern "system" {
        fn SHChangeNotify(
            w_event_id: i32,
            u_flags: u32,
            dw_item1: *const std::ffi::c_void,
            dw_item2: *const std::ffi::c_void,
        );
    }

    const SHCNE_ASSOCCHANGED: i32 = 0x0800_0000;
    const SHCNF_IDLIST: u32 = 0x0000;
    const PROG_ID: &str = "FloatPlay.M3U";
    const LEGACY_M3U_PROG_ID: &str = "M3U Media Playlist";

    fn notify_shell_assoc_changed() {
        unsafe {
            SHChangeNotify(
                SHCNE_ASSOCCHANGED,
                SHCNF_IDLIST,
                std::ptr::null(),
                std::ptr::null(),
            );
        }
    }

    fn exe_app_key(exe_path: &Path) -> String {
        let name = exe_path
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|n| !n.trim().is_empty())
            .unwrap_or("floatplay-desktop.exe");
        format!(r"Software\Classes\Applications\{name}")
    }

    fn to_wide_null(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn read_reg_sz(subkey: &str, value_name: Option<&str>) -> Option<String> {
        let subkey_w = to_wide_null(subkey);
        let value_w = value_name.map(to_wide_null);
        let mut buf = [0u16; 1024];
        let mut byte_len = (buf.len() * std::mem::size_of::<u16>()) as u32;
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                PCWSTR(subkey_w.as_ptr()),
                value_w
                    .as_ref()
                    .map(|v| PCWSTR(v.as_ptr()))
                    .unwrap_or(PCWSTR::null()),
                RRF_RT_REG_SZ,
                None,
                Some(buf.as_mut_ptr().cast()),
                Some(&mut byte_len),
            )
        };
        if status != ERROR_SUCCESS {
            return None;
        }
        let wchar_len = (byte_len as usize) / std::mem::size_of::<u16>();
        let slice = &buf[..wchar_len.min(buf.len())];
        let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
        Some(String::from_utf16_lossy(&slice[..end]))
    }

    fn reg_value_exists(subkey: &str, value_name: &str) -> bool {
        let subkey_w = to_wide_null(subkey);
        let value_w = to_wide_null(value_name);
        let mut byte_len = 0u32;
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                PCWSTR(subkey_w.as_ptr()),
                PCWSTR(value_w.as_ptr()),
                RRF_RT_ANY,
                None,
                None,
                Some(&mut byte_len),
            )
        };
        status == ERROR_SUCCESS
    }

    fn write_reg_sz(subkey: &str, value_name: Option<&str>, data: &str) -> Result<(), String> {
        let subkey_w = to_wide_null(subkey);
        let value_w = value_name.map(to_wide_null);
        let data_w = to_wide_null(data);
        let byte_slice: &[u8] = unsafe {
            std::slice::from_raw_parts(
                data_w.as_ptr().cast::<u8>(),
                data_w.len() * std::mem::size_of::<u16>(),
            )
        };

        let mut hkey = HKEY::default();
        let status =
            unsafe { RegCreateKeyW(HKEY_CURRENT_USER, PCWSTR(subkey_w.as_ptr()), &mut hkey) };
        if status != ERROR_SUCCESS {
            return Err(format!("RegCreateKeyW({subkey}) failed: {:?}", status));
        }

        let set_status = unsafe {
            RegSetValueExW(
                hkey,
                value_w
                    .as_ref()
                    .map(|v| PCWSTR(v.as_ptr()))
                    .unwrap_or(PCWSTR::null()),
                0,
                REG_SZ,
                Some(byte_slice),
            )
        };
        unsafe {
            let _ = RegCloseKey(hkey);
        }
        if set_status != ERROR_SUCCESS {
            return Err(format!("RegSetValueExW({subkey}) failed: {:?}", set_status));
        }
        Ok(())
    }

    fn write_reg_none(subkey: &str, value_name: &str) -> Result<(), String> {
        let subkey_w = to_wide_null(subkey);
        let value_w = to_wide_null(value_name);
        let mut hkey = HKEY::default();
        let status =
            unsafe { RegCreateKeyW(HKEY_CURRENT_USER, PCWSTR(subkey_w.as_ptr()), &mut hkey) };
        if status != ERROR_SUCCESS {
            return Err(format!("RegCreateKeyW({subkey}) failed: {:?}", status));
        }
        let set_status =
            unsafe { RegSetValueExW(hkey, PCWSTR(value_w.as_ptr()), 0, REG_NONE, Some(&[])) };
        unsafe {
            let _ = RegCloseKey(hkey);
        }
        if set_status != ERROR_SUCCESS {
            return Err(format!("RegSetValueExW({subkey}) failed: {:?}", set_status));
        }
        Ok(())
    }

    fn delete_reg_value(subkey: &str, value_name: Option<&str>) {
        let subkey_w = to_wide_null(subkey);
        let value_w = value_name.map(to_wide_null);
        let mut hkey = HKEY::default();
        let status = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(subkey_w.as_ptr()),
                0,
                KEY_READ | KEY_SET_VALUE,
                &mut hkey,
            )
        };
        if status == ERROR_SUCCESS {
            unsafe {
                let _ = RegDeleteValueW(
                    hkey,
                    value_w
                        .as_ref()
                        .map(|v| PCWSTR(v.as_ptr()))
                        .unwrap_or(PCWSTR::null()),
                );
                let _ = RegCloseKey(hkey);
            }
        }
    }

    fn delete_reg_tree(subkey: &str) {
        let subkey_w = to_wide_null(subkey);
        unsafe {
            let _ = RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(subkey_w.as_ptr()));
        }
    }

    pub fn current_m3u_user_choice() -> Option<String> {
        let latest = read_reg_sz(
            r"Software\Microsoft\Windows\CurrentVersion\Explorer\FileExts\.m3u\UserChoiceLatest\ProgId",
            Some("ProgId"),
        );
        let legacy = read_reg_sz(
            r"Software\Microsoft\Windows\CurrentVersion\Explorer\FileExts\.m3u\UserChoice",
            Some("ProgId"),
        );
        super::resolve_m3u_user_choice_prog_id(latest.as_deref(), legacy.as_deref())
    }

    pub fn is_m3u_associated(exe_path: &Path) -> bool {
        let Some(cmd) = read_reg_sz(r"Software\Classes\FloatPlay.M3U\shell\open\command", None)
        else {
            return false;
        };
        if !crate::deep_link_command_matches_exe(&cmd, exe_path) {
            return false;
        }
        let app_cmd_key = format!(r"{}\shell\open\command", exe_app_key(exe_path));
        let Some(app_cmd) = read_reg_sz(&app_cmd_key, None) else {
            return false;
        };
        if !crate::deep_link_command_matches_exe(&app_cmd, exe_path) {
            return false;
        }
        reg_value_exists(r"Software\Classes\.m3u\OpenWithProgids", PROG_ID)
            && reg_value_exists(r"Software\Classes\.m3u8\OpenWithProgids", PROG_ID)
            && reg_value_exists(
                r"Software\Microsoft\Windows\CurrentVersion\Explorer\FileExts\.m3u\OpenWithProgids",
                PROG_ID,
            )
    }

    pub fn install_m3u_association(exe_path: &Path) -> Result<(), String> {
        let exe_str = exe_path.to_string_lossy();
        let open_cmd = format!("\"{exe_str}\" \"%1\"");
        let icon_ref = format!("\"{exe_str}\",0");

        write_reg_sz(
            r"Software\Classes\FloatPlay.M3U",
            None,
            "FloatPlay Media Playlist",
        )?;
        write_reg_sz(
            r"Software\Classes\FloatPlay.M3U",
            Some("FriendlyTypeName"),
            "FloatPlay Media Playlist",
        )?;
        write_reg_sz(
            r"Software\Classes\FloatPlay.M3U\Application",
            Some("ApplicationName"),
            "FloatPlay",
        )?;
        write_reg_sz(
            r"Software\Classes\FloatPlay.M3U\Application",
            Some("ApplicationDescription"),
            "FloatPlay floating media overlay & external player",
        )?;
        write_reg_sz(
            r"Software\Classes\FloatPlay.M3U\DefaultIcon",
            None,
            &icon_ref,
        )?;
        write_reg_sz(r"Software\Classes\FloatPlay.M3U\shell", None, "open")?;
        write_reg_sz(
            r"Software\Classes\FloatPlay.M3U\shell\open",
            None,
            "Watch in FloatPlay",
        )?;
        write_reg_sz(
            r"Software\Classes\FloatPlay.M3U\shell\open",
            Some("FriendlyAppName"),
            "FloatPlay",
        )?;
        write_reg_sz(
            r"Software\Classes\FloatPlay.M3U\shell\open\command",
            None,
            &open_cmd,
        )?;

        // Register Applications\<exe> so Windows "Open with" & Stremio v5 .m3u external player
        // consistently surface "FloatPlay" across portable and installed builds.
        let app_key = exe_app_key(exe_path);
        write_reg_sz(&app_key, Some("FriendlyAppName"), "FloatPlay")?;
        write_reg_sz(&format!(r"{app_key}\DefaultIcon"), None, &icon_ref)?;
        write_reg_sz(&format!(r"{app_key}\shell"), None, "open")?;
        write_reg_sz(
            &format!(r"{app_key}\shell\open"),
            None,
            "Watch in FloatPlay",
        )?;
        write_reg_sz(&format!(r"{app_key}\shell\open\command"), None, &open_cmd)?;
        let supported_types_key = format!(r"{app_key}\SupportedTypes");
        for ext in [
            ".m3u", ".m3u8", ".mp4", ".mkv", ".webm", ".mov", ".avi", ".ts", ".m4v",
        ] {
            write_reg_sz(&supported_types_key, Some(ext), "")?;
        }

        // Register Windows Default Apps capabilities under HKCU.
        write_reg_sz(
            r"Software\FloatPlay\Capabilities",
            Some("ApplicationName"),
            "FloatPlay",
        )?;
        write_reg_sz(
            r"Software\FloatPlay\Capabilities",
            Some("ApplicationDescription"),
            "FloatPlay floating media overlay & external player",
        )?;
        for ext in [
            ".m3u", ".m3u8", ".mp4", ".mkv", ".webm", ".mov", ".avi", ".ts",
        ] {
            write_reg_sz(
                r"Software\FloatPlay\Capabilities\FileAssociations",
                Some(ext),
                PROG_ID,
            )?;
        }
        write_reg_sz(
            r"Software\RegisteredApplications",
            Some("FloatPlay"),
            r"Software\FloatPlay\Capabilities",
        )?;

        // Add FloatPlay.M3U to OpenWithProgids in both Software\Classes and Explorer\FileExts.
        write_reg_none(r"Software\Classes\.m3u\OpenWithProgids", PROG_ID)?;
        write_reg_none(r"Software\Classes\.m3u8\OpenWithProgids", PROG_ID)?;
        write_reg_none(
            r"Software\Microsoft\Windows\CurrentVersion\Explorer\FileExts\.m3u\OpenWithProgids",
            PROG_ID,
        )?;
        write_reg_none(
            r"Software\Microsoft\Windows\CurrentVersion\Explorer\FileExts\.m3u8\OpenWithProgids",
            PROG_ID,
        )?;

        // Refresh stale legacy "M3U Media Playlist" entry left by prior Tauri bundle associations.
        if read_reg_sz(&format!(r"Software\Classes\{LEGACY_M3U_PROG_ID}"), None).is_some() {
            let _ = write_reg_sz(
                &format!(r"Software\Classes\{LEGACY_M3U_PROG_ID}\DefaultIcon"),
                None,
                &icon_ref,
            );
            let _ = write_reg_sz(
                &format!(r"Software\Classes\{LEGACY_M3U_PROG_ID}\shell\open"),
                None,
                "Open with FloatPlay",
            );
            let _ = write_reg_sz(
                &format!(r"Software\Classes\{LEGACY_M3U_PROG_ID}\shell\open\command"),
                None,
                &open_cmd,
            );
        }

        // Bind FloatPlay.M3U as default when no external ProgID owns .m3u/.m3u8 (or when legacy FloatPlay owns it).
        for ext_key in [r"Software\Classes\.m3u", r"Software\Classes\.m3u8"] {
            let current = read_reg_sz(ext_key, None);
            let trimmed = current.as_deref().map(str::trim).unwrap_or("");
            if trimmed.is_empty() || trimmed == LEGACY_M3U_PROG_ID {
                write_reg_sz(ext_key, None, PROG_ID)?;
            }
        }
        notify_shell_assoc_changed();
        Ok(())
    }

    pub fn uninstall_m3u_association(exe_path: Option<&Path>) {
        delete_reg_value(r"Software\Classes\.m3u\OpenWithProgids", Some(PROG_ID));
        delete_reg_value(r"Software\Classes\.m3u8\OpenWithProgids", Some(PROG_ID));
        delete_reg_value(
            r"Software\Microsoft\Windows\CurrentVersion\Explorer\FileExts\.m3u\OpenWithProgids",
            Some(PROG_ID),
        );
        delete_reg_value(
            r"Software\Microsoft\Windows\CurrentVersion\Explorer\FileExts\.m3u8\OpenWithProgids",
            Some(PROG_ID),
        );
        if read_reg_sz(r"Software\Classes\.m3u", None).as_deref() == Some(PROG_ID) {
            delete_reg_value(r"Software\Classes\.m3u", None);
        }
        if read_reg_sz(r"Software\Classes\.m3u8", None).as_deref() == Some(PROG_ID) {
            delete_reg_value(r"Software\Classes\.m3u8", None);
        }
        delete_reg_value(r"Software\RegisteredApplications", Some("FloatPlay"));
        delete_reg_tree(r"Software\FloatPlay\Capabilities");
        if let Some(exe) = exe_path {
            delete_reg_tree(&exe_app_key(exe));
        } else {
            delete_reg_tree(r"Software\Classes\Applications\floatplay-desktop.exe");
        }
        delete_reg_tree(r"Software\Classes\FloatPlay.M3U");
        notify_shell_assoc_changed();
    }
}

fn current_exe_path() -> Result<PathBuf, String> {
    std::env::current_exe().map_err(|e| format!("failed to locate current executable: {e}"))
}

fn check_m3u_associated(exe_path: Option<&Path>) -> bool {
    #[cfg(target_os = "windows")]
    {
        exe_path.is_some_and(win_m3u_registry::is_m3u_associated)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = exe_path;
        false
    }
}

/// Queries the current Stremio Desktop integration status on the host.
pub fn get_status() -> StremioDesktopIntegrationStatus {
    let exe = current_exe_path().ok();
    let paths = discover_stremio_server_js_paths();
    let stremio_installed = detect_stremio_installed(&paths);
    let m3u_associated = check_m3u_associated(exe.as_deref());
    let server_js_strings: Vec<String> = paths
        .iter()
        .map(|p| p.to_string_lossy().to_string())
        .collect();

    let all_patched = !paths.is_empty()
        && exe.as_deref().is_some_and(|exe_path| {
            paths.iter().all(|p| {
                std::fs::read_to_string(p)
                    .map(|c| is_stremio_server_js_patched(&c, exe_path))
                    .unwrap_or(false)
            })
        });

    let installed = if !paths.is_empty() {
        all_patched
    } else if stremio_installed {
        m3u_associated
    } else {
        false
    };

    let needs_stremio_restart = SERVER_JS_MODIFIED_THIS_SESSION.load(Ordering::Relaxed);
    let m3u_user_choice_other = {
        #[cfg(target_os = "windows")]
        {
            is_external_m3u_user_choice(win_m3u_registry::current_m3u_user_choice().as_deref())
        }
        #[cfg(not(target_os = "windows"))]
        {
            false
        }
    };
    let message = if !stremio_installed {
        Some("Stremio Desktop was not detected in default install folders.".to_string())
    } else if !paths.is_empty() && all_patched {
        Some(
            "FloatPlay is added to Stremio Desktop's player menu (\"Play in FloatPlay\" inside the player '...' / right-click menu)."
                .to_string(),
        )
    } else if paths.is_empty() && m3u_associated {
        if m3u_user_choice_other {
            Some("FloatPlay is registered in Windows 'Open with' for .m3u/.m3u8. Set Stremio's 'Play in external player' to M3U Playlist and pick FloatPlay (or set it in Default Apps).".to_string())
        } else {
            Some(
                "Stremio v5 .m3u/.m3u8 external-player association is registered for FloatPlay."
                    .to_string(),
            )
        }
    } else {
        None
    };

    StremioDesktopIntegrationStatus {
        stremio_installed,
        server_js_paths: server_js_strings,
        installed,
        m3u_associated,
        needs_stremio_restart,
        message,
    }
}

/// Installs FloatPlay into Stremio Desktop (`server.js` + Windows `.m3u` association).
pub fn install_integration() -> Result<StremioDesktopIntegrationStatus, String> {
    let exe_path = current_exe_path()?;
    let paths = discover_stremio_server_js_paths();
    let mut modified_server_js = false;
    let mut errors = Vec::new();

    for path in &paths {
        match patch_server_js_file(path, &exe_path) {
            Ok(changed) => {
                if changed {
                    modified_server_js = true;
                }
            }
            Err(err) => errors.push(format!("{}: {err}", path.display())),
        }
    }

    #[cfg(target_os = "windows")]
    win_m3u_registry::install_m3u_association(&exe_path)?;

    if !errors.is_empty() && paths.len() == errors.len() {
        return Err(errors.join("; "));
    }

    if modified_server_js {
        SERVER_JS_MODIFIED_THIS_SESSION.store(true, Ordering::Relaxed);
    }

    let mut status = get_status();
    if modified_server_js {
        status.needs_stremio_restart = true;
        status.message = Some(
            "Added \"Play in FloatPlay\" to Stremio Desktop's player menu. Restart Stremio Desktop for the option to appear."
                .to_string(),
        );
    } else if paths.is_empty() {
        #[cfg(target_os = "windows")]
        {
            status.message = Some(
                "Registered FloatPlay .m3u/.m3u8 association for Stremio v5 external-player handoff."
                    .to_string(),
            );
        }
        #[cfg(not(target_os = "windows"))]
        {
            return Err("Could not locate Stremio Desktop server.js on this system.".to_string());
        }
    }
    Ok(status)
}

/// Removes FloatPlay from Stremio Desktop (`server.js` + Windows `.m3u` association).
pub fn uninstall_integration() -> Result<StremioDesktopIntegrationStatus, String> {
    let paths = discover_stremio_server_js_paths();
    let mut modified_server_js = false;
    let mut errors = Vec::new();

    for path in &paths {
        match unpatch_server_js_file(path) {
            Ok(changed) => {
                if changed {
                    modified_server_js = true;
                }
            }
            Err(err) => errors.push(format!("{}: {err}", path.display())),
        }
    }

    #[cfg(target_os = "windows")]
    win_m3u_registry::uninstall_m3u_association(current_exe_path().ok().as_deref());

    if !errors.is_empty() {
        return Err(errors.join("; "));
    }

    if modified_server_js {
        SERVER_JS_MODIFIED_THIS_SESSION.store(true, Ordering::Relaxed);
    }

    let mut status = get_status();
    if modified_server_js {
        status.needs_stremio_restart = true;
        status.message = Some(
            "Removed FloatPlay from Stremio Desktop. Restart Stremio Desktop to apply.".to_string(),
        );
    } else {
        status.message = Some("Removed FloatPlay Stremio Desktop integration.".to_string());
    }
    Ok(status)
}

/// Registers Windows `.m3u`/`.m3u8` `OpenWithProgids`, `Applications\<exe>`, and Default Apps
/// capabilities for the currently running FloatPlay binary on startup.
pub fn ensure_startup_windows_association() {
    #[cfg(target_os = "windows")]
    {
        if let Ok(exe_path) = current_exe_path() {
            if !win_m3u_registry::is_m3u_associated(&exe_path) {
                let _ = win_m3u_registry::install_m3u_association(&exe_path);
            }
        }
    }
}

/// Opens Windows Settings -> Default apps so the user can assign `.m3u` / `.m3u8` to FloatPlay.
pub fn open_windows_default_apps() -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("explorer.exe")
            .arg("ms-settings:defaultapps")
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("failed to open Windows Default Apps settings: {e}"))
    }
    #[cfg(not(target_os = "windows"))]
    {
        Err("Windows Default Apps is only available on Windows.".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patch_and_unpatch_pretty_server_js_roundtrips_cleanly() {
        let original = r#"
var externalPlayers = {
    vlc: {
        title: "VLC",
        args: ["--no-video-title-show"],
        subArg: "--sub-file=",
        timeArg: "--start-time=",
        win32: { path: ["C:\\Program Files\\VideoLAN\\VLC\\vlc.exe"] }
    },
    mpv: {
        title: "MPV"
    }
};
"#;
        let exe = Path::new(r"C:\Program Files\FloatPlay\floatplay.exe");
        let patched = patch_stremio_server_js(original, exe).expect("patch pretty");
        assert!(is_stremio_server_js_patched(&patched, exe));
        assert!(patched.contains(FLOATPLAY_EXTERNAL_PLAYER_START));
        assert!(patched.contains(FLOATPLAY_EXTERNAL_PLAYER_END));
        assert!(patched.contains("title: \"FloatPlay\""));
        assert!(patched.contains("args: [\"--stremio-desktop\"]"));
        assert!(patched.contains("subArg: \"--sub-file=\""));
        assert!(patched.contains("timeArg: \"--start-time=\""));
        assert!(patched.contains(r#""\"C:\\Program Files\\FloatPlay\\floatplay.exe\"""#));

        let float_pos = patched.find("floatplay:").unwrap();
        let vlc_pos = patched.find("vlc:").unwrap();
        assert!(float_pos < vlc_pos, "floatplay entry must precede vlc:");

        let unpatched = unpatch_stremio_server_js(&patched);
        assert_eq!(unpatched, original);
        assert!(!is_stremio_server_js_patched(&unpatched, exe));
    }

    #[test]
    fn legacy_unquoted_server_js_patch_upgrades_and_unpatches_cleanly() {
        let original = "var players={vlc:{title:\"VLC\",win32:{path:['\"C:\\\\Program Files\\\\VideoLAN\\\\VLC\\\\vlc.exe\"']}}};";
        let exe = Path::new(
            r"C:\Users\Rick\Desktop\cuck folder\project 1\target\release\floatplay-desktop.exe",
        );
        let exe_json = serde_json::to_string(exe.to_string_lossy().as_ref()).unwrap();
        let legacy_patched = format!(
            "var players={{{FLOATPLAY_EXTERNAL_PLAYER_START}floatplay:{{title:\"FloatPlay\",args:[\"--stremio-desktop\"],subArg:\"--sub-file=\",timeArg:\"--start-time=\",playArg:\"\",darwin:{{path:[{exe_json}]}},linux:{{path:[{exe_json}]}},win32:{{path:[{exe_json}]}}}},{FLOATPLAY_EXTERNAL_PLAYER_END}vlc:{{title:\"VLC\",win32:{{path:['\"C:\\\\Program Files\\\\VideoLAN\\\\VLC\\\\vlc.exe\"']}}}}}};"
        );

        assert!(
            !is_stremio_server_js_patched(&legacy_patched, exe),
            "legacy unquoted win32.path must trigger upgrade on Windows/cross-platform check"
        );

        let upgraded = patch_stremio_server_js(&legacy_patched, exe).expect("upgrade legacy patch");
        assert!(is_stremio_server_js_patched(&upgraded, exe));
        let expected_quoted_win32 =
            serde_json::to_string(&format!("\"{}\"", exe.to_string_lossy())).unwrap();
        assert!(upgraded.contains(&format!("win32:{{path:[{expected_quoted_win32}]}}")));
        assert_eq!(unpatch_stremio_server_js(&upgraded), original);
        assert_eq!(unpatch_stremio_server_js(&legacy_patched), original);
    }

    #[test]
    fn win11_user_choice_latest_overrides_stale_legacy_user_choice() {
        assert_eq!(
            resolve_m3u_user_choice_prog_id(
                Some("FloatPlay.M3U"),
                Some("AppXqj98qxeaynz6dv4459ayz6bnqxbyaqcs")
            ),
            Some("FloatPlay.M3U".to_string())
        );
        assert_eq!(
            resolve_m3u_user_choice_prog_id(None, Some("VLC.m3u")),
            Some("VLC.m3u".to_string())
        );
        assert_eq!(
            resolve_m3u_user_choice_prog_id(Some("  "), Some("VLC.m3u")),
            Some("VLC.m3u".to_string())
        );
        assert!(!is_external_m3u_user_choice(Some("FloatPlay.M3U")));
        assert!(!is_external_m3u_user_choice(Some("M3U Media Playlist")));
        assert!(is_external_m3u_user_choice(Some("VLC.m3u")));
    }

    #[test]
    fn patch_and_unpatch_minified_server_js_with_quoted_vlc_and_false_positives() {
        let original = r#"function f(){var s="vlc: ignored";switch(x){case "vlc":return 1;}var p={foo:{a:1},"vlc":{title:"VLC",args:["--no-video-title-show"],subArg:"--sub-file=",timeArg:"--start-time="}};return p;}"#;
        let exe = Path::new("/Applications/FloatPlay.app/Contents/MacOS/FloatPlay");

        let patched = patch_stremio_server_js(original, exe).expect("patch minified");
        assert!(is_stremio_server_js_patched(&patched, exe));
        assert!(patched.contains(r#"{foo:{a:1},/* FLOATPLAY_EXTERNAL_PLAYER_START */floatplay:{"#));
        assert!(patched.contains(r#"/* FLOATPLAY_EXTERNAL_PLAYER_END */"vlc":{"#));
        assert!(patched.contains(r#"title:"FloatPlay""#));
        assert!(patched.contains(r#"args:["--stremio-desktop"]"#));

        // Re-patching with a new exe path replaces the existing block rather than duplicating it.
        let exe2 = Path::new("/usr/local/bin/floatplay");
        let repatched = patch_stremio_server_js(&patched, exe2).expect("repatch");
        assert_eq!(
            repatched.matches(FLOATPLAY_EXTERNAL_PLAYER_START).count(),
            1
        );
        assert!(is_stremio_server_js_patched(&repatched, exe2));
        assert!(!is_stremio_server_js_patched(&repatched, exe));

        let unpatched = unpatch_stremio_server_js(&repatched);
        assert_eq!(unpatched, original);
    }

    #[test]
    fn patch_server_js_returns_error_when_vlc_entry_is_missing() {
        let err = patch_stremio_server_js("var x = { foo: 1 };", Path::new("floatplay.exe"))
            .expect_err("missing vlc must error");
        assert!(err.contains("vlc"));
    }

    #[test]
    fn file_patch_creates_clean_backup_and_is_idempotent() {
        let dir = std::env::temp_dir().join(format!(
            "floatplay_stremio_desktop_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let server_js = dir.join("server.js");
        let original =
            "var players={vlc:{title:\"VLC\",subArg:\"--sub-file=\",timeArg:\"--start-time=\"}};";
        std::fs::write(&server_js, original).unwrap();

        let exe = Path::new(r"C:\Tools\FloatPlay\floatplay.exe");
        assert!(patch_server_js_file(&server_js, exe).expect("first patch"));
        assert!(!patch_server_js_file(&server_js, exe).expect("idempotent second patch"));

        let bak_path = backup_path_for(&server_js);
        assert!(bak_path.is_file());
        assert_eq!(std::fs::read_to_string(&bak_path).unwrap(), original);

        assert!(unpatch_server_js_file(&server_js).expect("unpatch"));
        assert!(!unpatch_server_js_file(&server_js).expect("idempotent unpatch"));
        assert_eq!(std::fs::read_to_string(&server_js).unwrap(), original);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn candidate_discovery_finds_existing_files_and_deduplicates() {
        let dir = std::env::temp_dir().join(format!(
            "floatplay_stremio_discovery_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let lad = dir.join("LocalAppData");
        let stremio_dir = lad.join("Programs").join("LNV").join("Stremio-4");
        std::fs::create_dir_all(&stremio_dir).unwrap();
        let server_js = stremio_dir.join("server.js");
        std::fs::write(&server_js, "// stub").unwrap();

        let mut candidates =
            candidate_server_js_paths_from_env(Some(&lad), None, None, None, None, "windows");
        // Push duplicate path to verify deduplication.
        candidates.push(server_js.clone());
        let found = discover_stremio_server_js_paths_in(&candidates);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0], server_js);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn executable_candidates_and_discovery_cover_windows_macos_and_linux() {
        let dir = std::env::temp_dir().join(format!(
            "floatplay_stremio_exe_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let lad = dir.join("LocalAppData");
        let pf = dir.join("ProgramFiles");
        let pf86 = dir.join("ProgramFilesX86");
        let home = dir.join("Home");

        let win_cands = candidate_stremio_executable_paths_from_env(
            Some(&lad),
            None,
            Some(&pf),
            Some(&pf86),
            Some(&home),
            "windows",
        );
        let v5_exe = lad
            .join("Programs")
            .join("Stremio")
            .join("stremio-shell-ng.exe");
        let v4_exe = lad
            .join("Programs")
            .join("LNV")
            .join("Stremio-4")
            .join("stremio.exe");
        let v5_pos = win_cands.iter().position(|p| p == &v5_exe).unwrap();
        let v4_pos = win_cands.iter().position(|p| p == &v4_exe).unwrap();
        assert!(
            v5_pos < v4_pos,
            "v5 stremio-shell-ng.exe must take priority"
        );

        // Windows v4 found when v5 is absent; v5 wins once both exist.
        std::fs::create_dir_all(v4_exe.parent().unwrap()).unwrap();
        std::fs::write(&v4_exe, "stub").unwrap();
        assert_eq!(
            discover_stremio_executable_in(&win_cands, "windows"),
            Some(v4_exe.clone())
        );

        std::fs::create_dir_all(v5_exe.parent().unwrap()).unwrap();
        std::fs::write(&v5_exe, "stub").unwrap();
        assert_eq!(
            discover_stremio_executable_in(&win_cands, "windows"),
            Some(v5_exe)
        );

        // macOS candidates and .app directory matching.
        let mac_cands = candidate_stremio_executable_paths_from_env(
            None,
            None,
            None,
            None,
            Some(&home),
            "macos",
        );
        assert!(mac_cands.contains(&PathBuf::from("/Applications/Stremio.app")));
        assert!(mac_cands.contains(&home.join("Applications/Stremio.app")));
        assert!(mac_cands.contains(&home.join("Applications/StremioService.app")));
        let mac_app = dir.join("Stremio.app");
        let mac_file_stub = dir.join("StremioService.app");
        std::fs::create_dir_all(&mac_app).unwrap();
        std::fs::write(&mac_file_stub, "not a bundle dir").unwrap();
        assert_eq!(
            discover_stremio_executable_in(&[mac_file_stub, mac_app.clone()], "macos"),
            Some(mac_app)
        );

        // Linux candidates and regular-file matching.
        let linux_cands = candidate_stremio_executable_paths_from_env(
            None,
            None,
            None,
            None,
            Some(&home),
            "linux",
        );
        assert!(linux_cands.contains(&PathBuf::from("/opt/stremio/stremio")));
        assert!(linux_cands.contains(&PathBuf::from("/usr/bin/stremio")));
        assert!(linux_cands.contains(&PathBuf::from("/usr/local/bin/stremio")));
        assert!(linux_cands.contains(&PathBuf::from("/usr/bin/stremio-service")));
        assert!(linux_cands.contains(&home.join(".local/bin/stremio")));
        let linux_dir_stub = dir.join("stremio-dir");
        let linux_bin = dir.join("stremio");
        std::fs::create_dir_all(&linux_dir_stub).unwrap();
        std::fs::write(&linux_bin, "#!/bin/sh\n").unwrap();
        assert_eq!(
            discover_stremio_executable_in(&[linux_dir_stub, linux_bin.clone()], "linux"),
            Some(linux_bin)
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
