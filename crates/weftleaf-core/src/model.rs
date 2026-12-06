use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::error::{CoreError, ErrorCode};

macro_rules! define_uuid_id {
    ($name:ident) => {
        #[derive(
            Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
        )]
        #[serde(transparent)]
        pub struct $name(Uuid);

        impl $name {
            pub fn new() -> Self {
                Self(Uuid::new_v4())
            }

            pub const fn from_uuid(id: Uuid) -> Self {
                Self(id)
            }

            pub const fn as_uuid(&self) -> Uuid {
                self.0
            }
        }

        impl Default for $name {
            fn default() -> Self {
                Self::new()
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}", self.0)
            }
        }

        impl FromStr for $name {
            type Err = CoreError;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                Uuid::parse_str(s).map(Self).map_err(|err| {
                    CoreError::new(
                        ErrorCode::InvalidPath,
                        format!("invalid {}: {err}", stringify!($name)),
                    )
                })
            }
        }
    };
}

define_uuid_id!(VaultId);
define_uuid_id!(SourceId);
define_uuid_id!(OperationId);
define_uuid_id!(RequestId);
define_uuid_id!(DaemonInstanceId);
define_uuid_id!(ProjectId);
define_uuid_id!(ClientId);
define_uuid_id!(MemoryId);
define_uuid_id!(ActivityId);
define_uuid_id!(SnapshotId);

/// Content revision computed from raw file bytes using BLAKE3 with algorithm prefix (`b3:<64-hex>`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SourceRevision(String);

impl SourceRevision {
    pub const PREFIX: &'static str = "b3:";

    pub fn from_bytes(bytes: &[u8]) -> Self {
        let hash = blake3::hash(bytes);
        Self(format!("{}{}", Self::PREFIX, hash.to_hex()))
    }

    pub fn parse(raw: impl Into<String>) -> Result<Self, CoreError> {
        let s = raw.into();
        let Some(hex) = s.strip_prefix(Self::PREFIX) else {
            return Err(CoreError::new(
                ErrorCode::InvalidPath,
                "revision must begin with `b3:`",
            ));
        };
        if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(CoreError::new(
                ErrorCode::InvalidPath,
                "revision digest must be 64 hexadecimal characters",
            ));
        }
        Ok(Self(s))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for SourceRevision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Monotonically increasing revision counter scoped to a single editing buffer session.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
#[serde(transparent)]
pub struct BufferRevision(u64);

impl BufferRevision {
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    pub const fn value(self) -> u64 {
        self.0
    }

    pub const fn next(self) -> Self {
        Self(self.0.saturating_add(1))
    }
}

impl fmt::Display for BufferRevision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Freshness state of derived indexes, strictly separate from source file revision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IndexState {
    Ready,
    Indexing,
    Stale,
    Unavailable,
}

impl fmt::Display for IndexState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let label = match self {
            Self::Ready => "ready",
            Self::Indexing => "indexing",
            Self::Stale => "stale",
            Self::Unavailable => "unavailable",
        };
        f.write_str(label)
    }
}

/// Line ending style observed in a UTF-8 Markdown file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LineEnding {
    Lf,
    Crlf,
    Mixed,
    None,
}

impl LineEnding {
    pub fn label(self) -> &'static str {
        match self {
            Self::Lf => "LF",
            Self::Crlf => "CRLF",
            Self::Mixed => "Mixed",
            Self::None => "Single line",
        }
    }
}

/// Encoding and newline metadata detected when loading a UTF-8 file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextEncodingInfo {
    pub has_utf8_bom: bool,
    pub line_ending: LineEnding,
    pub trailing_newline: bool,
}

impl Default for TextEncodingInfo {
    fn default() -> Self {
        Self {
            has_utf8_bom: false,
            line_ending: LineEnding::Lf,
            trailing_newline: true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_revision_validates_blake3_format() {
        let rev = SourceRevision::from_bytes(b"# Weftleaf\n");
        assert!(rev.as_str().starts_with("b3:"));
        assert_eq!(rev.as_str().len(), 67);
        assert_eq!(SourceRevision::parse(rev.as_str()).unwrap(), rev);
        assert!(SourceRevision::parse("sha256:abc").is_err());
        assert!(SourceRevision::parse("b3:1234").is_err());
    }
}
