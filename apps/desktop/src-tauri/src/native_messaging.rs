use std::io::{self, Read, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
#[cfg(not(target_os = "windows"))]
use std::process::{Command, Stdio};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tracing::warn;

pub const NATIVE_HOST_NAME: &str = "com.floatplay.host";
pub const FIREFOX_EXTENSION_ID: &str = "floatplay@floatplay.app";
pub const MAX_NATIVE_MESSAGE_BYTES: usize = 1024 * 1024;
pub const WAKE_CLI_FLAG: &str = "--wake";
pub const NATIVE_HOST_CLI_FLAG: &str = "--native-host";
pub const FIREFOX_MANIFEST_FILENAME: &str = "com.floatplay.host.firefox.json";
pub const CHROME_MANIFEST_FILENAME: &str = "com.floatplay.host.chrome.json";

const LOOPBACK_PROBE_TIMEOUT_MS: u64 = 80;

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum NativeHostRequest {
    Ping,
    Wake,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct NativeHostResponse {
    pub ok: bool,
    pub version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub running: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub already_running: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub launched: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Returns `true` when argv indicates the binary was launched as a browser Native Messaging host.
pub fn is_native_host_invocation(args: &[String]) -> bool {
    args.iter().skip(1).any(|arg| {
        let trimmed = arg.trim();
        if trimmed == NATIVE_HOST_CLI_FLAG || trimmed == FIREFOX_EXTENSION_ID {
            return true;
        }
        if trimmed
            .to_ascii_lowercase()
            .starts_with("chrome-extension://")
        {
            return true;
        }
        Path::new(trimmed)
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|name| {
                let lower = name.to_ascii_lowercase();
                lower == "com.floatplay.host.json"
                    || lower == FIREFOX_MANIFEST_FILENAME
                    || lower == CHROME_MANIFEST_FILENAME
            })
    })
}

/// Reads a single browser Native Messaging frame (`u32` native-endian byte length + UTF-8 JSON).
/// Returns `Ok(None)` on clean EOF before the length header.
pub fn read_native_message<R: Read>(reader: &mut R) -> io::Result<Option<Vec<u8>>> {
    let mut len_bytes = [0u8; 4];
    let mut read_so_far = 0;
    while read_so_far < 4 {
        let n = reader.read(&mut len_bytes[read_so_far..])?;
        if n == 0 {
            if read_so_far == 0 {
                return Ok(None);
            }
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "truncated native messaging length header",
            ));
        }
        read_so_far += n;
    }

    let len = u32::from_ne_bytes(len_bytes) as usize;
    if len == 0 || len > MAX_NATIVE_MESSAGE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("invalid native messaging payload length: {len}"),
        ));
    }

    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf)?;
    Ok(Some(buf))
}

/// Writes a single browser Native Messaging frame (`u32` native-endian byte length + UTF-8 JSON).
pub fn write_native_message<W: Write>(writer: &mut W, payload: &[u8]) -> io::Result<()> {
    if payload.len() > MAX_NATIVE_MESSAGE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("native messaging payload too large: {}", payload.len()),
        ));
    }
    let len = payload.len() as u32;
    writer.write_all(&len.to_ne_bytes())?;
    writer.write_all(payload)?;
    writer.flush()
}

/// Handles one decoded JSON request from the browser Native Messaging client.
pub fn handle_native_request<FCheck, FSpawn>(
    raw_json: &[u8],
    is_running: FCheck,
    spawn_wake: FSpawn,
) -> NativeHostResponse
where
    FCheck: FnOnce() -> bool,
    FSpawn: FnOnce() -> Result<(), String>,
{
    let version = env!("CARGO_PKG_VERSION").to_string();
    let req: NativeHostRequest = match serde_json::from_slice(raw_json) {
        Ok(r) => r,
        Err(err) => {
            return NativeHostResponse {
                ok: false,
                version,
                running: None,
                already_running: None,
                launched: None,
                error: Some(format!("invalid native host request: {err}")),
            };
        }
    };

    match req {
        NativeHostRequest::Ping => {
            let running = is_running();
            NativeHostResponse {
                ok: true,
                version,
                running: Some(running),
                already_running: None,
                launched: None,
                error: None,
            }
        }
        NativeHostRequest::Wake => {
            if is_running() {
                return NativeHostResponse {
                    ok: true,
                    version,
                    running: Some(true),
                    already_running: Some(true),
                    launched: Some(false),
                    error: None,
                };
            }
            match spawn_wake() {
                Ok(()) => NativeHostResponse {
                    ok: true,
                    version,
                    running: None,
                    already_running: Some(false),
                    launched: Some(true),
                    error: None,
                },
                Err(err) => NativeHostResponse {
                    ok: false,
                    version,
                    running: None,
                    already_running: None,
                    launched: Some(false),
                    error: Some(err),
                },
            }
        }
    }
}

/// Returns `true` if FloatPlay's loopback RPC TCP port accepts a connection promptly.
pub fn is_local_rpc_listening(port: u16) -> bool {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(LOOPBACK_PROBE_TIMEOUT_MS))
        .is_ok()
}

fn normalize_exe_path(path: &Path) -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        let raw = path.to_string_lossy();
        if let Some(stripped) = raw.strip_prefix(r"\\?\") {
            return PathBuf::from(stripped);
        }
    }
    path.to_path_buf()
}

fn resolved_current_exe() -> Result<PathBuf, String> {
    std::env::current_exe()
        .map(|p| normalize_exe_path(&p))
        .map_err(|err| format!("failed to resolve current executable: {err}"))
}

#[cfg(target_os = "windows")]
fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(target_os = "windows")]
fn build_windows_wake_cmdline(exe: &Path, arg: &str) -> String {
    format!("\"{}\" {}", exe.to_string_lossy(), arg)
}

#[cfg(target_os = "windows")]
fn spawn_detached_windows_with_arg(exe_path: &Path, arg: &str) -> Result<(), String> {
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        CreateProcessW, CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP, DETACHED_PROCESS,
        PROCESS_CREATION_FLAGS, PROCESS_INFORMATION, STARTUPINFOW,
    };

    let exe_clean = normalize_exe_path(exe_path);
    let exe_str = exe_clean.to_string_lossy();
    let app_w = to_wide_null(&exe_str);
    let cmdline = build_windows_wake_cmdline(&exe_clean, arg);
    let cwd_w = exe_clean
        .parent()
        .map(|p| to_wide_null(&p.to_string_lossy()));
    let cwd_pcwstr = cwd_w
        .as_ref()
        .map(|buf| PCWSTR(buf.as_ptr()))
        .unwrap_or_else(PCWSTR::null);

    let try_create = |flags: PROCESS_CREATION_FLAGS| -> windows::core::Result<()> {
        let mut cmd_w = to_wide_null(&cmdline);
        let si = STARTUPINFOW {
            cb: std::mem::size_of::<STARTUPINFOW>() as u32,
            ..Default::default()
        };
        let mut pi = PROCESS_INFORMATION::default();

        unsafe {
            CreateProcessW(
                PCWSTR(app_w.as_ptr()),
                PWSTR(cmd_w.as_mut_ptr()),
                None,
                None,
                false, // bInheritHandles = FALSE: never inherit Firefox's native messaging stdio pipes
                flags,
                None,
                cwd_pcwstr,
                &si,
                &mut pi,
            )?;
            let _ = CloseHandle(pi.hThread);
            let _ = CloseHandle(pi.hProcess);
        }
        Ok(())
    };

    try_create(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB)
        .or_else(|_| try_create(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP))
        .map_err(|err| format!("failed to spawn FloatPlay wake process: {err}"))
}

/// Spawns `exe_path --wake` fully detached without inheriting parent pipes so it never holds browser pipes open.
pub fn spawn_detached_wake(exe_path: &Path) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        spawn_detached_windows_with_arg(exe_path, WAKE_CLI_FLAG)
    }

    #[cfg(not(target_os = "windows"))]
    {
        let exe_clean = normalize_exe_path(exe_path);
        Command::new(&exe_clean)
            .arg(WAKE_CLI_FLAG)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map(|_| ())
            .map_err(|err| format!("failed to spawn FloatPlay wake process: {err}"))
    }
}

/// Executes a single Native Messaging request/response cycle on raw `stdin`/`stdout`.
/// Never writes diagnostic text to `stdout`.
pub fn run_native_host() -> i32 {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = stdin.lock();
    let mut writer = stdout.lock();

    let raw_req = match read_native_message(&mut reader) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return 0,
        Err(err) => {
            let resp = NativeHostResponse {
                ok: false,
                version: env!("CARGO_PKG_VERSION").to_string(),
                running: None,
                already_running: None,
                launched: None,
                error: Some(format!("failed to read native host message: {err}")),
            };
            if let Ok(json) = serde_json::to_vec(&resp) {
                let _ = write_native_message(&mut writer, &json);
            }
            return 1;
        }
    };

    let response = handle_native_request(
        &raw_req,
        || is_local_rpc_listening(local_rpc::FLOATPLAY_RPC_PORT),
        || {
            let exe = resolved_current_exe()?;
            spawn_detached_wake(&exe)
        },
    );

    let json = match serde_json::to_vec(&response) {
        Ok(bytes) => bytes,
        Err(_) => return 1,
    };
    if write_native_message(&mut writer, &json).is_err() {
        return 1;
    }
    drop(writer);
    drop(reader);
    0
}

#[derive(Serialize)]
struct FirefoxNativeHostManifest<'a> {
    name: &'a str,
    description: &'a str,
    path: String,
    #[serde(rename = "type")]
    host_type: &'a str,
    allowed_extensions: &'a [&'a str],
}

#[derive(Serialize)]
struct ChromeNativeHostManifest<'a> {
    name: &'a str,
    description: &'a str,
    path: String,
    #[serde(rename = "type")]
    host_type: &'a str,
    allowed_origins: &'a [String],
}

/// Builds the Firefox Native Messaging host manifest JSON (`allowed_extensions`).
pub fn build_firefox_manifest_json(exe_path: &Path, allowed_extensions: &[&str]) -> String {
    let manifest = FirefoxNativeHostManifest {
        name: NATIVE_HOST_NAME,
        description: "FloatPlay Companion native launcher",
        path: normalize_exe_path(exe_path).to_string_lossy().to_string(),
        host_type: "stdio",
        allowed_extensions,
    };
    let mut json = serde_json::to_string_pretty(&manifest).expect("serialize Firefox manifest");
    json.push('\n');
    json
}

/// Builds the Chromium Native Messaging host manifest JSON (`allowed_origins`).
pub fn build_chrome_manifest_json(exe_path: &Path, allowed_origins: &[String]) -> String {
    let manifest = ChromeNativeHostManifest {
        name: NATIVE_HOST_NAME,
        description: "FloatPlay Companion native launcher",
        path: normalize_exe_path(exe_path).to_string_lossy().to_string(),
        host_type: "stdio",
        allowed_origins,
    };
    let mut json = serde_json::to_string_pretty(&manifest).expect("serialize Chrome manifest");
    json.push('\n');
    json
}

/// Writes `content` to `path` only if the file does not exist or its bytes differ.
/// Returns `Ok(true)` when a write occurred.
pub fn write_file_if_changed(path: &Path, content: &str) -> io::Result<bool> {
    if let Ok(existing) = std::fs::read_to_string(path) {
        if existing == content {
            return Ok(false);
        }
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, content)?;
    Ok(true)
}

#[cfg(target_os = "windows")]
mod win_registry {
    use std::path::Path;

    use windows::core::PCWSTR;
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyW, RegGetValueW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, REG_SZ,
        RRF_RT_REG_SZ,
    };

    use super::to_wide_null;

    pub const FIREFOX_NATIVE_HOST_SUBKEY: &str =
        r"Software\Mozilla\NativeMessagingHosts\com.floatplay.host";
    pub const CHROME_NATIVE_HOST_SUBKEY: &str =
        r"Software\Google\Chrome\NativeMessagingHosts\com.floatplay.host";

    fn read_default_reg_sz(subkey: &str) -> Option<String> {
        let subkey_w = to_wide_null(subkey);
        let mut buf = [0u16; 1024];
        let mut byte_len = (buf.len() * std::mem::size_of::<u16>()) as u32;
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                PCWSTR(subkey_w.as_ptr()),
                PCWSTR::null(),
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

    pub fn ensure_default_reg_sz(subkey: &str, value_path: &Path) -> Result<bool, String> {
        let desired = value_path.to_string_lossy().to_string();
        if read_default_reg_sz(subkey).as_deref() == Some(desired.as_str()) {
            return Ok(false);
        }

        let subkey_w = to_wide_null(subkey);
        let value_w = to_wide_null(&desired);
        let byte_slice = unsafe {
            std::slice::from_raw_parts(
                value_w.as_ptr().cast::<u8>(),
                value_w.len() * std::mem::size_of::<u16>(),
            )
        };

        let mut hkey = HKEY::default();
        let create_status =
            unsafe { RegCreateKeyW(HKEY_CURRENT_USER, PCWSTR(subkey_w.as_ptr()), &mut hkey) };
        if create_status != ERROR_SUCCESS {
            return Err(format!(
                "RegCreateKeyW({subkey}) failed: {:?}",
                create_status
            ));
        }

        let set_status =
            unsafe { RegSetValueExW(hkey, PCWSTR::null(), 0, REG_SZ, Some(byte_slice)) };
        unsafe {
            let _ = RegCloseKey(hkey);
        }
        if set_status != ERROR_SUCCESS {
            return Err(format!("RegSetValueExW({subkey}) failed: {:?}", set_status));
        }
        Ok(true)
    }
}

/// Registers the Chromium Native Messaging host manifest when non-empty extension origins exist.
#[allow(dead_code)]
pub fn register_chrome_native_host_for_origins(
    app_data_dir: &Path,
    exe_path: &Path,
    allowed_origins: &[String],
) -> Result<(), String> {
    if allowed_origins.is_empty() {
        return Ok(());
    }
    let manifest_json = build_chrome_manifest_json(exe_path, allowed_origins);

    #[cfg(target_os = "windows")]
    {
        let manifest_path = app_data_dir
            .join("native-messaging")
            .join(CHROME_MANIFEST_FILENAME);
        write_file_if_changed(&manifest_path, &manifest_json)
            .map_err(|err| format!("failed to write Chrome native host manifest: {err}"))?;
        win_registry::ensure_default_reg_sz(
            win_registry::CHROME_NATIVE_HOST_SUBKEY,
            &manifest_path,
        )?;
        Ok(())
    }

    #[cfg(target_os = "macos")]
    {
        let _ = app_data_dir;
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or_else(|| "HOME is not set".to_string())?;
        let manifest_path = home
            .join("Library/Application Support/Google/Chrome/NativeMessagingHosts")
            .join(format!("{NATIVE_HOST_NAME}.json"));
        write_file_if_changed(&manifest_path, &manifest_json)
            .map(|_| ())
            .map_err(|err| format!("failed to write Chrome native host manifest: {err}"))
    }

    #[cfg(target_os = "linux")]
    {
        let _ = app_data_dir;
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or_else(|| "HOME is not set".to_string())?;
        let manifest_path = home
            .join(".config/google-chrome/NativeMessagingHosts")
            .join(format!("{NATIVE_HOST_NAME}.json"));
        write_file_if_changed(&manifest_path, &manifest_json)
            .map(|_| ())
            .map_err(|err| format!("failed to write Chrome native host manifest: {err}"))
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    {
        let _ = (app_data_dir, manifest_json);
        Ok(())
    }
}

/// Ensures the Firefox Native Messaging host manifest (and HKCU registry key on Windows)
/// points to the currently running FloatPlay executable. Only writes when missing or changed.
pub fn ensure_startup_native_host_registered(app_data_dir: &Path) {
    let exe_path = match resolved_current_exe() {
        Ok(p) => p,
        Err(err) => {
            warn!(error = %err, "failed to resolve executable for native messaging registration");
            return;
        }
    };
    let manifest_json = build_firefox_manifest_json(&exe_path, &[FIREFOX_EXTENSION_ID]);

    #[cfg(target_os = "windows")]
    {
        let manifest_path = app_data_dir
            .join("native-messaging")
            .join(FIREFOX_MANIFEST_FILENAME);
        if let Err(err) = write_file_if_changed(&manifest_path, &manifest_json) {
            warn!(error = %err, path = %manifest_path.display(), "failed to write Firefox native host manifest");
            return;
        }
        if let Err(err) = win_registry::ensure_default_reg_sz(
            win_registry::FIREFOX_NATIVE_HOST_SUBKEY,
            &manifest_path,
        ) {
            warn!(error = %err, "failed to register Firefox native host in HKCU");
        }
    }

    #[cfg(target_os = "macos")]
    {
        let _ = app_data_dir;
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            let manifest_path = home
                .join("Library/Application Support/Mozilla/NativeMessagingHosts")
                .join(format!("{NATIVE_HOST_NAME}.json"));
            if let Err(err) = write_file_if_changed(&manifest_path, &manifest_json) {
                warn!(error = %err, path = %manifest_path.display(), "failed to write Firefox native host manifest");
            }
        }
    }

    #[cfg(target_os = "linux")]
    {
        let _ = app_data_dir;
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            let manifest_path = home
                .join(".mozilla/native-messaging-hosts")
                .join(format!("{NATIVE_HOST_NAME}.json"));
            if let Err(err) = write_file_if_changed(&manifest_path, &manifest_json) {
                warn!(error = %err, path = %manifest_path.display(), "failed to write Firefox native host manifest");
            }
        }
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    {
        let _ = (app_data_dir, manifest_json);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn detects_native_host_invocations_and_ignores_normal_args() {
        assert!(is_native_host_invocation(&[
            "floatplay-desktop.exe".to_string(),
            "--native-host".to_string(),
        ]));
        assert!(is_native_host_invocation(&[
            "floatplay-desktop.exe".to_string(),
            r"C:\Users\Rick\AppData\Roaming\app.floatplay.desktop\native-messaging\com.floatplay.host.firefox.json".to_string(),
            "floatplay@floatplay.app".to_string(),
        ]));
        assert!(is_native_host_invocation(&[
            "floatplay-desktop.exe".to_string(),
            "chrome-extension://abcdefghijklmnop/".to_string(),
        ]));
        assert!(is_native_host_invocation(&[
            "floatplay-desktop.exe".to_string(),
            "/home/user/.mozilla/native-messaging-hosts/com.floatplay.host.json".to_string(),
        ]));
        assert!(!is_native_host_invocation(&[
            "floatplay-desktop.exe".to_string(),
        ]));
        assert!(!is_native_host_invocation(&[
            "floatplay-desktop.exe".to_string(),
            "--wake".to_string(),
        ]));
        assert!(!is_native_host_invocation(&[
            "floatplay-desktop.exe".to_string(),
            "floatplay://play?url=https%3A%2F%2Fexample.com%2Fv.mp4".to_string(),
        ]));
    }

    #[test]
    fn round_trips_length_prefixed_frames_and_rejects_invalid_lengths() {
        let payload = br#"{"type":"ping"}"#;
        let mut wire = Vec::new();
        write_native_message(&mut wire, payload).unwrap();
        assert_eq!(&wire[..4], &(payload.len() as u32).to_ne_bytes());

        let mut reader = Cursor::new(wire);
        assert_eq!(
            read_native_message(&mut reader).unwrap(),
            Some(payload.to_vec())
        );
        assert_eq!(read_native_message(&mut reader).unwrap(), None);

        // Zero-length frame rejected.
        let mut zero = Cursor::new(0u32.to_ne_bytes().to_vec());
        assert!(read_native_message(&mut zero).is_err());

        // Oversized frame rejected.
        let mut huge = Cursor::new(
            ((MAX_NATIVE_MESSAGE_BYTES as u32) + 1)
                .to_ne_bytes()
                .to_vec(),
        );
        assert!(read_native_message(&mut huge).is_err());

        // Truncated header rejected.
        let mut trunc = Cursor::new(vec![1u8, 2u8]);
        assert!(read_native_message(&mut trunc).is_err());
    }

    #[test]
    fn handles_ping_wake_running_wake_closed_spawn_error_and_invalid_json() {
        let ping_running = handle_native_request(
            br#"{"type":"ping"}"#,
            || true,
            || {
                panic!("ping must not spawn");
            },
        );
        assert!(ping_running.ok);
        assert_eq!(ping_running.running, Some(true));

        let ping_stopped = handle_native_request(
            br#"{"type":"ping"}"#,
            || false,
            || {
                panic!("ping must not spawn");
            },
        );
        assert!(ping_stopped.ok);
        assert_eq!(ping_stopped.running, Some(false));

        let mut spawn_count = 0;
        let wake_running = handle_native_request(
            br#"{"type":"wake"}"#,
            || true,
            || {
                spawn_count += 1;
                Ok(())
            },
        );
        assert!(wake_running.ok);
        assert_eq!(wake_running.already_running, Some(true));
        assert_eq!(wake_running.launched, Some(false));
        assert_eq!(spawn_count, 0);

        let wake_launched = handle_native_request(
            br#"{"type":"wake"}"#,
            || false,
            || {
                spawn_count += 1;
                Ok(())
            },
        );
        assert!(wake_launched.ok);
        assert_eq!(wake_launched.already_running, Some(false));
        assert_eq!(wake_launched.launched, Some(true));
        assert_eq!(spawn_count, 1);

        let wake_err = handle_native_request(
            br#"{"type":"wake"}"#,
            || false,
            || Err("access denied".to_string()),
        );
        assert!(!wake_err.ok);
        assert_eq!(wake_err.launched, Some(false));
        assert_eq!(wake_err.error.as_deref(), Some("access denied"));

        let bad_json = handle_native_request(br#"{"type":"unknown"}"#, || false, || Ok(()));
        assert!(!bad_json.ok);
        assert!(bad_json.error.is_some());
    }

    #[test]
    fn builds_firefox_and_chrome_manifests_and_writes_only_when_changed() {
        let exe = Path::new(r"C:\Program Files\FloatPlay\floatplay-desktop.exe");
        let ff: serde_json::Value =
            serde_json::from_str(&build_firefox_manifest_json(exe, &[FIREFOX_EXTENSION_ID]))
                .unwrap();
        assert_eq!(ff["name"], NATIVE_HOST_NAME);
        assert_eq!(ff["type"], "stdio");
        assert_eq!(
            ff["allowed_extensions"],
            serde_json::json!(["floatplay@floatplay.app"])
        );
        assert_eq!(ff["path"], exe.to_string_lossy().to_string());

        let origins = vec!["chrome-extension://abcdefghijklmnop/".to_string()];
        let cr: serde_json::Value =
            serde_json::from_str(&build_chrome_manifest_json(exe, &origins)).unwrap();
        assert_eq!(cr["name"], NATIVE_HOST_NAME);
        assert_eq!(cr["type"], "stdio");
        assert_eq!(cr["allowed_origins"], serde_json::json!(origins));

        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp =
            std::env::temp_dir().join(format!("floatplay-nm-test-{}-{nonce}", std::process::id(),));
        let manifest_path = tmp.join("nested").join(FIREFOX_MANIFEST_FILENAME);
        let content = build_firefox_manifest_json(exe, &[FIREFOX_EXTENSION_ID]);
        assert!(write_file_if_changed(&manifest_path, &content).unwrap());
        assert!(!write_file_if_changed(&manifest_path, &content).unwrap());
        assert_eq!(std::fs::read_to_string(&manifest_path).unwrap(), content);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn builds_windows_wake_cmdline_and_spawns_detached_without_inheriting_handles() {
        let exe = Path::new(r"C:\Program Files\FloatPlay\floatplay-desktop.exe");
        assert_eq!(
            build_windows_wake_cmdline(exe, WAKE_CLI_FLAG),
            r#""C:\Program Files\FloatPlay\floatplay-desktop.exe" --wake"#
        );
        let self_exe = std::env::current_exe().unwrap();
        assert!(spawn_detached_windows_with_arg(&self_exe, "--list").is_ok());
    }
}
