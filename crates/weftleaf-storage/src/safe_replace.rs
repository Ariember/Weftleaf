//! Cross-platform crash-safe same-directory atomic file replacement and backup retention.
//!
//! - **Windows**: Uses Win32 `ReplaceFileW` (flags = 0), `MoveFileExW` (no-overwrite), handle-locked
//!   `ReplacementBackup` (`SetFileInformationByHandle`), and Recycle Bin deletion (`SHFileOperationW`).
//! - **Non-Windows (Linux / Android / macOS)**: Uses same-directory temp file `write + sync_all`,
//!   same-directory backup (`hard_link` fast path with staged `copy + sync_all + rename` fallback for
//!   filesystems like Android FUSE that disallow hard links), parent-directory `fsync`, atomic
//!   `rename`, and post-rename parent-directory `fsync`.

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
            if result.is_ok() {
                let _ = sync_parent_dir(&self.path);
            }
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

/// Flushes directory metadata for `path`'s parent directory on POSIX platforms so file creations,
/// renames, hard links, and removals survive power loss or sudden process termination.
///
/// On Windows this is a no-op because NTFS journaling and `FlushFileBuffers` on the file handles
/// provide the durability boundary.
pub fn sync_parent_dir(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        let parent = match path.parent() {
            Some(dir) if !dir.as_os_str().is_empty() => dir,
            _ => Path::new("."),
        };
        let dir = File::open(parent)?;
        dir.sync_all()
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(())
    }
}

/// Replaces `target` with `replacement`, preserving the previous `target` at `backup`.
///
/// - On Windows, uses Win32 `ReplaceFileW` with flags = `0` (explicitly NOT setting the unsupported
///   `REPLACEFILE_WRITE_THROUGH` flag per spec section 8.3 & Microsoft documentation).
/// - On non-Windows (Linux / Android / macOS), flushes `replacement`, preserves `target` into a
///   durable same-directory `backup` (hard-link fast path with staged `copy + sync_all + rename`
///   fallback), `fsync`s the parent directory, atomically `rename`s `replacement` onto `target`,
///   and `fsync`s the parent directory again.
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
        replace_file_posix(target, replacement, backup, operation_id)
    }
}

#[cfg(any(not(windows), test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PosixBackupStrategy {
    HardLinkOrCopy,
    #[cfg(test)]
    ForceStagedCopy,
}

#[cfg(any(not(windows), test))]
fn replace_file_posix(
    target: &Path,
    replacement: &Path,
    backup: &Path,
    operation_id: OperationId,
) -> Result<ReplaceOutcome, CoreError> {
    replace_file_posix_with_strategy(
        target,
        replacement,
        backup,
        operation_id,
        PosixBackupStrategy::HardLinkOrCopy,
    )
}

#[cfg(any(not(windows), test))]
fn replace_file_posix_with_strategy(
    target: &Path,
    replacement: &Path,
    backup: &Path,
    operation_id: OperationId,
    strategy: PosixBackupStrategy,
) -> Result<ReplaceOutcome, CoreError> {
    // Step 1: Verify target exists and capture its permissions before replacement.
    let target_meta = std::fs::metadata(target).map_err(|err| {
        let code = if err.kind() == io::ErrorKind::NotFound {
            ErrorCode::NotFound
        } else {
            ErrorCode::SourceUnreadable
        };
        CoreError::new(
            code,
            format!("cannot inspect target file before replacement: {err}"),
        )
        .with_operation_id(operation_id)
        .with_recoverable(true)
    })?;

    // Step 2: Best-effort preserve permissions on replacement and ensure replacement bytes are synced.
    #[cfg(unix)]
    {
        let _ = std::fs::set_permissions(replacement, target_meta.permissions());
    }
    sync_file_before_rename(replacement).map_err(|err| {
        CoreError::new(
            ErrorCode::Internal,
            format!("failed to sync replacement file before rename: {err}"),
        )
        .with_operation_id(operation_id)
        .with_recoverable(true)
    })?;

    // Step 3: Preserve the exact pre-replacement target at `backup` on the same volume.
    create_durable_same_dir_backup(target, backup, &target_meta, strategy).map_err(|err| {
        CoreError::new(
            ErrorCode::SourceUnreadable,
            format!("failed to create durable replacement backup: {err}"),
        )
        .with_operation_id(operation_id)
        .with_recoverable(true)
    })?;

    // Step 4: Flush parent directory so the backup entry is durable before swapping `target`.
    sync_parent_dir(backup).map_err(|err| {
        CoreError::new(
            ErrorCode::Internal,
            format!("failed to fsync parent directory after creating backup: {err}"),
        )
        .with_operation_id(operation_id)
        .with_recoverable(true)
    })?;

    // Step 5: Atomically replace `target` with `replacement`.
    std::fs::rename(replacement, target).map_err(|err| {
        let code = match err.kind() {
            io::ErrorKind::PermissionDenied => ErrorCode::PermissionDenied,
            _ => ErrorCode::Internal,
        };
        CoreError::new(
            code,
            format!("failed to atomically rename replacement over target: {err}"),
        )
        .with_operation_id(operation_id)
        .with_recoverable(true)
    })?;

    // Step 6: Flush parent directory so the renamed target entry survives power loss / crashes.
    sync_parent_dir(target).map_err(|err| {
        CoreError::new(
            ErrorCode::Internal,
            format!("target replaced but failed to fsync parent directory: {err}"),
        )
        .with_operation_id(operation_id)
        .with_recoverable(true)
    })?;

    Ok(ReplaceOutcome {
        backup_created: true,
    })
}

#[cfg(any(not(windows), test))]
fn sync_file_before_rename(path: &Path) -> io::Result<()> {
    let mut opts = OpenOptions::new();
    #[cfg(windows)]
    {
        // FlushFileBuffers on Windows requires write access on the handle.
        opts.read(true).write(true);
    }
    #[cfg(not(windows))]
    {
        opts.read(true);
    }
    let file = opts.open(path)?;
    file.sync_all()
}

#[cfg(any(not(windows), test))]
fn create_durable_same_dir_backup(
    target: &Path,
    backup: &Path,
    target_meta: &std::fs::Metadata,
    strategy: PosixBackupStrategy,
) -> io::Result<()> {
    let should_try_hard_link = matches!(strategy, PosixBackupStrategy::HardLinkOrCopy);
    if should_try_hard_link {
        match std::fs::hard_link(target, backup) {
            Ok(()) => return Ok(()),
            Err(err) if is_hard_link_unsupported_or_denied(&err) => {
                // Fall through to staged copy + sync_all + rename (e.g. Android FUSE / FAT).
            }
            Err(err) => return Err(err),
        }
    }

    // Staged durable backup copy: write sibling staging file -> sync_all -> move to `backup`
    // without overwriting an existing backup.
    let stage_name = format!(".weftleaf-bak-stage-{}.tmp", uuid::Uuid::new_v4().simple());
    let stage_path = backup
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(stage_name);

    let copy_res = (|| -> io::Result<()> {
        let mut src = File::open(target)?;
        let mut dst = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&stage_path)?;
        io::copy(&mut src, &mut dst)?;
        #[cfg(unix)]
        {
            let _ = dst.set_permissions(target_meta.permissions());
        }
        #[cfg(not(unix))]
        let _ = target_meta;
        dst.sync_all()?;
        drop(dst);
        rename_file_no_overwrite_posix(&stage_path, backup, false)?;
        Ok(())
    })();

    if copy_res.is_err() {
        let _ = std::fs::remove_file(&stage_path);
    }
    copy_res
}

#[cfg(any(not(windows), test))]
fn is_hard_link_unsupported_or_denied(err: &io::Error) -> bool {
    if matches!(
        err.kind(),
        io::ErrorKind::PermissionDenied | io::ErrorKind::Unsupported
    ) {
        return true;
    }
    #[cfg(unix)]
    {
        // EPERM(1), EACCES(13), EXDEV(18), EMLINK(31), ENOSYS(38), EOPNOTSUPP(95/45)
        if let Some(code) = err.raw_os_error() {
            return matches!(code, 1 | 13 | 18 | 31 | 38 | 45 | 95);
        }
    }
    false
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
        rename_file_no_overwrite_posix(from, to, allow_case_only_same_file)
    }
}

#[cfg(any(not(windows), test))]
fn rename_file_no_overwrite_posix(
    from: &Path,
    to: &Path,
    allow_case_only_same_file: bool,
) -> io::Result<()> {
    if allow_case_only_same_file {
        std::fs::rename(from, to)?;
        sync_parent_dir(to)?;
        return Ok(());
    }

    // `hard_link` atomically rejects existing `to` with EEXIST (zero TOCTOU overwrite window).
    match std::fs::hard_link(from, to) {
        Ok(()) => {
            if let Err(err) = std::fs::remove_file(from) {
                // Best-effort undo of the new link if removing source fails.
                let _ = std::fs::remove_file(to);
                return Err(err);
            }
            sync_parent_dir(to)?;
            if from.parent() != to.parent() {
                sync_parent_dir(from)?;
            }
            Ok(())
        }
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => Err(err),
        Err(err) if is_hard_link_unsupported_or_denied(&err) => {
            if to.try_exists()? {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "target path already exists",
                ));
            }
            std::fs::rename(from, to)?;
            sync_parent_dir(to)?;
            if from.parent() != to.parent() {
                sync_parent_dir(from)?;
            }
            Ok(())
        }
        Err(err) => Err(err),
    }
}

/// Moves `path` to the OS Recycle Bin on Windows (preserving user recoverability via
/// `SHFileOperationW` with `FO_DELETE | FOF_ALLOWUNDO`). On non-Windows platforms, falls back to
/// `std::fs::remove_file` + parent-directory `fsync` and returns `Ok(false)`.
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
        let _ = sync_parent_dir(path);
        Ok(false)
    }
}

#[cfg(test)]
mod portable_tests {
    use super::*;

    #[test]
    fn posix_replace_hard_link_and_staged_copy_both_preserve_exact_backup_and_replace_target() {
        for strategy in [
            PosixBackupStrategy::HardLinkOrCopy,
            PosixBackupStrategy::ForceStagedCopy,
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let target = tmp.path().join("note.md");
            let replacement = tmp.path().join(".weftleaf-tmp-1.tmp");
            let backup = tmp.path().join(".weftleaf-bak-1.bak");

            let original_bytes = b"\xEF\xBB\xBF# Title\r\nold body without trailing eol";
            let next_bytes = b"\xEF\xBB\xBF# Title\r\nnew body without trailing eol";
            std::fs::write(&target, original_bytes).unwrap();
            std::fs::write(&replacement, next_bytes).unwrap();

            let outcome = replace_file_posix_with_strategy(
                &target,
                &replacement,
                &backup,
                OperationId::new(),
                strategy,
            )
            .unwrap();
            assert!(outcome.backup_created);
            assert_eq!(std::fs::read(&target).unwrap(), next_bytes);
            assert_eq!(std::fs::read(&backup).unwrap(), original_bytes);
            assert!(!replacement.exists());
        }
    }

    #[test]
    fn posix_replace_refuses_to_clobber_existing_backup_or_missing_target() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("note.md");
        let replacement = tmp.path().join("replacement.tmp");
        let backup = tmp.path().join("existing.bak");

        std::fs::write(&replacement, b"new").unwrap();
        let missing_err =
            replace_file_posix(&target, &replacement, &backup, OperationId::new()).unwrap_err();
        assert_eq!(missing_err.code, ErrorCode::NotFound);

        std::fs::write(&target, b"original").unwrap();
        std::fs::write(&backup, b"existing-backup").unwrap();
        let err =
            replace_file_posix(&target, &replacement, &backup, OperationId::new()).unwrap_err();
        assert_eq!(err.code, ErrorCode::SourceUnreadable);
        assert_eq!(std::fs::read(&target).unwrap(), b"original");
        assert_eq!(std::fs::read(&backup).unwrap(), b"existing-backup");
    }

    #[test]
    fn posix_rename_no_overwrite_atomically_refuses_existing_target() {
        let tmp = tempfile::tempdir().unwrap();
        let from = tmp.path().join("a.md");
        let to = tmp.path().join("b.md");
        std::fs::write(&from, b"from").unwrap();
        std::fs::write(&to, b"existing").unwrap();

        let err = rename_file_no_overwrite_posix(&from, &to, false).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&from).unwrap(), b"from");
        assert_eq!(std::fs::read(&to).unwrap(), b"existing");

        let dest = tmp.path().join("c.md");
        rename_file_no_overwrite_posix(&from, &dest, false).unwrap();
        assert!(!from.exists());
        assert_eq!(std::fs::read(&dest).unwrap(), b"from");
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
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
