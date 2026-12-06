use std::path::{Component, Path, PathBuf};

use weftleaf_core::{CoreError, ErrorCode};

const WINDOWS_RESERVED_NAMES: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

const INTERNAL_RESERVED_DIRS: &[&str] = &[".weftleaf", ".git"];

/// Canonicalizes a vault root directory and ensures it is an accessible directory.
pub fn canonicalize_vault_root(path: &Path) -> Result<PathBuf, CoreError> {
    if path.as_os_str().is_empty() {
        return Err(CoreError::new(
            ErrorCode::InvalidPath,
            "vault root path cannot be empty",
        ));
    }
    let meta = std::fs::metadata(path).map_err(|err| {
        CoreError::new(
            ErrorCode::NotFound,
            format!("vault directory is not accessible: {err}"),
        )
    })?;
    if !meta.is_dir() {
        return Err(CoreError::new(
            ErrorCode::InvalidPath,
            "vault root path must be a directory",
        ));
    }
    let canonical = std::fs::canonicalize(path).map_err(|err| {
        CoreError::new(
            ErrorCode::PermissionDenied,
            format!("failed to canonicalize vault root: {err}"),
        )
    })?;
    Ok(strip_verbatim_prefix(canonical))
}

/// Validates a single folder name used when creating a new local vault inside a parent directory.
pub fn validate_vault_name(raw: &str) -> Result<String, CoreError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CoreError::new(ErrorCode::InvalidPath, "仓库名称不能为空"));
    }
    if trimmed.contains('\0')
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains(':')
    {
        return Err(CoreError::new(
            ErrorCode::InvalidPath,
            "仓库名称不能包含路径分隔符或冒号",
        ));
    }
    if trimmed == "." || trimmed == ".." {
        return Err(CoreError::new(
            ErrorCode::InvalidPath,
            "仓库名称不能为 `.` 或 `..`",
        ));
    }
    if trimmed.ends_with('.') || trimmed.ends_with(' ') {
        return Err(CoreError::new(
            ErrorCode::InvalidPath,
            "仓库名称不能以点或空格结尾",
        ));
    }
    if trimmed
        .chars()
        .any(|c| matches!(c, '<' | '>' | '"' | '|' | '?' | '*') || (c as u32) < 0x20)
    {
        return Err(CoreError::new(
            ErrorCode::InvalidPath,
            "仓库名称包含 Windows 不支持的字符",
        ));
    }
    let stem = trimmed.split('.').next().unwrap_or(trimmed);
    let upper = stem.to_ascii_uppercase();
    if WINDOWS_RESERVED_NAMES.contains(&upper.as_str()) {
        return Err(CoreError::new(
            ErrorCode::InvalidPath,
            format!("`{trimmed}` 是 Windows 系统保留名称"),
        ));
    }
    let lower = trimmed.to_ascii_lowercase();
    if INTERNAL_RESERVED_DIRS.contains(&lower.as_str()) {
        return Err(CoreError::new(
            ErrorCode::InvalidPath,
            format!("仓库名称不能使用内部保留目录名 `{trimmed}`"),
        ));
    }
    Ok(trimmed.to_string())
}

/// Sanitizes an arbitrary project display name into a safe, Unicode-preserving single Windows
/// folder name suitable for auto-managed memory vault subfolders (`<memory_root>/projects/<name>`).
pub fn sanitize_managed_folder_name(raw: &str, fallback: &str) -> String {
    let mut cleaned = String::with_capacity(raw.len());
    let mut last_dash = false;
    for ch in raw.trim().chars() {
        let illegal = matches!(
            ch,
            '\0' | '/' | '\\' | ':' | '<' | '>' | '"' | '|' | '?' | '*'
        ) || (ch as u32) < 0x20;
        if illegal {
            if !last_dash && !cleaned.is_empty() {
                cleaned.push('-');
                last_dash = true;
            }
        } else {
            cleaned.push(ch);
            last_dash = false;
        }
    }

    // Limit length cleanly on UTF-8 character boundaries and strip Windows-forbidden suffixes.
    let truncated: String = cleaned.chars().take(64).collect();
    let trimmed = truncated
        .trim_matches(|c: char| c == ' ' || c == '.' || c == '-')
        .to_string();

    let base = if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        fallback.to_string()
    } else {
        trimmed
    };

    let stem = base.split('.').next().unwrap_or(&base);
    let upper = stem.to_ascii_uppercase();
    let lower = base.to_ascii_lowercase();
    if WINDOWS_RESERVED_NAMES.contains(&upper.as_str())
        || INTERNAL_RESERVED_DIRS.contains(&lower.as_str())
    {
        format!("mem-{base}")
    } else {
        base
    }
}

/// Validates and normalizes a vault-relative path (`/`-separated) against Windows/cross-platform traversal rules.
pub fn validate_relative_path(raw: &str, allow_empty: bool) -> Result<String, CoreError> {
    if raw.contains('\0') {
        return Err(CoreError::new(
            ErrorCode::InvalidPath,
            "path contains null byte",
        ));
    }

    if raw.is_empty() {
        return if allow_empty {
            Ok(String::new())
        } else {
            Err(CoreError::new(
                ErrorCode::InvalidPath,
                "relative path cannot be empty",
            ))
        };
    }

    // Reject absolute paths, UNC prefixes, Win32 device namespaces, drive letters, and ADS streams.
    if raw.starts_with('/') || raw.starts_with('\\') || raw.starts_with(r"\\") || raw.contains(':')
    {
        return Err(CoreError::new(
            ErrorCode::InvalidPath,
            "path must be vault-relative and must not contain drive letters, UNC prefixes, or alternate data streams",
        ));
    }

    let normalized_slashes = raw.replace('\\', "/");
    let mut parts = Vec::new();
    for raw_part in normalized_slashes.split('/') {
        if raw_part.is_empty() {
            // Allow trailing slash only when listing directories; otherwise reject ambiguous empty segments.
            if allow_empty && normalized_slashes.ends_with('/') {
                continue;
            }
            return Err(CoreError::new(
                ErrorCode::InvalidPath,
                "path contains empty segment",
            ));
        }
        if raw_part == "." || raw_part == ".." {
            return Err(CoreError::new(
                ErrorCode::InvalidPath,
                "path traversal segments `.` and `..` are forbidden",
            ));
        }
        if raw_part.ends_with(' ') || raw_part.ends_with('.') {
            return Err(CoreError::new(
                ErrorCode::InvalidPath,
                "path component cannot end with a trailing space or dot on Windows",
            ));
        }
        if raw_part
            .chars()
            .any(|c| matches!(c, '<' | '>' | '"' | '|' | '?' | '*') || (c as u32) < 0x20)
        {
            return Err(CoreError::new(
                ErrorCode::InvalidPath,
                "path contains characters forbidden on Windows filesystems",
            ));
        }

        // Check Windows reserved device names (with or without extension, case-insensitive).
        let stem = raw_part.split('.').next().unwrap_or(raw_part);
        let upper = stem.to_ascii_uppercase();
        if WINDOWS_RESERVED_NAMES.contains(&upper.as_str()) {
            return Err(CoreError::new(
                ErrorCode::InvalidPath,
                format!("`{raw_part}` is a Windows reserved device name"),
            ));
        }

        parts.push(raw_part);
    }

    if let Some(first) = parts.first() {
        let lower = first.to_ascii_lowercase();
        if INTERNAL_RESERVED_DIRS.contains(&lower.as_str()) {
            return Err(CoreError::new(
                ErrorCode::PermissionDenied,
                format!("access to internal directory `{first}` is restricted"),
            ));
        }
    }

    if parts.is_empty() && !allow_empty {
        return Err(CoreError::new(
            ErrorCode::InvalidPath,
            "relative path cannot be empty",
        ));
    }

    Ok(parts.join("/"))
}

/// Resolves a validated relative path inside `canonical_vault_root`, refusing any symlink or
/// NTFS junction that escapes the vault boundary. Uses component-level `Path::starts_with`
/// comparison rather than naive string prefix matching.
pub fn resolve_within_vault(
    canonical_vault_root: &Path,
    relative_path: &str,
    must_exist: bool,
) -> Result<PathBuf, CoreError> {
    let normalized = validate_relative_path(relative_path, must_exist && relative_path.is_empty())?;
    let vault_root_canon =
        strip_verbatim_prefix(std::fs::canonicalize(canonical_vault_root).map_err(|err| {
            CoreError::new(
                ErrorCode::PermissionDenied,
                format!("vault root is no longer accessible: {err}"),
            )
        })?);

    if normalized.is_empty() {
        return Ok(vault_root_canon);
    }

    let mut current = vault_root_canon.clone();
    let components: Vec<&str> = normalized.split('/').collect();

    for (idx, seg) in components.iter().enumerate() {
        let is_last = idx + 1 == components.len();
        current.push(seg);

        match std::fs::symlink_metadata(&current) {
            Ok(meta) => {
                if is_reparse_or_symlink(&meta) {
                    let resolved = std::fs::canonicalize(&current).map_err(|_| {
                        CoreError::new(
                            ErrorCode::PermissionDenied,
                            "symlink or junction target cannot be verified within vault",
                        )
                    })?;
                    let stripped = strip_verbatim_prefix(resolved);
                    if !path_is_within_root(&stripped, &vault_root_canon) {
                        return Err(CoreError::new(
                            ErrorCode::PermissionDenied,
                            "refusing to follow symlink or junction outside vault root",
                        ));
                    }
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                if must_exist {
                    return Err(CoreError::new(
                        ErrorCode::NotFound,
                        format!("path not found: {normalized}"),
                    ));
                }
                // For new file creation, ensure nearest existing ancestor stays inside vault root.
                if let Some(parent) = current.parent()
                    && parent.exists()
                {
                    let parent_canon =
                        strip_verbatim_prefix(std::fs::canonicalize(parent).map_err(|e| {
                            CoreError::new(
                                ErrorCode::PermissionDenied,
                                format!("failed to verify parent directory: {e}"),
                            )
                        })?);
                    if !path_is_within_root(&parent_canon, &vault_root_canon) {
                        return Err(CoreError::new(
                            ErrorCode::PermissionDenied,
                            "target parent escapes vault boundary",
                        ));
                    }
                }
                if !is_last {
                    // Remaining intermediate directories don't exist yet; continue lexical check.
                    continue;
                }
            }
            Err(err) => {
                return Err(CoreError::new(
                    ErrorCode::SourceUnreadable,
                    format!("failed to inspect path metadata: {err}"),
                ));
            }
        }
    }

    if current.exists() {
        let final_canon =
            strip_verbatim_prefix(std::fs::canonicalize(&current).map_err(|err| {
                CoreError::new(
                    ErrorCode::PermissionDenied,
                    format!("failed to verify resolved target path: {err}"),
                )
            })?);
        if !path_is_within_root(&final_canon, &vault_root_canon) {
            return Err(CoreError::new(
                ErrorCode::PermissionDenied,
                "resolved target escapes vault root",
            ));
        }
        Ok(final_canon)
    } else {
        Ok(current)
    }
}

/// Returns true iff `candidate` is equal to or a descendant of `root` at the OS path-component level.
/// Prevents sibling prefix spoofing (`C:\Vault` vs `C:\Vault2`).
pub fn path_is_within_root(candidate: &Path, root: &Path) -> bool {
    let mut cand_iter = candidate.components();
    for root_comp in root.components() {
        let Some(cand_comp) = cand_iter.next() else {
            return false;
        };
        if !components_equal(root_comp, cand_comp) {
            return false;
        }
    }
    true
}

fn components_equal(a: Component<'_>, b: Component<'_>) -> bool {
    if cfg!(windows) {
        a.as_os_str()
            .to_string_lossy()
            .eq_ignore_ascii_case(&b.as_os_str().to_string_lossy())
    } else {
        a == b
    }
}

pub(crate) fn strip_verbatim_prefix(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        let s = path.to_string_lossy();
        if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{rest}"));
        }
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            return PathBuf::from(rest);
        }
    }
    path
}

pub(crate) fn is_reparse_or_symlink(meta: &std::fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_dangerous_windows_paths() {
        let bad = [
            "",
            "../secret.md",
            "notes/../../secret.md",
            r"C:\Windows\win.ini",
            r"\\server\share\note.md",
            r"\\?\C:\note.md",
            "note.md:hidden_stream",
            "CON.md",
            "notes/nul.txt",
            "notes/com1",
            "note.md ",
            "notes/trailing-space /file.md",
            "notes/trailing-dot./file.md",
            ".weftleaf/recovery/x.md",
            ".git/config",
        ];
        for p in bad {
            assert!(
                validate_relative_path(p, false).is_err(),
                "expected path `{p}` to be rejected"
            );
        }
    }

    #[test]
    fn accepts_chinese_spaces_and_nested_markdown_paths() {
        assert_eq!(
            validate_relative_path(r"项目笔记\2026 计划\架构设计.md", false).unwrap(),
            "项目笔记/2026 计划/架构设计.md"
        );
    }

    #[test]
    fn sibling_prefix_directory_is_not_within_root() {
        let root = Path::new(r"C:\Users\Alice\Vault");
        let sibling = Path::new(r"C:\Users\Alice\Vault2\secret.md");
        let child = Path::new(r"C:\Users\Alice\Vault\notes\ok.md");
        assert!(!path_is_within_root(sibling, root));
        assert!(path_is_within_root(child, root));
    }

    #[test]
    fn validate_vault_name_accepts_unicode_and_rejects_unsafe_names() {
        assert_eq!(validate_vault_name("我的笔记库").unwrap(), "我的笔记库");
        assert_eq!(
            validate_vault_name("  stm32 notes  ").unwrap(),
            "stm32 notes"
        );

        let bad = [
            "",
            "   ",
            ".",
            "..",
            "a/b",
            r"a\b",
            "C:notes",
            "CON",
            "nul.txt",
            "bad:name",
            "bad*name",
            "trailing.",
            ".weftleaf",
            ".git",
        ];
        for name in bad {
            assert!(
                validate_vault_name(name).is_err(),
                "expected vault name `{name}` to be rejected"
            );
        }
    }

    #[test]
    fn sanitize_managed_folder_name_always_produces_valid_vault_names() {
        let cases = [
            ("WeftLeaf", "WeftLeaf"),
            ("我的项目", "我的项目"),
            ("a/b:c*d?e", "a-b-c-d-e"),
            ("CON", "mem-CON"),
            ("nul.txt", "mem-nul.txt"),
            (".weftleaf", "weftleaf"),
            (".git", "git"),
            ("  trailing... ", "trailing"),
            ("   ...   ", "project"),
        ];
        for (raw, expected) in cases {
            let out = sanitize_managed_folder_name(raw, "project");
            assert_eq!(out, expected, "raw={raw}");
            assert!(
                validate_vault_name(&out).is_ok(),
                "sanitized name `{out}` from `{raw}` must pass validate_vault_name"
            );
        }
    }
}
