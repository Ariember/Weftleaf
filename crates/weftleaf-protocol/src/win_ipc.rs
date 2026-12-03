use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::ptr;

use weftleaf_core::{CoreError, ErrorCode};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, INVALID_HANDLE_VALUE, LocalFree,
    WAIT_ABANDONED, WAIT_OBJECT_0,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER,
    TokenUser,
};
use windows_sys::Win32::System::Threading::{
    CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW, CreateMutexW,
    CreateProcessW, GetCurrentProcess, OpenProcessToken, PROCESS_INFORMATION, ReleaseMutex,
    STARTUPINFOW, WaitForSingleObject,
};

fn encode_wide_null(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(Some(0)).collect()
}

/// Returns the current Windows process token user SID in SDDL string form (e.g. `S-1-5-21-...`).
pub fn current_user_sid_string() -> Result<String, CoreError> {
    let mut token: HANDLE = ptr::null_mut();
    // SAFETY: GetCurrentProcess returns a pseudo-handle valid for the calling process;
    // OpenProcessToken initializes `token` on success.
    let ok = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) };
    if ok == 0 || token.is_null() || token == INVALID_HANDLE_VALUE {
        return Err(CoreError::new(
            ErrorCode::PermissionDenied,
            format!("OpenProcessToken failed with OS error {}", unsafe {
                GetLastError()
            }),
        ));
    }

    let _token_guard = HandleGuard(token);

    let mut needed_len: u32 = 0;
    // SAFETY: Querying required buffer size with null buffer is documented Win32 behavior.
    unsafe {
        GetTokenInformation(token, TokenUser, ptr::null_mut(), 0, &mut needed_len);
    }
    if needed_len == 0 {
        return Err(CoreError::new(
            ErrorCode::Internal,
            format!(
                "GetTokenInformation(TokenUser) size query failed with OS error {}",
                unsafe { GetLastError() }
            ),
        ));
    }

    let mut buffer = vec![0u8; needed_len as usize];
    // SAFETY: Buffer is allocated with exact required byte length `needed_len`.
    let ok = unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            buffer.as_mut_ptr().cast(),
            needed_len,
            &mut needed_len,
        )
    };
    if ok == 0 {
        return Err(CoreError::new(
            ErrorCode::Internal,
            format!(
                "GetTokenInformation(TokenUser) failed with OS error {}",
                unsafe { GetLastError() }
            ),
        ));
    }

    // SAFETY: Win32 populates `TOKEN_USER` at the start of `buffer`.
    let token_user = unsafe { &*(buffer.as_ptr().cast::<TOKEN_USER>()) };
    let sid = token_user.User.Sid;
    let mut sid_str_ptr: *mut u16 = ptr::null_mut();
    // SAFETY: `sid` points into `buffer` which lives until end of function;
    // `sid_str_ptr` is freed via `LocalFree` immediately after conversion.
    let ok = unsafe { ConvertSidToStringSidW(sid, &mut sid_str_ptr) };
    if ok == 0 || sid_str_ptr.is_null() {
        return Err(CoreError::new(
            ErrorCode::Internal,
            format!("ConvertSidToStringSidW failed with OS error {}", unsafe {
                GetLastError()
            }),
        ));
    }

    let sid_string = unsafe {
        let mut len = 0usize;
        while *sid_str_ptr.add(len) != 0 {
            len += 1;
        }
        let slice = std::slice::from_raw_parts(sid_str_ptr, len);
        let result = String::from_utf16_lossy(slice);
        LocalFree(sid_str_ptr.cast());
        result
    };

    Ok(sid_string)
}

/// Owned Windows security descriptor granting full access only to LocalSystem and the current user.
pub struct CurrentUserSecurity {
    sd: PSECURITY_DESCRIPTOR,
    attrs: SECURITY_ATTRIBUTES,
}

impl CurrentUserSecurity {
    pub fn new() -> Result<Self, CoreError> {
        let sid = current_user_sid_string()?;
        // Protected DACL: only SYSTEM and the current user SID have access.
        let sddl = format!("D:P(A;;GA;;;SY)(A;;GA;;;{sid})");
        let wide = encode_wide_null(&sddl);
        let mut sd: PSECURITY_DESCRIPTOR = ptr::null_mut();
        // SAFETY: `wide` is NUL-terminated UTF-16; `sd` is allocated by Win32 and freed in Drop.
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                wide.as_ptr(),
                SDDL_REVISION_1,
                &mut sd,
                ptr::null_mut(),
            )
        };
        if ok == 0 || sd.is_null() {
            return Err(CoreError::new(
                ErrorCode::PermissionDenied,
                format!(
                    "failed to build current-user security descriptor (OS error {})",
                    unsafe { GetLastError() }
                ),
            ));
        }

        let attrs = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd,
            bInheritHandle: 0,
        };
        Ok(Self { sd, attrs })
    }

    pub fn as_security_attributes_mut(&mut self) -> *mut SECURITY_ATTRIBUTES {
        &mut self.attrs as *mut SECURITY_ATTRIBUTES
    }
}

impl Drop for CurrentUserSecurity {
    fn drop(&mut self) {
        if !self.sd.is_null() {
            // SAFETY: `sd` was allocated by ConvertStringSecurityDescriptorToSecurityDescriptorW.
            unsafe {
                LocalFree(self.sd);
            }
            self.sd = ptr::null_mut();
        }
    }
}

struct HandleGuard(HANDLE);

impl Drop for HandleGuard {
    fn drop(&mut self) {
        if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
            // SAFETY: Valid owned Win32 kernel handle.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

/// Named OS mutex held for the lifetime of the single-instance daemon.
pub struct SingleInstanceGuard {
    handle: HANDLE,
}

// SAFETY: The daemon owns this handle exclusively and closes it once on exit; it does not call
// ReleaseMutex across threads (only holds the kernel object alive until process shutdown).
unsafe impl Send for SingleInstanceGuard {}
unsafe impl Sync for SingleInstanceGuard {}

impl SingleInstanceGuard {
    /// Attempts to claim single-instance ownership. Returns `Ok(None)` if another instance already owns it.
    pub fn try_acquire(name: &str) -> Result<Option<Self>, CoreError> {
        let mut sec = CurrentUserSecurity::new()?;
        let wide_name = encode_wide_null(name);
        // SAFETY: `sec` stays alive for the call and `wide_name` is NUL-terminated UTF-16.
        let handle =
            unsafe { CreateMutexW(sec.as_security_attributes_mut(), 0, wide_name.as_ptr()) };
        if handle.is_null() {
            return Err(CoreError::new(
                ErrorCode::PermissionDenied,
                format!("CreateMutexW failed with OS error {}", unsafe {
                    GetLastError()
                }),
            ));
        }

        let last_err = unsafe { GetLastError() };
        if last_err == ERROR_ALREADY_EXISTS {
            // SAFETY: Handle was opened by CreateMutexW; close immediately since another daemon holds it.
            unsafe {
                CloseHandle(handle);
            }
            return Ok(None);
        }

        Ok(Some(Self { handle }))
    }
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: Valid kernel mutex handle owned by this guard.
            unsafe {
                CloseHandle(self.handle);
            }
            self.handle = ptr::null_mut();
        }
    }
}

/// Short-lived cross-process lock serializing `ensure_daemon()` startup attempts.
pub struct NamedMutexLock {
    handle: HANDLE,
}

impl NamedMutexLock {
    pub fn lock(name: &str, timeout_ms: u32) -> Result<Self, CoreError> {
        let mut sec = CurrentUserSecurity::new()?;
        let wide_name = encode_wide_null(name);
        // SAFETY: `sec` and `wide_name` are valid for the duration of CreateMutexW.
        let handle =
            unsafe { CreateMutexW(sec.as_security_attributes_mut(), 0, wide_name.as_ptr()) };
        if handle.is_null() {
            return Err(CoreError::new(
                ErrorCode::PermissionDenied,
                format!("CreateMutexW(startup) failed with OS error {}", unsafe {
                    GetLastError()
                }),
            ));
        }

        // SAFETY: `handle` is a valid Win32 mutex handle.
        let wait_result = unsafe { WaitForSingleObject(handle, timeout_ms) };
        if wait_result == WAIT_OBJECT_0 || wait_result == WAIT_ABANDONED {
            Ok(Self { handle })
        } else {
            unsafe {
                CloseHandle(handle);
            }
            Err(CoreError::new(
                ErrorCode::Busy,
                format!("timed out waiting for daemon startup lock (wait={wait_result})"),
            ))
        }
    }
}

impl Drop for NamedMutexLock {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: Current thread acquired ownership via WaitForSingleObject.
            unsafe {
                ReleaseMutex(self.handle);
                CloseHandle(self.handle);
            }
            self.handle = ptr::null_mut();
        }
    }
}

/// Async-friendly guard that keeps `WaitForSingleObject` and `ReleaseMutex` on the exact same
/// Win32 OS thread so mutex thread-affinity and `WAIT_ABANDONED` crash recovery are both preserved.
pub struct AsyncNamedMutexGuard {
    release_tx: Option<std::sync::mpsc::SyncSender<()>>,
    join_handle: Option<std::thread::JoinHandle<()>>,
}

impl AsyncNamedMutexGuard {
    pub async fn lock(name: String, timeout_ms: u32) -> Result<Self, CoreError> {
        let (acquired_tx, acquired_rx) = tokio::sync::oneshot::channel::<Result<(), CoreError>>();
        let (release_tx, release_rx) = std::sync::mpsc::sync_channel::<()>(1);

        let join_handle = std::thread::Builder::new()
            .name("weftleaf-startup-lock".to_string())
            .spawn(move || {
                match NamedMutexLock::lock(&name, timeout_ms) {
                    Ok(_lock) => {
                        if acquired_tx.send(Ok(())).is_ok() {
                            // Hold the Win32 mutex on this thread until the guard drops.
                            let _ = release_rx.recv();
                        }
                        // `_lock` drops here on the owning thread -> ReleaseMutex + CloseHandle.
                    }
                    Err(err) => {
                        let _ = acquired_tx.send(Err(err));
                    }
                }
            })
            .map_err(|err| {
                CoreError::new(
                    ErrorCode::Internal,
                    format!("failed to spawn startup lock thread: {err}"),
                )
            })?;

        match acquired_rx.await {
            Ok(Ok(())) => Ok(Self {
                release_tx: Some(release_tx),
                join_handle: Some(join_handle),
            }),
            Ok(Err(err)) => {
                let _ = join_handle.join();
                Err(err)
            }
            Err(_) => {
                let _ = join_handle.join();
                Err(CoreError::new(
                    ErrorCode::Internal,
                    "startup lock thread exited unexpectedly",
                ))
            }
        }
    }
}

impl Drop for AsyncNamedMutexGuard {
    fn drop(&mut self) {
        drop(self.release_tx.take());
        if let Some(handle) = self.join_handle.take() {
            let _ = handle.join();
        }
    }
}

/// Quotes a single Windows command-line argument following `CommandLineToArgvW` rules.
fn quote_windows_arg(arg: &str) -> String {
    if !arg.is_empty()
        && !arg
            .chars()
            .any(|c| matches!(c, ' ' | '\t' | '\n' | '\x0b' | '"'))
    {
        return arg.to_string();
    }
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        match ch {
            '\\' => backslashes += 1,
            '"' => {
                for _ in 0..(backslashes * 2 + 1) {
                    out.push('\\');
                }
                out.push('"');
                backslashes = 0;
            }
            _ => {
                for _ in 0..backslashes {
                    out.push('\\');
                }
                backslashes = 0;
                out.push(ch);
            }
        }
    }
    for _ in 0..(backslashes * 2) {
        out.push('\\');
    }
    out.push('"');
    out
}

/// Spawns `exe` with `bInheritHandles = FALSE` so the child process cannot inherit caller
/// stdout/stderr/MCP stdio pipes. Attempts `CREATE_BREAKAWAY_FROM_JOB` first and falls back if
/// the parent Windows Job Object denies breakaway.
pub fn spawn_detached_no_inherit(
    exe: &std::path::Path,
    args: &[String],
) -> Result<(u32, bool), CoreError> {
    use windows_sys::Win32::Foundation::ERROR_ACCESS_DENIED;

    let exe_str = exe.to_string_lossy();
    let mut cmdline = quote_windows_arg(&exe_str);
    for arg in args {
        cmdline.push(' ');
        cmdline.push_str(&quote_windows_arg(arg));
    }

    let app_wide = encode_wide_null(&exe_str);
    let flags_with_breakaway =
        CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB;
    let flags_fallback = CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP;

    match create_process_no_inherit(&app_wide, &cmdline, flags_with_breakaway) {
        Ok(pid) => Ok((pid, true)),
        Err(os_err) if os_err == ERROR_ACCESS_DENIED => {
            let pid = create_process_no_inherit(&app_wide, &cmdline, flags_fallback).map_err(
                |fallback_err| {
                    CoreError::new(
                        ErrorCode::Internal,
                        format!(
                            "CreateProcessW failed for {} with OS error {fallback_err}",
                            exe.display()
                        ),
                    )
                },
            )?;
            Ok((pid, false))
        }
        Err(os_err) => Err(CoreError::new(
            ErrorCode::Internal,
            format!(
                "CreateProcessW failed for {} with OS error {os_err}",
                exe.display()
            ),
        )),
    }
}

fn create_process_no_inherit(
    app_wide: &[u16],
    cmdline: &str,
    creation_flags: u32,
) -> Result<u32, u32> {
    let mut cmd_wide = encode_wide_null(cmdline);
    let mut startup_info: STARTUPINFOW = unsafe { std::mem::zeroed() };
    startup_info.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
    let mut proc_info: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };

    // SAFETY: `app_wide` and `cmd_wide` are NUL-terminated UTF-16 buffers (`cmd_wide` is mutable as
    // required by CreateProcessW); `bInheritHandles = 0` guarantees zero inherited caller handles.
    let ok = unsafe {
        CreateProcessW(
            app_wide.as_ptr(),
            cmd_wide.as_mut_ptr(),
            ptr::null(),
            ptr::null(),
            0, // bInheritHandles = FALSE
            creation_flags,
            ptr::null(),
            ptr::null(),
            &startup_info,
            &mut proc_info,
        )
    };
    if ok == 0 {
        return Err(unsafe { GetLastError() });
    }

    let pid = proc_info.dwProcessId;
    // SAFETY: Close both returned handles immediately; daemon runs independently.
    unsafe {
        if !proc_info.hThread.is_null() {
            CloseHandle(proc_info.hThread);
        }
        if !proc_info.hProcess.is_null() {
            CloseHandle(proc_info.hProcess);
        }
    }
    Ok(pid)
}
