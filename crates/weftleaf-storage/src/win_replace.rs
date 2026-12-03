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
