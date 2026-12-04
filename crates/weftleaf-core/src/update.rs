use std::cmp::Ordering;
use std::fmt;

use serde::{Deserialize, Serialize};

/// When Weftleaf checks for, downloads, and installs software updates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutoUpdateMode {
    /// Check in background, download automatically, and apply when the app exits.
    #[default]
    AutoInstallOnExit,
    /// Check in background, download automatically, and apply only when the user restarts to update.
    AutoInstallOnRestart,
    /// Check in background and notify the user before downloading.
    AskBeforeDownload,
    /// Never check automatically; only check when the user explicitly requests it.
    ManualOnly,
}

impl AutoUpdateMode {
    pub const ALL: &'static [Self] = &[
        Self::AutoInstallOnExit,
        Self::AutoInstallOnRestart,
        Self::AskBeforeDownload,
        Self::ManualOnly,
    ];

    pub fn from_config_str(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto_install_on_restart" => Self::AutoInstallOnRestart,
            "ask_before_download" => Self::AskBeforeDownload,
            "manual_only" | "off" | "disabled" => Self::ManualOnly,
            _ => Self::AutoInstallOnExit,
        }
    }

    pub const fn as_config_str(self) -> &'static str {
        match self {
            Self::AutoInstallOnExit => "auto_install_on_exit",
            Self::AutoInstallOnRestart => "auto_install_on_restart",
            Self::AskBeforeDownload => "ask_before_download",
            Self::ManualOnly => "manual_only",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::AutoInstallOnExit => "自动下载，退出时安装",
            Self::AutoInstallOnRestart => "自动下载，重启时安装",
            Self::AskBeforeDownload => "下载前询问",
            Self::ManualOnly => "关闭：仅在我要求时检查",
        }
    }

    pub const fn allows_background_check(self) -> bool {
        !matches!(self, Self::ManualOnly)
    }

    pub const fn auto_downloads(self) -> bool {
        matches!(self, Self::AutoInstallOnExit | Self::AutoInstallOnRestart)
    }

    pub const fn installs_on_exit(self) -> bool {
        matches!(self, Self::AutoInstallOnExit)
    }
}

/// Preferred route for downloading release packages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateDownloadSource {
    /// Prefer faster available route when verified by official SHA-256 digest, falling back to GitHub.
    #[default]
    Auto,
    /// Always download directly from official GitHub Releases.
    Github,
    /// Prefer acceleration mirrors first, falling back to GitHub when unreachable or checksum fails.
    Mirror,
}

impl UpdateDownloadSource {
    pub const ALL: &'static [Self] = &[Self::Auto, Self::Github, Self::Mirror];

    pub fn from_config_str(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "github" | "official" => Self::Github,
            "mirror" | "accelerated" => Self::Mirror,
            _ => Self::Auto,
        }
    }

    pub const fn as_config_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Github => "github",
            Self::Mirror => "mirror",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Auto => "自动",
            Self::Github => "GitHub 官方源",
            Self::Mirror => "加速镜像（失败退回 GitHub）",
        }
    }
}

/// SemVer 2.0.0 version number used to compare local and published Weftleaf releases.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppVersion {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre_release: Vec<PreReleaseId>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreReleaseId {
    Numeric(u64),
    AlphaNumeric(String),
}

impl Ord for PreReleaseId {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Numeric(a), Self::Numeric(b)) => a.cmp(b),
            (Self::Numeric(_), Self::AlphaNumeric(_)) => Ordering::Less,
            (Self::AlphaNumeric(_), Self::Numeric(_)) => Ordering::Greater,
            (Self::AlphaNumeric(a), Self::AlphaNumeric(b)) => a.cmp(b),
        }
    }
}

impl PartialOrd for PreReleaseId {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl AppVersion {
    /// Parses tags such as `0.1.0`, `v0.2.3`, `v1.0.0-rc.1`, or `0.3.0+20261204`.
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        let without_v = trimmed
            .strip_prefix('v')
            .or_else(|| trimmed.strip_prefix('V'))
            .unwrap_or(trimmed);
        let without_build = without_v
            .split_once('+')
            .map_or(without_v, |(core, _)| core);
        let (core, pre_raw) = match without_build.split_once('-') {
            Some((core, pre)) => (core, Some(pre)),
            None => (without_build, None),
        };

        let mut parts = core.split('.');
        let major = parse_non_empty_u64(parts.next()?)?;
        let minor = parse_non_empty_u64(parts.next()?)?;
        let patch = match parts.next() {
            Some(part) => parse_non_empty_u64(part)?,
            None => 0,
        };
        if parts.next().is_some() {
            return None;
        }

        let mut pre_release = Vec::new();
        if let Some(pre) = pre_raw {
            if pre.is_empty() {
                return None;
            }
            for seg in pre.split('.') {
                if seg.is_empty() {
                    return None;
                }
                if seg.bytes().all(|b| b.is_ascii_digit()) {
                    pre_release.push(PreReleaseId::Numeric(seg.parse::<u64>().ok()?));
                } else if seg.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
                    pre_release.push(PreReleaseId::AlphaNumeric(seg.to_string()));
                } else {
                    return None;
                }
            }
        }

        Some(Self {
            major,
            minor,
            patch,
            pre_release,
        })
    }

    /// Returns `true` when `self` is strictly newer than `other`.
    pub fn is_newer_than(&self, other: &Self) -> bool {
        self > other
    }
}

fn parse_non_empty_u64(segment: &str) -> Option<u64> {
    if segment.is_empty() || !segment.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    segment.parse::<u64>().ok()
}

impl Ord for AppVersion {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(
                || match (self.pre_release.is_empty(), other.pre_release.is_empty()) {
                    (true, true) => Ordering::Equal,
                    (true, false) => Ordering::Greater,
                    (false, true) => Ordering::Less,
                    (false, false) => self.pre_release.cmp(&other.pre_release),
                },
            )
    }
}

impl PartialOrd for AppVersion {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for AppVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if !self.pre_release.is_empty() {
            f.write_str("-")?;
            for (idx, seg) in self.pre_release.iter().enumerate() {
                if idx > 0 {
                    f.write_str(".")?;
                }
                match seg {
                    PreReleaseId::Numeric(n) => write!(f, "{n}")?,
                    PreReleaseId::AlphaNumeric(s) => f.write_str(s)?,
                }
            }
        }
        Ok(())
    }
}

/// Formats the last update-check timestamp into a compact Chinese relative string.
pub fn format_relative_check_time(
    last_checked_unix_secs: Option<u64>,
    now_unix_secs: u64,
) -> String {
    let Some(last) = last_checked_unix_secs else {
        return "上次检查：尚未检查".to_string();
    };
    let elapsed = now_unix_secs.saturating_sub(last);
    if elapsed < 60 {
        "上次检查：刚刚".to_string()
    } else if elapsed < 3_600 {
        format!("上次检查：{} 分钟前", elapsed / 60)
    } else if elapsed < 86_400 {
        format!("上次检查：{} 小时前", elapsed / 3_600)
    } else {
        format!("上次检查：{} 天前", elapsed / 86_400)
    }
}

/// Formats download byte counts concisely for update progress display.
pub fn format_transfer_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

    let b = bytes as f64;
    if b >= GIB {
        format!("{:.2} GB", b / GIB)
    } else if b >= MIB {
        format!("{:.1} MB", b / MIB)
    } else if b >= KIB {
        format!("{:.0} KB", b / KIB)
    } else {
        format!("{bytes} B")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_orders_semver_versions_accurately() {
        let v010 = AppVersion::parse("0.1.0").unwrap();
        let v011 = AppVersion::parse("v0.1.1").unwrap();
        let v020_alpha = AppVersion::parse("v0.2.0-alpha.1").unwrap();
        let v020_beta = AppVersion::parse("v0.2.0-beta.2+build.9").unwrap();
        let v020 = AppVersion::parse("V0.2.0").unwrap();
        let v0100 = AppVersion::parse("v0.10.0").unwrap();

        assert!(v011.is_newer_than(&v010));
        assert!(v020_alpha.is_newer_than(&v011));
        assert!(v020_beta.is_newer_than(&v020_alpha));
        assert!(v020.is_newer_than(&v020_beta));
        assert!(v0100.is_newer_than(&v020));
        assert!(!v010.is_newer_than(&v010));
        assert_eq!(v020_beta.to_string(), "0.2.0-beta.2");

        assert!(AppVersion::parse("").is_none());
        assert!(AppVersion::parse("v1").is_none());
        assert!(AppVersion::parse("v1.2.3.4").is_none());
        assert!(AppVersion::parse("v1.2.x").is_none());
        assert!(AppVersion::parse("v1.2.3-").is_none());
    }

    #[test]
    fn formats_relative_check_times_and_transfer_sizes() {
        assert_eq!(format_relative_check_time(None, 1000), "上次检查：尚未检查");
        assert_eq!(
            format_relative_check_time(Some(970), 1000),
            "上次检查：刚刚"
        );
        assert_eq!(
            format_relative_check_time(Some(1000), 1000 + 44 * 60),
            "上次检查：44 分钟前"
        );
        assert_eq!(
            format_relative_check_time(Some(1000), 1000 + 3 * 3600),
            "上次检查：3 小时前"
        );
        assert_eq!(
            format_relative_check_time(Some(1000), 1000 + 2 * 86400),
            "上次检查：2 天前"
        );
        // Clock skew in the future clamps safely to "刚刚".
        assert_eq!(
            format_relative_check_time(Some(2000), 1000),
            "上次检查：刚刚"
        );

        assert_eq!(format_transfer_bytes(512), "512 B");
        assert_eq!(format_transfer_bytes(24 * 1024), "24 KB");
        assert_eq!(format_transfer_bytes(15 * 1024 * 1024), "15.0 MB");
    }

    #[test]
    fn normalizes_update_policies_and_download_sources() {
        assert_eq!(
            AutoUpdateMode::from_config_str("AUTO_INSTALL_ON_RESTART"),
            AutoUpdateMode::AutoInstallOnRestart
        );
        assert_eq!(
            AutoUpdateMode::from_config_str("ask_before_download"),
            AutoUpdateMode::AskBeforeDownload
        );
        assert_eq!(
            AutoUpdateMode::from_config_str("manual_only"),
            AutoUpdateMode::ManualOnly
        );
        assert_eq!(
            AutoUpdateMode::from_config_str("unknown"),
            AutoUpdateMode::AutoInstallOnExit
        );

        assert!(AutoUpdateMode::AutoInstallOnExit.allows_background_check());
        assert!(AutoUpdateMode::AutoInstallOnExit.auto_downloads());
        assert!(AutoUpdateMode::AutoInstallOnExit.installs_on_exit());
        assert!(AutoUpdateMode::AutoInstallOnRestart.auto_downloads());
        assert!(!AutoUpdateMode::AutoInstallOnRestart.installs_on_exit());
        assert!(AutoUpdateMode::AskBeforeDownload.allows_background_check());
        assert!(!AutoUpdateMode::AskBeforeDownload.auto_downloads());
        assert!(!AutoUpdateMode::ManualOnly.allows_background_check());

        assert_eq!(
            UpdateDownloadSource::from_config_str("github"),
            UpdateDownloadSource::Github
        );
        assert_eq!(
            UpdateDownloadSource::from_config_str("mirror"),
            UpdateDownloadSource::Mirror
        );
        assert_eq!(
            UpdateDownloadSource::from_config_str("anything-else"),
            UpdateDownloadSource::Auto
        );
    }
}
