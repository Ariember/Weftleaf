use std::fs::{File, OpenOptions};
use std::io::{self, Read};
use std::path::Path;

use weftleaf_core::{CoreError, ErrorCode, OperationId};

/// Holds a backup stable on Windows until explicit removal. Dropping it retains the file.
#[derive(Debug)]
pub(crate) struct ReplacementBackup {
    file: File,
    #[cfg(not(windows))]
    path: std::path::PathBuf,
}

impl ReplacementBackup {
    pub(crate) fn read(path: &Path) -> io::Result<(Self, Vec<u8>)> {
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            use windows_sys::Win32::Storage::FileSystem::{
                DELETE, FILE_GENERIC_READ, FILE_SHARE_READ,
            };

            // Deny writers and renames while reserving deletion through this same handle.
            options
                .access_mode(FILE_GENERIC_READ | DELETE)
                .share_mode(FILE_SHARE_READ);
        }
        let mut file = options.open(path)?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        Ok((
            Self {
                file,
                #[cfg(not(windows))]
                path: path.to_path_buf(),
            },
            bytes,
        ))
    }

    pub(crate) fn remove(self) -> io::Result<()> {
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            use windows_sys::Win32::Storage::FileSystem::{
                FILE_DISPOSITION_INFO, FileDispositionInfo, SetFileInformationByHandle,
            };

            let disposition = FILE_DISPOSITION_INFO { DeleteFile: 1 };
            // SAFETY: The live handle has DELETE access and the correctly sized buffer lives through the call.
            let ok = unsafe {
                SetFileInformationByHandle(
                    self.file.as_raw_handle(),
                    FileDispositionInfo,
                    std::ptr::from_ref(&disposition).cast(),
                    std::mem::size_of::<FILE_DISPOSITION_INFO>() as u32,
                )
            };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            // Closing the handle completes deletion of the verified file, independent of its path.
            drop(self.file);
            Ok(())
        }
        #[cfg(not(windows))]
        {
            let result = std::fs::remove_file(&self.path);
            drop(self.file);
            result
        }
    }
}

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

/// Moves `path` to the OS Recycle Bin on Windows (preserving user recoverability via
/// `SHFileOperationW` with `FO_DELETE | FOF_ALLOWUNDO`). On non-Windows platforms, falls back to
/// `std::fs::remove_file` and returns `Ok(false)`.
pub fn move_file_to_trash(path: &Path) -> io::Result<bool> {
    #[cfg(windows)]
    {
        use std::ffi::OsStr;
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::UI::Shell::{
            FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT,
            SHFILEOPSTRUCTW, SHFileOperationW,
        };

        let mut wide: Vec<u16> = OsStr::new(path).encode_wide().collect();
        // SHFileOperationW requires a double-NUL-terminated string list.
        wide.push(0);
        wide.push(0);

        let mut op = SHFILEOPSTRUCTW {
            hwnd: std::ptr::null_mut(),
            wFunc: FO_DELETE,
            pFrom: wide.as_ptr(),
            pTo: std::ptr::null(),
            fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI) as u16,
            fAnyOperationsAborted: 0,
            hNameMappings: std::ptr::null_mut(),
            lpszProgressTitle: std::ptr::null(),
        };

        // SAFETY: `wide` is double-NUL-terminated and lives across the synchronous call.
        let rc = unsafe { SHFileOperationW(&mut op) };
        if rc == 0 && op.fAnyOperationsAborted == 0 {
            Ok(true)
        } else {
            Err(io::Error::other(format!(
                "SHFileOperationW(FO_DELETE) failed with code {rc} (aborted={})",
                op.fAnyOperationsAborted
            )))
        }
    }

    #[cfg(not(windows))]
    {
        std::fs::remove_file(path)?;
        Ok(false)
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::io::{Seek, SeekFrom, Write};
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };

    #[test]
    fn replacement_backup_rejects_a_writer_moved_by_replace_file() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("note.md");
        let replacement = tmp.path().join("replacement.tmp");
        let backup = tmp.path().join("backup.bak");
        std::fs::write(&target, b"original").unwrap();
        std::fs::write(&replacement, b"candidate").unwrap();
        let mut writer = OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .open(&target)
            .unwrap();

        replace_existing_file_with_backup(&target, &replacement, &backup, OperationId::new())
            .unwrap();
        let err = ReplacementBackup::read(&backup).unwrap_err();
        assert_eq!(err.raw_os_error(), Some(ERROR_SHARING_VIOLATION as i32));
        writer.seek(SeekFrom::End(0)).unwrap();
        writer.write_all(b" late external edit").unwrap();
        writer.sync_all().unwrap();
        assert_eq!(
            std::fs::read(&backup).unwrap(),
            b"original late external edit"
        );
        assert_eq!(std::fs::read(&target).unwrap(), b"candidate");
    }

    #[test]
    fn replacement_backup_blocks_writers_and_rebinding_until_handle_deletion() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("backup.bak");
        let renamed = tmp.path().join("renamed.bak");
        let other = tmp.path().join("other.bak");
        std::fs::write(&path, b"verified").unwrap();
        std::fs::write(&other, b"other").unwrap();
        let (backup, bytes) = ReplacementBackup::read(&path).unwrap();
        assert_eq!(bytes, b"verified");
        let err = OpenOptions::new()
            .write(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .open(&path)
            .unwrap_err();
        assert_eq!(err.raw_os_error(), Some(ERROR_SHARING_VIOLATION as i32));
        assert!(std::fs::rename(&path, &renamed).is_err());
        assert!(std::fs::rename(&other, &path).is_err());
        assert!(std::fs::remove_file(&path).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"verified");

        backup.remove().unwrap();
        assert!(!path.exists());
        assert!(!renamed.exists());
        assert_eq!(std::fs::read(&other).unwrap(), b"other");
    }

    #[test]
    fn replacement_backup_preserves_file_when_dropped_or_cleanup_fails() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("backup.bak");
        std::fs::write(&path, b"original").unwrap();
        let (backup, _) = ReplacementBackup::read(&path).unwrap();
        drop(backup);
        assert_eq!(std::fs::read(&path).unwrap(), b"original");

        let (backup, _) = ReplacementBackup::read(&path).unwrap();
        let permissions = std::fs::metadata(&path).unwrap().permissions();
        let mut readonly = permissions.clone();
        readonly.set_readonly(true);
        std::fs::set_permissions(&path, readonly).unwrap();
        let result = backup.remove();
        std::fs::set_permissions(&path, permissions).unwrap();
        assert!(result.is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"original");
    }
}
