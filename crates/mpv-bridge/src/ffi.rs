//! Dynamic `libloading` FFI bindings and library discovery for `libmpv` v2.
//!
//! All `unsafe` ABI calls are isolated inside this module so the rest of
//! `mpv-bridge` operates on safe Rust types and owned event values.

use std::ffi::{CStr, CString};
use std::marker::{PhantomData, PhantomPinned};
use std::os::raw::{c_char, c_double, c_int, c_void};
use std::path::{Path, PathBuf};
use std::ptr::{self, NonNull};
use std::sync::Arc;

use libloading::Library;
use tracing::{debug, warn};

use crate::filters::MpvTargetOs;
use crate::types::EngineError;

/// Opaque `mpv_handle` structure from `mpv/client.h`.
#[repr(C)]
pub struct MpvHandle {
    _data: [u8; 0],
    _marker: PhantomData<(*mut u8, PhantomPinned)>,
}

/// C integer type representing `enum mpv_format`.
pub type MpvFormat = c_int;

pub const MPV_FORMAT_NONE: MpvFormat = 0;
pub const MPV_FORMAT_STRING: MpvFormat = 1;
pub const MPV_FORMAT_OSD_STRING: MpvFormat = 2;
pub const MPV_FORMAT_FLAG: MpvFormat = 3;
pub const MPV_FORMAT_INT64: MpvFormat = 4;
pub const MPV_FORMAT_DOUBLE: MpvFormat = 5;
pub const MPV_FORMAT_NODE: MpvFormat = 6;

/// Event ID constants from `enum mpv_event_id` in `mpv/client.h`.
pub const MPV_EVENT_NONE: c_int = 0;
pub const MPV_EVENT_SHUTDOWN: c_int = 1;
pub const MPV_EVENT_LOG_MESSAGE: c_int = 2;
pub const MPV_EVENT_GET_PROPERTY_REPLY: c_int = 3;
pub const MPV_EVENT_SET_PROPERTY_REPLY: c_int = 4;
pub const MPV_EVENT_COMMAND_REPLY: c_int = 5;
pub const MPV_EVENT_START_FILE: c_int = 6;
pub const MPV_EVENT_END_FILE: c_int = 7;
pub const MPV_EVENT_FILE_LOADED: c_int = 8;
pub const MPV_EVENT_CLIENT_MESSAGE: c_int = 16;
pub const MPV_EVENT_VIDEO_RECONFIG: c_int = 17;
pub const MPV_EVENT_AUDIO_RECONFIG: c_int = 18;
pub const MPV_EVENT_SEEK: c_int = 20;
pub const MPV_EVENT_PLAYBACK_RESTART: c_int = 21;
pub const MPV_EVENT_PROPERTY_CHANGE: c_int = 22;
pub const MPV_EVENT_QUEUE_OVERFLOW: c_int = 24;
pub const MPV_EVENT_HOOK: c_int = 25;

/// End-of-file reason codes from `enum mpv_end_file_reason`.
pub const MPV_END_FILE_REASON_EOF: c_int = 0;
pub const MPV_END_FILE_REASON_STOP: c_int = 2;
pub const MPV_END_FILE_REASON_QUIT: c_int = 3;
pub const MPV_END_FILE_REASON_ERROR: c_int = 4;
pub const MPV_END_FILE_REASON_REDIRECT: c_int = 5;

/// Raw `struct mpv_event` from `mpv/client.h`.
#[repr(C)]
pub struct MpvEvent {
    pub event_id: c_int,
    pub error: c_int,
    pub reply_userdata: u64,
    pub data: *mut c_void,
}

/// Raw `struct mpv_event_property` from `mpv/client.h`.
#[repr(C)]
pub struct MpvEventProperty {
    pub name: *const c_char,
    pub format: MpvFormat,
    pub data: *mut c_void,
}

/// Raw `struct mpv_event_log_message` from `mpv/client.h`.
#[repr(C)]
pub struct MpvEventLogMessage {
    pub prefix: *const c_char,
    pub level: *const c_char,
    pub text: *const c_char,
    pub log_level: c_int,
}

/// Raw `struct mpv_event_end_file` from `mpv/client.h`.
#[repr(C)]
pub struct MpvEventEndFile {
    pub reason: c_int,
    pub error: c_int,
    pub playlist_entry_id: i64,
    pub playlist_insert_id: i64,
    pub playlist_insert_num_entries: c_int,
}

type FnMpvCreate = unsafe extern "C" fn() -> *mut MpvHandle;
type FnMpvInitialize = unsafe extern "C" fn(ctx: *mut MpvHandle) -> c_int;
type FnMpvSetOption = unsafe extern "C" fn(
    ctx: *mut MpvHandle,
    name: *const c_char,
    format: MpvFormat,
    data: *mut c_void,
) -> c_int;
type FnMpvSetOptionString =
    unsafe extern "C" fn(ctx: *mut MpvHandle, name: *const c_char, data: *const c_char) -> c_int;
type FnMpvSetProperty = unsafe extern "C" fn(
    ctx: *mut MpvHandle,
    name: *const c_char,
    format: MpvFormat,
    data: *mut c_void,
) -> c_int;
type FnMpvSetPropertyString =
    unsafe extern "C" fn(ctx: *mut MpvHandle, name: *const c_char, data: *const c_char) -> c_int;
type FnMpvGetProperty = unsafe extern "C" fn(
    ctx: *mut MpvHandle,
    name: *const c_char,
    format: MpvFormat,
    data: *mut c_void,
) -> c_int;
type FnMpvGetPropertyString =
    unsafe extern "C" fn(ctx: *mut MpvHandle, name: *const c_char) -> *mut c_char;
type FnMpvObserveProperty = unsafe extern "C" fn(
    ctx: *mut MpvHandle,
    reply_userdata: u64,
    name: *const c_char,
    format: MpvFormat,
) -> c_int;
type FnMpvCommand = unsafe extern "C" fn(ctx: *mut MpvHandle, args: *mut *const c_char) -> c_int;
type FnMpvCommandAsync = unsafe extern "C" fn(
    ctx: *mut MpvHandle,
    reply_userdata: u64,
    args: *mut *const c_char,
) -> c_int;
type FnMpvWaitEvent = unsafe extern "C" fn(ctx: *mut MpvHandle, timeout: c_double) -> *mut MpvEvent;
type FnMpvWakeup = unsafe extern "C" fn(ctx: *mut MpvHandle);
type FnMpvRequestLogMessages =
    unsafe extern "C" fn(ctx: *mut MpvHandle, min_level: *const c_char) -> c_int;
type FnMpvFree = unsafe extern "C" fn(data: *mut c_void);
type FnMpvTerminateDestroy = unsafe extern "C" fn(ctx: *mut MpvHandle);
type FnMpvErrorString = unsafe extern "C" fn(error: c_int) -> *const c_char;

struct MpvVtable {
    mpv_create: FnMpvCreate,
    mpv_initialize: FnMpvInitialize,
    mpv_set_option: FnMpvSetOption,
    mpv_set_option_string: FnMpvSetOptionString,
    mpv_set_property: FnMpvSetProperty,
    mpv_set_property_string: FnMpvSetPropertyString,
    mpv_get_property: FnMpvGetProperty,
    mpv_get_property_string: FnMpvGetPropertyString,
    mpv_observe_property: FnMpvObserveProperty,
    mpv_command: FnMpvCommand,
    mpv_command_async: FnMpvCommandAsync,
    mpv_wait_event: FnMpvWaitEvent,
    mpv_wakeup: FnMpvWakeup,
    mpv_request_log_messages: FnMpvRequestLogMessages,
    mpv_free: FnMpvFree,
    mpv_terminate_destroy: FnMpvTerminateDestroy,
    mpv_error_string: FnMpvErrorString,
}

/// Safe owned value decoded from an `mpv_event_property`.
#[derive(Debug, Clone, PartialEq)]
pub enum MpvPropertyValue {
    None,
    String(String),
    Flag(bool),
    Int64(i64),
    Double(f64),
}

/// Safe owned snapshot of a single event returned by `mpv_wait_event`.
#[derive(Debug, Clone, PartialEq)]
pub enum RawMpvEvent {
    None,
    Shutdown,
    StartFile,
    FileLoaded,
    EndFile {
        reason: i32,
        error: i32,
    },
    Seek,
    PlaybackRestart,
    VideoReconfig,
    AudioReconfig,
    LogMessage {
        prefix: String,
        level: String,
        text: String,
        log_level: i32,
    },
    PropertyChange {
        userdata: u64,
        name: String,
        value: MpvPropertyValue,
    },
    Other {
        event_id: i32,
        error: i32,
    },
}

/// Dynamically loaded `libmpv` shared library instance and resolved function table.
pub struct MpvLibrary {
    // Keep `_library` alive for the entire lifetime of `vtable` function pointers.
    _library: Library,
    loaded_path: PathBuf,
    vtable: MpvVtable,
}

impl std::fmt::Debug for MpvLibrary {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MpvLibrary")
            .field("loaded_path", &self.loaded_path)
            .finish_non_exhaustive()
    }
}

/// Returns the ordered shared-library filenames to probe for the specified OS.
#[must_use]
pub fn platform_library_filenames_for(target_os: MpvTargetOs) -> &'static [&'static str] {
    match target_os {
        MpvTargetOs::Windows => &["libmpv-2.dll", "mpv-2.dll"],
        MpvTargetOs::MacOs => &["libmpv.2.dylib", "libmpv.dylib"],
        MpvTargetOs::Linux => &["libmpv.so.2", "libmpv.so"],
    }
}

/// Returns the ordered shared-library filenames to probe on the current OS.
#[must_use]
pub fn platform_library_filenames() -> &'static [&'static str] {
    platform_library_filenames_for(MpvTargetOs::current())
}

/// Builds prioritized candidate paths across caller `search_dirs`, executable dir,
/// platform bundle/system library dirs, and `<app_data>/bin` without scanning `PATH`.
#[must_use]
pub fn build_priority_candidates(search_dirs: &[PathBuf]) -> Vec<PathBuf> {
    let exe_path = std::env::current_exe().ok();
    let exe_dir = exe_path.as_deref().and_then(Path::parent);
    let app_bins = platform_app_data_bin_dirs();
    build_priority_candidates_for_platform(search_dirs, MpvTargetOs::current(), exe_dir, &app_bins)
}

/// Platform-parameterized variant of [`build_priority_candidates`] for deterministic tests.
#[must_use]
pub fn build_priority_candidates_for_platform(
    search_dirs: &[PathBuf],
    target_os: MpvTargetOs,
    exe_dir: Option<&Path>,
    app_bin_dirs: &[PathBuf],
) -> Vec<PathBuf> {
    let filenames = platform_library_filenames_for(target_os);
    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut direct_files: Vec<PathBuf> = Vec::new();

    for entry in search_dirs {
        if entry.extension().is_some() && entry.is_file() {
            push_unique(&mut direct_files, entry.clone());
        } else {
            push_unique(&mut dirs, entry.clone());
        }
    }

    if let Some(exe_dir) = exe_dir {
        push_unique(&mut dirs, exe_dir.to_path_buf());
        match target_os {
            MpvTargetOs::Windows => {
                push_unique(&mut dirs, exe_dir.join("resources"));
            }
            MpvTargetOs::MacOs => {
                if let Some(contents_dir) = exe_dir.parent() {
                    push_unique(&mut dirs, contents_dir.join("Frameworks"));
                    push_unique(&mut dirs, contents_dir.join("Resources"));
                }
                push_unique(&mut dirs, exe_dir.join("resources"));
            }
            MpvTargetOs::Linux => {
                if let Some(prefix_dir) = exe_dir.parent() {
                    push_unique(&mut dirs, prefix_dir.join("lib"));
                }
                push_unique(&mut dirs, exe_dir.join("resources"));
            }
        }
    }

    for app_bin in app_bin_dirs {
        push_unique(&mut dirs, app_bin.clone());
    }

    match target_os {
        MpvTargetOs::Windows => {}
        MpvTargetOs::MacOs => {
            push_unique(&mut dirs, PathBuf::from("/opt/homebrew/lib"));
            push_unique(&mut dirs, PathBuf::from("/usr/local/lib"));
        }
        MpvTargetOs::Linux => {
            push_unique(&mut dirs, PathBuf::from("/usr/lib/x86_64-linux-gnu"));
            push_unique(&mut dirs, PathBuf::from("/usr/lib/aarch64-linux-gnu"));
            push_unique(&mut dirs, PathBuf::from("/usr/lib64"));
            push_unique(&mut dirs, PathBuf::from("/usr/lib"));
        }
    }

    let mut candidates = direct_files;
    for dir in dirs {
        for name in filenames {
            push_unique(&mut candidates, dir.join(name));
        }
    }
    candidates
}

fn build_path_fallback_candidates() -> Vec<PathBuf> {
    let filenames = platform_library_filenames();
    let mut candidates = Vec::new();

    if let Some(path_var) = std::env::var_os("PATH") {
        for path_entry in std::env::split_paths(&path_var) {
            if !path_entry.as_os_str().is_empty() {
                for name in filenames {
                    push_unique(&mut candidates, path_entry.join(name));
                }
            }
        }
    }

    // Bare filenames let the OS loader check standard dynamic linker paths as a last resort.
    for name in filenames {
        push_unique(&mut candidates, PathBuf::from(name));
    }

    candidates
}

/// Builds deduplicated candidate paths across caller search dirs, executable dir,
/// `<app_data>/bin`, and `PATH`.
#[must_use]
pub fn build_discovery_candidates(search_dirs: &[PathBuf]) -> Vec<PathBuf> {
    let mut candidates = build_priority_candidates(search_dirs);
    for candidate in build_path_fallback_candidates() {
        push_unique(&mut candidates, candidate);
    }
    candidates
}

fn push_unique(list: &mut Vec<PathBuf>, candidate: PathBuf) {
    if !list.iter().any(|existing| existing == &candidate) {
        list.push(candidate);
    }
}

fn platform_app_data_bin_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();

    #[cfg(target_os = "windows")]
    {
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            dirs.push(PathBuf::from(&local).join("FloatPlay").join("bin"));
            dirs.push(PathBuf::from(local).join("bin"));
        }
        if let Some(roaming) = std::env::var_os("APPDATA") {
            dirs.push(PathBuf::from(&roaming).join("FloatPlay").join("bin"));
            dirs.push(PathBuf::from(roaming).join("bin"));
        }
    }

    #[cfg(target_os = "macos")]
    {
        if let Some(home) = std::env::var_os("HOME") {
            let app_support = PathBuf::from(home)
                .join("Library")
                .join("Application Support");
            dirs.push(app_support.join("FloatPlay").join("bin"));
            dirs.push(app_support.join("bin"));
        }
    }

    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    {
        if let Some(xdg) = std::env::var_os("XDG_DATA_HOME") {
            dirs.push(PathBuf::from(&xdg).join("floatplay").join("bin"));
            dirs.push(PathBuf::from(xdg).join("bin"));
        } else if let Some(home) = std::env::var_os("HOME") {
            let local_share = PathBuf::from(home).join(".local").join("share");
            dirs.push(local_share.join("floatplay").join("bin"));
            dirs.push(local_share.join("bin"));
        }
    }

    dirs
}

unsafe fn load_symbol<T: Copy>(
    library: &Library,
    symbol_cstr: &'static [u8],
    symbol_name: &'static str,
) -> Result<T, EngineError> {
    let sym = library
        .get::<T>(symbol_cstr)
        .map_err(|err| EngineError::MissingSymbol {
            symbol: symbol_name,
            reason: err.to_string(),
        })?;
    Ok(*sym)
}

impl MpvLibrary {
    /// Loads `libmpv` from an explicit filesystem path or dynamic library name.
    pub fn load_from_path(path: impl AsRef<Path>) -> Result<Arc<Self>, EngineError> {
        let path_buf = path.as_ref().to_path_buf();
        // SAFETY: Loading a dynamic library executes OS loader initialization for `libmpv`.
        // Symbol types below match `mpv/client.h` ABI v2 signatures.
        let library =
            unsafe { Library::new(&path_buf) }.map_err(|err| EngineError::LibraryLoadFailed {
                path: path_buf.clone(),
                reason: err.to_string(),
            })?;

        let vtable = unsafe {
            MpvVtable {
                mpv_create: load_symbol(&library, b"mpv_create\0", "mpv_create")?,
                mpv_initialize: load_symbol(&library, b"mpv_initialize\0", "mpv_initialize")?,
                mpv_set_option: load_symbol(&library, b"mpv_set_option\0", "mpv_set_option")?,
                mpv_set_option_string: load_symbol(
                    &library,
                    b"mpv_set_option_string\0",
                    "mpv_set_option_string",
                )?,
                mpv_set_property: load_symbol(&library, b"mpv_set_property\0", "mpv_set_property")?,
                mpv_set_property_string: load_symbol(
                    &library,
                    b"mpv_set_property_string\0",
                    "mpv_set_property_string",
                )?,
                mpv_get_property: load_symbol(&library, b"mpv_get_property\0", "mpv_get_property")?,
                mpv_get_property_string: load_symbol(
                    &library,
                    b"mpv_get_property_string\0",
                    "mpv_get_property_string",
                )?,
                mpv_observe_property: load_symbol(
                    &library,
                    b"mpv_observe_property\0",
                    "mpv_observe_property",
                )?,
                mpv_command: load_symbol(&library, b"mpv_command\0", "mpv_command")?,
                mpv_command_async: load_symbol(
                    &library,
                    b"mpv_command_async\0",
                    "mpv_command_async",
                )?,
                mpv_wait_event: load_symbol(&library, b"mpv_wait_event\0", "mpv_wait_event")?,
                mpv_wakeup: load_symbol(&library, b"mpv_wakeup\0", "mpv_wakeup")?,
                mpv_request_log_messages: load_symbol(
                    &library,
                    b"mpv_request_log_messages\0",
                    "mpv_request_log_messages",
                )?,
                mpv_free: load_symbol(&library, b"mpv_free\0", "mpv_free")?,
                mpv_terminate_destroy: load_symbol(
                    &library,
                    b"mpv_terminate_destroy\0",
                    "mpv_terminate_destroy",
                )?,
                mpv_error_string: load_symbol(&library, b"mpv_error_string\0", "mpv_error_string")?,
            }
        };

        Ok(Arc::new(Self {
            _library: library,
            loaded_path: path_buf,
            vtable,
        }))
    }

    /// Searches `search_dirs`, executable directory, and `<app_data>/bin` first,
    /// falling back to `PATH` only if no priority candidate succeeds.
    pub fn discover_and_load(search_dirs: &[PathBuf]) -> Result<Arc<Self>, EngineError> {
        let priority = build_priority_candidates(search_dirs);
        let mut searched = Vec::with_capacity(priority.len());

        if let Some(lib) = Self::try_candidates(&priority, &mut searched) {
            return Ok(lib);
        }

        let path_candidates = build_path_fallback_candidates();
        let mut fallback = Vec::new();
        for candidate in path_candidates {
            if !searched.iter().any(|seen| seen == &candidate) {
                fallback.push(candidate);
            }
        }

        if let Some(lib) = Self::try_candidates(&fallback, &mut searched) {
            return Ok(lib);
        }

        Err(EngineError::LibraryNotFound { searched })
    }

    fn try_candidates(candidates: &[PathBuf], searched: &mut Vec<PathBuf>) -> Option<Arc<Self>> {
        for candidate in candidates {
            let is_bare_name = match candidate.parent() {
                None => true,
                Some(parent) => parent.as_os_str().is_empty(),
            };
            if !is_bare_name && !candidate.is_file() {
                searched.push(candidate.clone());
                continue;
            }

            searched.push(candidate.clone());
            match Self::load_from_path(candidate) {
                Ok(lib) => {
                    debug!(path = %candidate.display(), "loaded libmpv shared library");
                    return Some(lib);
                }
                Err(err) => {
                    warn!(
                        path = %candidate.display(),
                        error = %err,
                        "candidate libmpv failed to load"
                    );
                }
            }
        }
        None
    }

    /// Returns the path or library name from which `libmpv` was loaded.
    #[must_use]
    pub fn loaded_path(&self) -> &Path {
        &self.loaded_path
    }

    /// Creates a new uninitialized [`MpvContext`] bound to this library.
    pub fn create_context(self: &Arc<Self>) -> Result<MpvContext, EngineError> {
        MpvContext::new(Arc::clone(self))
    }

    fn format_error(&self, code: c_int) -> String {
        // SAFETY: `mpv_error_string` returns a static NUL-terminated C string.
        let ptr = unsafe { (self.vtable.mpv_error_string)(code) };
        if ptr.is_null() {
            return format!("unknown mpv error ({code})");
        }
        unsafe { CStr::from_ptr(ptr) }
            .to_string_lossy()
            .into_owned()
    }
}

/// RAII wrapper around an `mpv_handle*` keeping the backing [`MpvLibrary`] alive.
pub struct MpvContext {
    handle: NonNull<MpvHandle>,
    lib: Arc<MpvLibrary>,
}

// SAFETY: `libmpv` client handles are thread-safe for commands, options, and properties
// across threads while a single event-loop thread pumps `mpv_wait_event`.
unsafe impl Send for MpvContext {}
unsafe impl Sync for MpvContext {}

impl Drop for MpvContext {
    fn drop(&mut self) {
        // SAFETY: `self.handle` is valid and uniquely owned by this `MpvContext`,
        // and `self.lib` keeps the loaded library alive until after this call.
        unsafe {
            (self.lib.vtable.mpv_terminate_destroy)(self.handle.as_ptr());
        }
    }
}

impl std::fmt::Debug for MpvContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MpvContext")
            .field("library", &self.lib.loaded_path)
            .finish_non_exhaustive()
    }
}

impl MpvContext {
    /// Creates a new uninitialized `mpv_handle`.
    pub fn new(lib: Arc<MpvLibrary>) -> Result<Self, EngineError> {
        // SAFETY: Calling `mpv_create` with no preconditions.
        let raw = unsafe { (lib.vtable.mpv_create)() };
        let handle = NonNull::new(raw).ok_or(EngineError::CreateFailed)?;
        Ok(Self { handle, lib })
    }

    /// Initializes the underlying `mpv_handle` after pre-init options are configured.
    pub fn initialize(&self) -> Result<(), EngineError> {
        // SAFETY: `self.handle` is valid and owned by `self`.
        let code = unsafe { (self.lib.vtable.mpv_initialize)(self.handle.as_ptr()) };
        if code < 0 {
            return Err(EngineError::InitFailed(self.lib.format_error(code)));
        }
        Ok(())
    }

    /// Sets a string option prior to `initialize` (or at runtime where supported).
    pub fn set_option_string(&self, name: &str, value: &str) -> Result<(), EngineError> {
        let c_name = CString::new(name)?;
        let c_val = CString::new(value)?;
        // SAFETY: Both C strings are valid and NUL-terminated for the duration of the call.
        let code = unsafe {
            (self.lib.vtable.mpv_set_option_string)(
                self.handle.as_ptr(),
                c_name.as_ptr(),
                c_val.as_ptr(),
            )
        };
        self.check_status(code)
    }

    /// Sets a 64-bit integer option (such as `wid` for native HWND embedding).
    pub fn set_option_i64(&self, name: &str, mut value: i64) -> Result<(), EngineError> {
        let c_name = CString::new(name)?;
        // SAFETY: `value` points to a valid `i64` matching `MPV_FORMAT_INT64`.
        let code = unsafe {
            (self.lib.vtable.mpv_set_option)(
                self.handle.as_ptr(),
                c_name.as_ptr(),
                MPV_FORMAT_INT64,
                (&mut value as *mut i64).cast::<c_void>(),
            )
        };
        self.check_status(code)
    }

    /// Sets a property using a string representation.
    pub fn set_property_string(&self, name: &str, value: &str) -> Result<(), EngineError> {
        let c_name = CString::new(name)?;
        let c_val = CString::new(value)?;
        // SAFETY: Valid NUL-terminated strings and valid `mpv_handle`.
        let code = unsafe {
            (self.lib.vtable.mpv_set_property_string)(
                self.handle.as_ptr(),
                c_name.as_ptr(),
                c_val.as_ptr(),
            )
        };
        self.check_status(code)
    }

    /// Sets a floating-point property (`MPV_FORMAT_DOUBLE`).
    pub fn set_property_f64(&self, name: &str, mut value: f64) -> Result<(), EngineError> {
        let c_name = CString::new(name)?;
        // SAFETY: `value` points to a valid `f64` matching `MPV_FORMAT_DOUBLE`.
        let code = unsafe {
            (self.lib.vtable.mpv_set_property)(
                self.handle.as_ptr(),
                c_name.as_ptr(),
                MPV_FORMAT_DOUBLE,
                (&mut value as *mut f64).cast::<c_void>(),
            )
        };
        self.check_status(code)
    }

    /// Sets an integer property (`MPV_FORMAT_INT64`).
    pub fn set_property_i64(&self, name: &str, mut value: i64) -> Result<(), EngineError> {
        let c_name = CString::new(name)?;
        // SAFETY: `value` points to a valid `i64` matching `MPV_FORMAT_INT64`.
        let code = unsafe {
            (self.lib.vtable.mpv_set_property)(
                self.handle.as_ptr(),
                c_name.as_ptr(),
                MPV_FORMAT_INT64,
                (&mut value as *mut i64).cast::<c_void>(),
            )
        };
        self.check_status(code)
    }

    /// Sets a boolean flag property (`MPV_FORMAT_FLAG`).
    pub fn set_property_flag(&self, name: &str, value: bool) -> Result<(), EngineError> {
        let c_name = CString::new(name)?;
        let mut flag: c_int = c_int::from(value);
        // SAFETY: `flag` points to a valid `c_int` matching `MPV_FORMAT_FLAG`.
        let code = unsafe {
            (self.lib.vtable.mpv_set_property)(
                self.handle.as_ptr(),
                c_name.as_ptr(),
                MPV_FORMAT_FLAG,
                (&mut flag as *mut c_int).cast::<c_void>(),
            )
        };
        self.check_status(code)
    }

    /// Reads a property as an owned UTF-8 string, freeing the C buffer via `mpv_free`.
    pub fn get_property_string(&self, name: &str) -> Result<Option<String>, EngineError> {
        let c_name = CString::new(name)?;
        // SAFETY: `mpv_get_property_string` returns either NULL or an `mpv_free`-allocated C string.
        let raw = unsafe {
            (self.lib.vtable.mpv_get_property_string)(self.handle.as_ptr(), c_name.as_ptr())
        };
        if raw.is_null() {
            return Ok(None);
        }
        // SAFETY: `raw` is a non-null NUL-terminated string until `mpv_free` is invoked.
        let text = unsafe { CStr::from_ptr(raw) }
            .to_string_lossy()
            .into_owned();
        unsafe {
            (self.lib.vtable.mpv_free)(raw.cast::<c_void>());
        }
        Ok(Some(text))
    }

    /// Reads a floating-point property (`MPV_FORMAT_DOUBLE`).
    pub fn get_property_f64(&self, name: &str) -> Result<f64, EngineError> {
        let c_name = CString::new(name)?;
        let mut out: f64 = 0.0;
        // SAFETY: `out` is a valid aligned `f64` buffer matching `MPV_FORMAT_DOUBLE`.
        let code = unsafe {
            (self.lib.vtable.mpv_get_property)(
                self.handle.as_ptr(),
                c_name.as_ptr(),
                MPV_FORMAT_DOUBLE,
                (&mut out as *mut f64).cast::<c_void>(),
            )
        };
        self.check_status(code)?;
        Ok(out)
    }

    /// Reads a boolean flag property (`MPV_FORMAT_FLAG`).
    pub fn get_property_flag(&self, name: &str) -> Result<bool, EngineError> {
        let c_name = CString::new(name)?;
        let mut out: c_int = 0;
        // SAFETY: `out` is a valid aligned `c_int` buffer matching `MPV_FORMAT_FLAG`.
        let code = unsafe {
            (self.lib.vtable.mpv_get_property)(
                self.handle.as_ptr(),
                c_name.as_ptr(),
                MPV_FORMAT_FLAG,
                (&mut out as *mut c_int).cast::<c_void>(),
            )
        };
        self.check_status(code)?;
        Ok(out != 0)
    }

    /// Subscribes to change notifications for `name` using `format`.
    pub fn observe_property(
        &self,
        userdata: u64,
        name: &str,
        format: MpvFormat,
    ) -> Result<(), EngineError> {
        let c_name = CString::new(name)?;
        // SAFETY: `c_name` is valid for the duration of `mpv_observe_property`.
        let code = unsafe {
            (self.lib.vtable.mpv_observe_property)(
                self.handle.as_ptr(),
                userdata,
                c_name.as_ptr(),
                format,
            )
        };
        self.check_status(code)
    }

    /// Executes an `mpv` command synchronously.
    pub fn command(&self, args: &[&str]) -> Result<(), EngineError> {
        let (c_args, mut ptrs) = build_c_argv(args)?;
        // SAFETY: `ptrs` is a NULL-terminated array of pointers backed by `c_args`.
        let code =
            unsafe { (self.lib.vtable.mpv_command)(self.handle.as_ptr(), ptrs.as_mut_ptr()) };
        drop(c_args);
        self.check_status(code)
    }

    /// Enqueues an `mpv` command asynchronously.
    pub fn command_async(&self, userdata: u64, args: &[&str]) -> Result<(), EngineError> {
        let (c_args, mut ptrs) = build_c_argv(args)?;
        // SAFETY: `ptrs` is NULL-terminated and `libmpv` copies args synchronously.
        let code = unsafe {
            (self.lib.vtable.mpv_command_async)(self.handle.as_ptr(), userdata, ptrs.as_mut_ptr())
        };
        drop(c_args);
        self.check_status(code)
    }

    /// Requests log messages at or above `min_level` (e.g. `"v"` or `"info"`).
    pub fn request_log_messages(&self, min_level: &str) -> Result<(), EngineError> {
        let c_level = CString::new(min_level)?;
        // SAFETY: `c_level` is a valid NUL-terminated C string.
        let code = unsafe {
            (self.lib.vtable.mpv_request_log_messages)(self.handle.as_ptr(), c_level.as_ptr())
        };
        self.check_status(code)
    }

    /// Wakes a thread currently blocked inside [`Self::wait_event`].
    pub fn wakeup(&self) {
        // SAFETY: `mpv_wakeup` is explicitly thread-safe in `libmpv`.
        unsafe {
            (self.lib.vtable.mpv_wakeup)(self.handle.as_ptr());
        }
    }

    /// Blocks up to `timeout_sec` waiting for the next `libmpv` event and returns
    /// an owned snapshot before the underlying buffer can be reused.
    ///
    /// Must only be called from a single dedicated event-loop thread at a time.
    pub fn wait_event(&self, timeout_sec: f64) -> RawMpvEvent {
        // SAFETY: Returned pointer is valid until the next `mpv_wait_event` call.
        let event_ptr =
            unsafe { (self.lib.vtable.mpv_wait_event)(self.handle.as_ptr(), timeout_sec) };
        if event_ptr.is_null() {
            return RawMpvEvent::None;
        }
        // SAFETY: `event_ptr` is non-null and initialized by `libmpv`.
        let ev = unsafe { &*event_ptr };
        match ev.event_id {
            MPV_EVENT_NONE => RawMpvEvent::None,
            MPV_EVENT_SHUTDOWN => RawMpvEvent::Shutdown,
            MPV_EVENT_START_FILE => RawMpvEvent::StartFile,
            MPV_EVENT_FILE_LOADED => RawMpvEvent::FileLoaded,
            MPV_EVENT_END_FILE => {
                if ev.data.is_null() {
                    RawMpvEvent::EndFile {
                        reason: MPV_END_FILE_REASON_EOF,
                        error: 0,
                    }
                } else {
                    // SAFETY: `ev.data` points to `mpv_event_end_file` for `MPV_EVENT_END_FILE`.
                    let end = unsafe { &*ev.data.cast::<MpvEventEndFile>() };
                    RawMpvEvent::EndFile {
                        reason: end.reason,
                        error: end.error,
                    }
                }
            }
            MPV_EVENT_SEEK => RawMpvEvent::Seek,
            MPV_EVENT_PLAYBACK_RESTART => RawMpvEvent::PlaybackRestart,
            MPV_EVENT_VIDEO_RECONFIG => RawMpvEvent::VideoReconfig,
            MPV_EVENT_AUDIO_RECONFIG => RawMpvEvent::AudioReconfig,
            MPV_EVENT_LOG_MESSAGE => {
                if ev.data.is_null() {
                    RawMpvEvent::Other {
                        event_id: ev.event_id,
                        error: ev.error,
                    }
                } else {
                    // SAFETY: `ev.data` points to `mpv_event_log_message`.
                    let msg = unsafe { &*ev.data.cast::<MpvEventLogMessage>() };
                    RawMpvEvent::LogMessage {
                        prefix: unsafe { read_cstr_lossy(msg.prefix) },
                        level: unsafe { read_cstr_lossy(msg.level) },
                        text: unsafe { read_cstr_lossy(msg.text) },
                        log_level: msg.log_level,
                    }
                }
            }
            MPV_EVENT_PROPERTY_CHANGE => {
                if ev.data.is_null() {
                    RawMpvEvent::Other {
                        event_id: ev.event_id,
                        error: ev.error,
                    }
                } else {
                    // SAFETY: `ev.data` points to `mpv_event_property`.
                    let prop = unsafe { &*ev.data.cast::<MpvEventProperty>() };
                    let name = unsafe { read_cstr_lossy(prop.name) };
                    let value = unsafe { decode_property_value(prop.format, prop.data) };
                    RawMpvEvent::PropertyChange {
                        userdata: ev.reply_userdata,
                        name,
                        value,
                    }
                }
            }
            other => RawMpvEvent::Other {
                event_id: other,
                error: ev.error,
            },
        }
    }

    /// Formats a negative `libmpv` error code using `mpv_error_string`.
    #[must_use]
    pub fn error_string(&self, code: i32) -> String {
        self.lib.format_error(code)
    }

    fn check_status(&self, code: c_int) -> Result<(), EngineError> {
        if code < 0 {
            Err(EngineError::Mpv {
                code,
                message: self.lib.format_error(code),
            })
        } else {
            Ok(())
        }
    }
}

fn build_c_argv(args: &[&str]) -> Result<(Vec<CString>, Vec<*const c_char>), EngineError> {
    if args.is_empty() {
        return Err(EngineError::InvalidArgument(
            "mpv command argument list cannot be empty".to_string(),
        ));
    }
    let mut c_args = Vec::with_capacity(args.len());
    for arg in args {
        c_args.push(CString::new(*arg)?);
    }
    let mut ptrs: Vec<*const c_char> = c_args.iter().map(|s| s.as_ptr()).collect();
    ptrs.push(ptr::null());
    Ok((c_args, ptrs))
}

unsafe fn read_cstr_lossy(ptr: *const c_char) -> String {
    if ptr.is_null() {
        return String::new();
    }
    CStr::from_ptr(ptr).to_string_lossy().into_owned()
}

unsafe fn decode_property_value(format: MpvFormat, data: *mut c_void) -> MpvPropertyValue {
    if data.is_null() {
        return MpvPropertyValue::None;
    }
    match format {
        MPV_FORMAT_STRING | MPV_FORMAT_OSD_STRING => {
            let str_ptr = *data.cast::<*const c_char>();
            if str_ptr.is_null() {
                MpvPropertyValue::None
            } else {
                MpvPropertyValue::String(read_cstr_lossy(str_ptr))
            }
        }
        MPV_FORMAT_FLAG => {
            let flag = *data.cast::<c_int>();
            MpvPropertyValue::Flag(flag != 0)
        }
        MPV_FORMAT_INT64 => {
            let val = *data.cast::<i64>();
            MpvPropertyValue::Int64(val)
        }
        MPV_FORMAT_DOUBLE => {
            let val = *data.cast::<f64>();
            MpvPropertyValue::Double(val)
        }
        _ => MpvPropertyValue::None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macos_priority_candidates_include_bundle_homebrew_and_app_support() {
        let exe_dir = PathBuf::from("/Applications/FloatPlay.app/Contents/MacOS");
        let app_bins = vec![PathBuf::from(
            "/Users/test/Library/Application Support/FloatPlay/bin",
        )];
        let candidates = build_priority_candidates_for_platform(
            &[],
            MpvTargetOs::MacOs,
            Some(&exe_dir),
            &app_bins,
        );

        let frameworks_lib =
            PathBuf::from("/Applications/FloatPlay.app/Contents/Frameworks/libmpv.2.dylib");
        let resources_lib =
            PathBuf::from("/Applications/FloatPlay.app/Contents/Resources/libmpv.2.dylib");
        let app_support_lib =
            PathBuf::from("/Users/test/Library/Application Support/FloatPlay/bin/libmpv.2.dylib");
        let homebrew_arm = PathBuf::from("/opt/homebrew/lib/libmpv.2.dylib");
        let homebrew_intel = PathBuf::from("/usr/local/lib/libmpv.2.dylib");

        let idx = |target: &PathBuf| {
            candidates
                .iter()
                .position(|p| p == target)
                .unwrap_or_else(|| panic!("missing candidate {}", target.display()))
        };

        assert!(idx(&frameworks_lib) < idx(&resources_lib));
        assert!(idx(&resources_lib) < idx(&app_support_lib));
        assert!(idx(&app_support_lib) < idx(&homebrew_arm));
        assert!(idx(&homebrew_arm) < idx(&homebrew_intel));
    }

    #[test]
    fn linux_priority_candidates_include_appimage_multiarch_and_xdg() {
        let exe_dir = PathBuf::from("/tmp/FloatPlay.AppDir/usr/bin");
        let app_bins = vec![PathBuf::from("/home/test/.local/share/floatplay/bin")];
        let candidates = build_priority_candidates_for_platform(
            &[],
            MpvTargetOs::Linux,
            Some(&exe_dir),
            &app_bins,
        );

        let appimage_lib = PathBuf::from("/tmp/FloatPlay.AppDir/usr/lib/libmpv.so.2");
        let xdg_lib = PathBuf::from("/home/test/.local/share/floatplay/bin/libmpv.so.2");
        let x86_64_lib = PathBuf::from("/usr/lib/x86_64-linux-gnu/libmpv.so.2");
        let aarch64_lib = PathBuf::from("/usr/lib/aarch64-linux-gnu/libmpv.so.2");
        let lib64 = PathBuf::from("/usr/lib64/libmpv.so.2");
        let usr_lib = PathBuf::from("/usr/lib/libmpv.so.2");

        let idx = |target: &PathBuf| {
            candidates
                .iter()
                .position(|p| p == target)
                .unwrap_or_else(|| panic!("missing candidate {}", target.display()))
        };

        assert!(idx(&appimage_lib) < idx(&xdg_lib));
        assert!(idx(&xdg_lib) < idx(&x86_64_lib));
        assert!(idx(&x86_64_lib) < idx(&aarch64_lib));
        assert!(idx(&aarch64_lib) < idx(&lib64));
        assert!(idx(&lib64) < idx(&usr_lib));
    }
}
