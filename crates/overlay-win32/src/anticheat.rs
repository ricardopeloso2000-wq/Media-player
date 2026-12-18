//! Opt-in anti-cheat detection and process/service safety guard.
//!
//! FloatPlay **never** auto-injects into any process. Before an explicitly
//! requested game-hook attachment proceeds, [`evaluate_process_safety`] checks
//! the target executable, loaded modules, active Windows services/drivers, and
//! user-configured exclusion names against the hard-blocked anti-cheat list.

use serde::{Deserialize, Serialize};

use crate::OverlayError;

/// Hard-blocked Windows services and kernel/user-mode anti-cheat drivers.
pub const ANTI_CHEAT_SERVICE_PATTERNS: &[&str] = &[
    "vgk",
    "vgk.sys",
    "vgc",
    "vgc.exe",
    "EasyAntiCheat*",
    "BEService*",
    "BEDaisy*",
    "Randgrid*",
    "EAAntiCheat*",
    "faceit*",
];

/// Hard-blocked executable and loaded module patterns for anti-cheat suites.
pub const ANTI_CHEAT_MODULE_PATTERNS: &[&str] = &[
    "vgk",
    "vgk.sys",
    "vgc",
    "vgc.exe",
    "EasyAntiCheat*",
    "BEService*",
    "BEDaisy*",
    "Randgrid*",
    "EAAntiCheat*",
    "faceit*",
];

/// Snapshot of a candidate process for anti-cheat safety evaluation.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProcessSnapshot {
    pub pid: u32,
    pub exe_name: String,
    pub exe_path: Option<String>,
    pub window_title: String,
    pub loaded_modules: Vec<String>,
}

/// Snapshot of an OS service or driver entry.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceStatus {
    pub name: String,
    pub display_name: String,
    pub active: bool,
    pub pid: Option<u32>,
}

/// Classification of an anti-cheat or exclusion match.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FindingKind {
    ProcessExe,
    LoadedModule,
    ActiveService,
    UserExclusion,
}

/// Individual matched anti-cheat signature or user exclusion.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AntiCheatFinding {
    pub kind: FindingKind,
    pub matched_name: String,
    pub rule: String,
}

/// Aggregate result of evaluating process + service safety.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SafetyReport {
    pub safe: bool,
    pub blocked_by_anti_cheat: bool,
    pub reason: Option<String>,
    pub findings: Vec<AntiCheatFinding>,
}

fn normalize_basename(raw: &str) -> String {
    let trimmed = raw.trim();
    let base = trimmed.rsplit(['\\', '/']).next().unwrap_or(trimmed);
    base.to_ascii_lowercase()
}

fn strip_binary_ext(lower_name: &str) -> &str {
    for ext in [".exe", ".sys", ".dll"] {
        if let Some(stem) = lower_name.strip_suffix(ext) {
            return stem;
        }
    }
    lower_name
}

/// Case-insensitive matcher supporting exact/stem matches and leading/trailing `*` wildcards.
pub fn matches_pattern(candidate: &str, pattern: &str) -> bool {
    let norm_cand = normalize_basename(candidate);
    let norm_pat = normalize_basename(pattern);
    if norm_cand.is_empty() || norm_pat.is_empty() {
        return false;
    }

    if let Some(prefix) = norm_pat.strip_suffix('*') {
        if let Some(inner) = prefix.strip_prefix('*') {
            return !inner.is_empty() && norm_cand.contains(inner);
        }
        return !prefix.is_empty() && norm_cand.starts_with(prefix);
    }

    if let Some(suffix) = norm_pat.strip_prefix('*') {
        return !suffix.is_empty() && norm_cand.ends_with(suffix);
    }

    norm_cand == norm_pat || strip_binary_ext(&norm_cand) == strip_binary_ext(&norm_pat)
}

fn find_matching_rule<'a>(candidate: &str, patterns: &'a [&'a str]) -> Option<&'a str> {
    patterns
        .iter()
        .copied()
        .find(|pat| matches_pattern(candidate, pat))
}

fn find_matching_exclusion<'a>(candidate: &str, exclusions: &'a [String]) -> Option<&'a str> {
    exclusions
        .iter()
        .map(String::as_str)
        .find(|pat| matches_pattern(candidate, pat))
}

/// Evaluates whether attaching a graphics hook to `process` is safe given
/// currently active OS services/drivers and user-configured exclusions.
///
/// This function is pure and performs no process injection or Win32 mutation.
pub fn evaluate_process_safety(
    process: &ProcessSnapshot,
    active_services: &[ServiceStatus],
    user_exclusions: &[String],
) -> SafetyReport {
    let mut findings = Vec::new();

    if let Some(rule) = find_matching_rule(&process.exe_name, ANTI_CHEAT_MODULE_PATTERNS) {
        findings.push(AntiCheatFinding {
            kind: FindingKind::ProcessExe,
            matched_name: process.exe_name.clone(),
            rule: rule.to_string(),
        });
    } else if let Some(rule) = find_matching_exclusion(&process.exe_name, user_exclusions) {
        findings.push(AntiCheatFinding {
            kind: FindingKind::UserExclusion,
            matched_name: process.exe_name.clone(),
            rule: rule.to_string(),
        });
    }

    if let Some(path) = process.exe_path.as_deref() {
        let base = normalize_basename(path);
        if !base.is_empty() && base != normalize_basename(&process.exe_name) {
            if let Some(rule) = find_matching_rule(&base, ANTI_CHEAT_MODULE_PATTERNS) {
                findings.push(AntiCheatFinding {
                    kind: FindingKind::ProcessExe,
                    matched_name: path.to_string(),
                    rule: rule.to_string(),
                });
            } else if let Some(rule) = find_matching_exclusion(&base, user_exclusions) {
                findings.push(AntiCheatFinding {
                    kind: FindingKind::UserExclusion,
                    matched_name: path.to_string(),
                    rule: rule.to_string(),
                });
            }
        }
    }

    for module in &process.loaded_modules {
        if let Some(rule) = find_matching_rule(module, ANTI_CHEAT_MODULE_PATTERNS) {
            findings.push(AntiCheatFinding {
                kind: FindingKind::LoadedModule,
                matched_name: module.clone(),
                rule: rule.to_string(),
            });
        } else if let Some(rule) = find_matching_exclusion(module, user_exclusions) {
            findings.push(AntiCheatFinding {
                kind: FindingKind::UserExclusion,
                matched_name: module.clone(),
                rule: rule.to_string(),
            });
        }
    }

    for service in active_services {
        if !service.active {
            continue;
        }
        if let Some(rule) = find_matching_rule(&service.name, ANTI_CHEAT_SERVICE_PATTERNS) {
            findings.push(AntiCheatFinding {
                kind: FindingKind::ActiveService,
                matched_name: service.name.clone(),
                rule: rule.to_string(),
            });
        } else if let Some(rule) = find_matching_exclusion(&service.name, user_exclusions) {
            findings.push(AntiCheatFinding {
                kind: FindingKind::UserExclusion,
                matched_name: service.name.clone(),
                rule: rule.to_string(),
            });
        }
    }

    let blocked = !findings.is_empty();
    let reason = findings.first().map(|f| {
        format!(
            "Blocked by anti-cheat / safety guard ({:?}: '{}' matched '{}')",
            f.kind, f.matched_name, f.rule
        )
    });

    SafetyReport {
        safe: !blocked,
        blocked_by_anti_cheat: blocked,
        reason,
        findings,
    }
}

/// Enumerates active Windows Win32 and kernel/file-system driver services.
#[cfg(target_os = "windows")]
pub fn enumerate_active_services() -> Result<Vec<ServiceStatus>, OverlayError> {
    use std::mem::size_of;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::ERROR_MORE_DATA;
    use windows::Win32::System::Services::{
        CloseServiceHandle, EnumServicesStatusExW, OpenSCManagerW, ENUM_SERVICE_STATUS_PROCESSW,
        SC_ENUM_PROCESS_INFO, SC_HANDLE, SC_MANAGER_ENUMERATE_SERVICE, SERVICE_ACTIVE,
        SERVICE_DRIVER, SERVICE_WIN32,
    };

    struct ScmGuard(SC_HANDLE);
    impl Drop for ScmGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseServiceHandle(self.0);
            }
        }
    }

    let scm =
        unsafe { OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_ENUMERATE_SERVICE) }
            .map_err(|err| OverlayError::win32("OpenSCManagerW", err))?;
    let _guard = ScmGuard(scm);

    const INITIAL_CHUNK_BYTES: usize = 64 * 1024;
    const MAX_SINGLE_CHUNK_BYTES: usize = 256 * 1024;
    const MAX_CHUNKS: usize = 1024;

    let service_types = SERVICE_WIN32 | SERVICE_DRIVER;
    let entry_size = size_of::<ENUM_SERVICE_STATUS_PROCESSW>();
    let mut buf = vec![0_u8; INITIAL_CHUNK_BYTES];
    let mut resume_handle = 0_u32;
    let mut out = Vec::new();

    for _ in 0..MAX_CHUNKS {
        let mut bytes_needed = 0_u32;
        let mut services_returned = 0_u32;
        let prev_resume = resume_handle;

        let res = unsafe {
            EnumServicesStatusExW(
                scm,
                SC_ENUM_PROCESS_INFO,
                service_types,
                SERVICE_ACTIVE,
                Some(&mut buf),
                &mut bytes_needed,
                &mut services_returned,
                Some(&mut resume_handle),
                PCWSTR::null(),
            )
        };

        let has_more = match res {
            Ok(()) => false,
            Err(err) if err.code() == ERROR_MORE_DATA.to_hresult() => true,
            Err(err) => return Err(OverlayError::win32("EnumServicesStatusExW", err)),
        };

        let count = (services_returned as usize).min(buf.len() / entry_size);
        out.reserve(count);
        for idx in 0..count {
            let offset = idx * entry_size;
            // Safety: offset + entry_size <= buf.len(); read_unaligned avoids alignment UB.
            // Strings point inside `buf`, so we copy them into owned Strings before reusing `buf`.
            let entry = unsafe {
                std::ptr::read_unaligned(
                    buf.as_ptr()
                        .add(offset)
                        .cast::<ENUM_SERVICE_STATUS_PROCESSW>(),
                )
            };
            let name = unsafe { pwstr_to_string(entry.lpServiceName) };
            let display_name = unsafe { pwstr_to_string(entry.lpDisplayName) };
            let pid = entry.ServiceStatusProcess.dwProcessId;
            out.push(ServiceStatus {
                name,
                display_name,
                active: true,
                pid: if pid == 0 { None } else { Some(pid) },
            });
        }

        if !has_more {
            return Ok(out);
        }

        if count == 0 {
            // Single entry exceeded current buffer (or SCM wants a larger chunk); grow once up to 256 KiB.
            let requested = (bytes_needed as usize).min(MAX_SINGLE_CHUNK_BYTES);
            if requested > buf.len() {
                buf.resize(requested, 0);
            } else if resume_handle == prev_resume {
                return Err(OverlayError::Win32 {
                    operation: "EnumServicesStatusExW",
                    code: ERROR_MORE_DATA.to_hresult().0 as u32,
                    message: "EnumServicesStatusExW returned ERROR_MORE_DATA without advancing"
                        .to_string(),
                });
            }
        }
    }

    Err(OverlayError::Win32 {
        operation: "EnumServicesStatusExW",
        code: ERROR_MORE_DATA.to_hresult().0 as u32,
        message: "EnumServicesStatusExW exceeded maximum pagination iterations".to_string(),
    })
}

#[cfg(target_os = "windows")]
unsafe fn pwstr_to_string(ptr: windows::core::PWSTR) -> String {
    if ptr.0.is_null() {
        return String::new();
    }
    ptr.to_string().unwrap_or_default()
}

/// Non-Windows stub for service enumeration.
#[cfg(not(target_os = "windows"))]
pub fn enumerate_active_services() -> Result<Vec<ServiceStatus>, OverlayError> {
    Err(OverlayError::UnsupportedPlatform(
        "Win32 service enumeration is only available on Windows",
    ))
}

/// Enumerates loaded module base names for a running process PID on Windows.
///
/// If the target process denies `PROCESS_VM_READ` (e.g., elevated/protected),
/// returns an empty list rather than failing, while [`evaluate_pid_safety`]
/// still checks the executable image name and active system services.
#[cfg(target_os = "windows")]
pub fn inspect_process_modules(pid: u32) -> Result<Vec<String>, OverlayError> {
    use std::mem::size_of;
    use windows::Win32::Foundation::{CloseHandle, HANDLE, HMODULE};
    use windows::Win32::System::ProcessStatus::{EnumProcessModules, GetModuleBaseNameW};
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_INFORMATION, PROCESS_VM_READ,
    };

    struct HandleGuard(HANDLE);
    impl Drop for HandleGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }

    if pid == 0 {
        return Ok(Vec::new());
    }

    let handle = match unsafe {
        OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, false, pid)
    } {
        Ok(h) => h,
        Err(err) => {
            tracing::debug!(pid, error = %err, "OpenProcess denied or unavailable for module scan");
            return Ok(Vec::new());
        }
    };
    let _guard = HandleGuard(handle);

    let mut modules = vec![HMODULE::default(); 256];
    let mut cb_needed = 0_u32;
    let buf_bytes = (modules.len() * size_of::<HMODULE>()) as u32;

    if unsafe { EnumProcessModules(handle, modules.as_mut_ptr(), buf_bytes, &mut cb_needed) }
        .is_err()
    {
        return Ok(Vec::new());
    }

    if cb_needed > buf_bytes {
        let needed_len = (cb_needed as usize) / size_of::<HMODULE>();
        modules.resize(needed_len, HMODULE::default());
        let resized_bytes = (modules.len() * size_of::<HMODULE>()) as u32;
        if unsafe {
            EnumProcessModules(handle, modules.as_mut_ptr(), resized_bytes, &mut cb_needed)
        }
        .is_err()
        {
            return Ok(Vec::new());
        }
    }

    let count = ((cb_needed as usize) / size_of::<HMODULE>()).min(modules.len());
    let mut names = Vec::with_capacity(count);
    let mut name_buf = [0_u16; 260];

    for &hmod in &modules[..count] {
        let len = unsafe { GetModuleBaseNameW(handle, hmod, &mut name_buf) };
        if len > 0 {
            names.push(String::from_utf16_lossy(&name_buf[..len as usize]));
        }
    }

    Ok(names)
}

/// Non-Windows stub for process module inspection.
#[cfg(not(target_os = "windows"))]
pub fn inspect_process_modules(_pid: u32) -> Result<Vec<String>, OverlayError> {
    Err(OverlayError::UnsupportedPlatform(
        "Win32 process module inspection is only available on Windows",
    ))
}

/// Queries the full executable image path for a PID using `PROCESS_QUERY_LIMITED_INFORMATION`.
#[cfg(target_os = "windows")]
pub fn query_process_image_path(pid: u32) -> Option<String> {
    use windows::core::PWSTR;
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };

    struct HandleGuard(HANDLE);
    impl Drop for HandleGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }

    if pid == 0 {
        return None;
    }

    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let _guard = HandleGuard(handle);

    let mut buffer = vec![0_u16; 1024];
    let mut size = buffer.len() as u32;
    unsafe {
        QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buffer.as_mut_ptr()),
            &mut size,
        )
    }
    .ok()?;

    Some(String::from_utf16_lossy(&buffer[..size as usize]))
}

/// Evaluates live Windows process + service safety for `pid` before attachment.
#[cfg(target_os = "windows")]
pub fn evaluate_pid_safety(
    pid: u32,
    exe_name: &str,
    window_title: &str,
    user_exclusions: &[String],
) -> Result<SafetyReport, OverlayError> {
    let exe_path = query_process_image_path(pid);
    let resolved_exe_name = if exe_name.trim().is_empty() {
        exe_path
            .as_deref()
            .map(normalize_basename)
            .unwrap_or_default()
    } else {
        exe_name.to_string()
    };

    let loaded_modules = inspect_process_modules(pid)?;
    let active_services = enumerate_active_services()?;

    let snapshot = ProcessSnapshot {
        pid,
        exe_name: resolved_exe_name,
        exe_path,
        window_title: window_title.to_string(),
        loaded_modules,
    };

    Ok(evaluate_process_safety(
        &snapshot,
        &active_services,
        user_exclusions,
    ))
}

/// Non-Windows stub for live PID safety evaluation.
#[cfg(not(target_os = "windows"))]
pub fn evaluate_pid_safety(
    _pid: u32,
    _exe_name: &str,
    _window_title: &str,
    _user_exclusions: &[String],
) -> Result<SafetyReport, OverlayError> {
    Err(OverlayError::UnsupportedPlatform(
        "Win32 live PID safety evaluation is only available on Windows",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn safe_process(exe_name: &str) -> ProcessSnapshot {
        ProcessSnapshot {
            pid: 4242,
            exe_name: exe_name.to_string(),
            exe_path: Some(format!(r"C:\Games\{exe_name}")),
            window_title: "Singleplayer Game".to_string(),
            loaded_modules: vec![
                "ntdll.dll".to_string(),
                "kernel32.dll".to_string(),
                "d3d11.dll".to_string(),
            ],
        }
    }

    #[test]
    fn blocks_all_required_anticheat_services_case_insensitively() {
        let protected_services = [
            "vgk",
            "VGK.SYS",
            "vgc",
            "VGC.EXE",
            "EasyAntiCheat",
            "EasyAntiCheat_EOS",
            "BEService",
            "BEService_x64",
            "BEDaisy",
            "BEDaisy.sys",
            "Randgrid",
            "randgrid.sys",
            "EAAntiCheat.GameService",
            "FACEITService",
        ];

        let proc = safe_process("game.exe");
        for svc_name in protected_services {
            let services = vec![ServiceStatus {
                name: svc_name.to_string(),
                display_name: svc_name.to_string(),
                active: true,
                pid: Some(900),
            }];
            let report = evaluate_process_safety(&proc, &services, &[]);
            assert!(
                report.blocked_by_anti_cheat && !report.safe,
                "expected active service {svc_name} to block"
            );
            assert_eq!(report.findings[0].kind, FindingKind::ActiveService);
        }
    }

    #[test]
    fn inactive_anticheat_service_does_not_false_block() {
        let proc = safe_process("eldenring.exe");
        let services = vec![ServiceStatus {
            name: "EasyAntiCheat_EOS".to_string(),
            display_name: "Easy Anti-Cheat".to_string(),
            active: false,
            pid: None,
        }];
        let report = evaluate_process_safety(&proc, &services, &[]);
        assert!(report.safe);
        assert!(!report.blocked_by_anti_cheat);
        assert!(report.findings.is_empty());
    }

    #[test]
    fn blocks_anticheat_modules_and_exes_case_insensitively() {
        let proc_with_module = ProcessSnapshot {
            pid: 777,
            exe_name: "Launcher.exe".to_string(),
            exe_path: None,
            window_title: "Game".to_string(),
            loaded_modules: vec!["d3d12.dll".to_string(), "EasyAntiCheat_x64.DLL".to_string()],
        };
        let report = evaluate_process_safety(&proc_with_module, &[], &[]);
        assert!(!report.safe);
        assert!(report.blocked_by_anti_cheat);
        assert_eq!(report.findings[0].kind, FindingKind::LoadedModule);

        for exe in [
            "vgc.exe",
            "vgk.sys",
            "BEService.exe",
            "BEDaisy.sys",
            "Randgrid.sys",
            "EAAntiCheat.GameServiceLauncher.exe",
            "faceitclient.exe",
        ] {
            let p = safe_process(exe);
            let r = evaluate_process_safety(&p, &[], &[]);
            assert!(!r.safe, "expected exe {exe} to be blocked");
        }
    }

    #[test]
    fn allows_safe_processes_and_respects_custom_user_exclusions() {
        let safe = safe_process("hl2.exe");
        let clean = evaluate_process_safety(&safe, &[], &[]);
        assert!(clean.safe);
        assert!(!clean.blocked_by_anti_cheat);

        let exclusions = vec!["HL2.EXE".to_string(), "my_guard*".to_string()];
        let excluded_exe = evaluate_process_safety(&safe, &[], &exclusions);
        assert!(!excluded_exe.safe);
        assert!(excluded_exe.blocked_by_anti_cheat);
        assert_eq!(excluded_exe.findings[0].kind, FindingKind::UserExclusion);

        let mut mod_proc = safe_process("other_game.exe");
        mod_proc.loaded_modules.push("my_guard_64.dll".to_string());
        let excluded_mod = evaluate_process_safety(&mod_proc, &[], &exclusions);
        assert!(!excluded_mod.safe);
        assert_eq!(excluded_mod.findings[0].kind, FindingKind::UserExclusion);
    }
}
