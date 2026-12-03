use std::path::Path;

use weftleaf_core::{CoreError, ErrorCode, OperationId};

/// Result of replacing an existing target file with a prepared temporary replacement file while
/// retaining a backup of the actually replaced target on the same volume.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplaceOutcome {
    pub backup_created: bool,
}

/// Replaces `target` with `replacement`, preserving the previous `target` at `backup`.
///
/// On Windows, uses Win32 `ReplaceFileW` with flags = `0` (explicitly NOT setting the unsupported
/// `REPLACEFILE_WRITE_THROUGH` flag per spec section 8.3 & Microsoft documentation).
pub fn replace_existing_file_with_backup(
    target: &Path,
    replacement: &Path,
    backup: &Path,
    operation_id: OperationId,
) -> Result<ReplaceOutcome, CoreError> {
    #[cfg(windows)]
    {
        replace_file_windows(target, replacement, backup, operation_id)
    }

    #[cfg(not(windows))]
    {
        // Portable Unix fallback for cross-platform unit tests.
        std::fs::copy(target, backup).map_err(|err| {
            CoreError::new(
                ErrorCode::SourceUnreadable,
                format!("failed to create replacement backup: {err}"),
            )
            .with_operation_id(operation_id)
            .with_recoverable(true)
        })?;
        std::fs::rename(replacement, target).map_err(|err| {
            CoreError::new(
                ErrorCode::PermissionDenied,
                format!("failed to replace target file: {err}"),
            )
            .with_operation_id(operation_id)
            .with_recoverable(true)
        })?;
        Ok(ReplaceOutcome {
            backup_created: true,
        })
    }
}

#[cfg(windows)]
fn replace_file_windows(
    target: &Path,
    replacement: &Path,
    backup: &Path,
    operation_id: OperationId,
) -> Result<ReplaceOutcome, CoreError> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr;
    use windows_sys::Win32::Foundation::{
        ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION, ERROR_UNABLE_TO_MOVE_REPLACEMENT,
        ERROR_UNABLE_TO_MOVE_REPLACEMENT_2, ERROR_UNABLE_TO_REMOVE_REPLACED, GetLastError,
    };
    use windows_sys::Win32::Storage::FileSystem::ReplaceFileW;

    fn to_wide_null(path: &Path) -> Vec<u16> {
        OsStr::new(path).encode_wide().chain(Some(0)).collect()
    }

    let target_w = to_wide_null(target);
    let replacement_w = to_wide_null(replacement);
    let backup_w = to_wide_null(backup);

    // SAFETY: All three path buffers are NUL-terminated UTF-16 slices live for the entire call.
    // Flags = 0 avoids unsupported REPLACEFILE_WRITE_THROUGH while preserving ACLs and creating
    // a backup of the exact file replaced on the same volume.
    let ok = unsafe {
        ReplaceFileW(
            target_w.as_ptr(),
            replacement_w.as_ptr(),
            backup_w.as_ptr(),
            0,
            ptr::null(),
            ptr::null(),
        )
    };

    if ok != 0 {
        return Ok(ReplaceOutcome {
            backup_created: backup.exists(),
        });
    }

    let os_err = unsafe { GetLastError() };
    let target_exists = target.exists();
    let backup_exists = backup.exists();
    let replacement_exists = replacement.exists();

    let (code, detail) = match os_err {
        ERROR_ACCESS_DENIED => (
            ErrorCode::PermissionDenied,
            "target file is read-only or access was denied during replacement".to_string(),
        ),
        ERROR_SHARING_VIOLATION => (
            ErrorCode::Busy,
            "target file is locked by another process during replacement".to_string(),
        ),
        ERROR_UNABLE_TO_REMOVE_REPLACED => (
            ErrorCode::Busy,
            format!(
                "ReplaceFileW could not remove original target (error {os_err}; target_exists={target_exists}, backup_exists={backup_exists})"
            ),
        ),
        ERROR_UNABLE_TO_MOVE_REPLACEMENT | ERROR_UNABLE_TO_MOVE_REPLACEMENT_2 => (
            ErrorCode::Internal,
            format!(
                "ReplaceFileW partial failure moving replacement (error {os_err}; target_exists={target_exists}, backup_exists={backup_exists}, replacement_exists={replacement_exists}); recovery file retained"
            ),
        ),
        other => (
            ErrorCode::Internal,
            format!(
                "ReplaceFileW failed with Windows error {other} (target_exists={target_exists}, backup_exists={backup_exists})"
            ),
        ),
    };

    Err(CoreError::new(code, detail)
        .with_operation_id(operation_id)
        .with_recoverable(true))
}

/// Renames `from` to `to` without overwriting an existing unrelated file.
///
/// When `allow_case_only_same_file` is true, permits in-place case-only renames on
/// case-insensitive filesystems such as Windows NTFS.
pub fn rename_file_no_overwrite(
    from: &Path,
    to: &Path,
    allow_case_only_same_file: bool,
) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        use std::ffi::OsStr;
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Foundation::GetLastError;
        use windows_sys::Win32::Storage::FileSystem::MoveFileExW;

        if allow_case_only_same_file {
            return std::fs::rename(from, to);
        }

        let from_w: Vec<u16> = OsStr::new(from).encode_wide().chain(Some(0)).collect();
        let to_w: Vec<u16> = OsStr::new(to).encode_wide().chain(Some(0)).collect();

        // SAFETY: Both path buffers are NUL-terminated UTF-16 slices live for the duration of the call.
        // Flags = 0 omits MOVEFILE_REPLACE_EXISTING so Windows fails with ERROR_ALREADY_EXISTS if `to` exists.
        let ok = unsafe { MoveFileExW(from_w.as_ptr(), to_w.as_ptr(), 0) };
        if ok != 0 {
            Ok(())
        } else {
            let code = unsafe { GetLastError() };
            Err(std::io::Error::from_raw_os_error(code as i32))
        }
    }

    #[cfg(not(windows))]
    {
        if !allow_case_only_same_file && to.exists() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "target path already exists",
            ));
        }
        std::fs::rename(from, to)
    }
}
