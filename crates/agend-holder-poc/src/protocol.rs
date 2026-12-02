//! Newline-delimited JSON for the holder POC (protocol 1.0 only).
//!
//! Adapted from suzuke/AgEnD crates/agend-core/src/protocol/holder.rs (Apache-2.0).
//! This crate keeps the 1.0 subset the POC spec names (`hello`, `spawn`,
//! `snapshot`, `subscribe`, `resize`, `key`, `shutdown`) and does not carry
//! TerminalControl, frames, history viewports, DaemonKey, or SpawnBound.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Longest request line, newline included. A longer line is `request_too_large`
/// and the connection closes.
pub const MAX_REQUEST_LINE: usize = 1 << 20;

pub const HELLO_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProtocolVersion {
    pub major: u32,
    pub minor: u32,
}

impl ProtocolVersion {
    pub const V1_0: Self = Self { major: 1, minor: 0 };

    pub fn is_supported(self) -> bool {
        self == Self::V1_0
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cursor {
    pub row: u16,
    pub col: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Request {
    Hello {
        versions: Vec<ProtocolVersion>,
    },
    Spawn {
        argv: Vec<String>,
        #[serde(default)]
        env: BTreeMap<String, String>,
        cwd: String,
        cols: u16,
        rows: u16,
    },
    Snapshot,
    Subscribe,
    Resize {
        cols: u16,
        rows: u16,
    },
    Key {
        name: String,
    },
    Shutdown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Response {
    Hello {
        selected: ProtocolVersion,
    },
    VersionMismatch {
        message: String,
    },
    Spawned {
        pid: u32,
    },
    Snapshot {
        screen: String,
        cursor: Cursor,
        cols: u16,
        rows: u16,
    },
    Subscribed,
    /// Live PTY bytes only. Reconnect uses [`Response::Snapshot`], never a replay.
    Output {
        bytes: String,
    },
    Exited {
        code: Option<i32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        signal: Option<String>,
    },
    Resized {
        cols: u16,
        rows: u16,
    },
    KeyOk {
        name: String,
    },
    ShuttingDown,
    Error {
        code: String,
        message: String,
    },
}

impl Response {
    pub fn error(code: &str, message: impl Into<String>) -> Self {
        Self::Error {
            code: code.to_string(),
            message: message.into(),
        }
    }
}

pub fn select_version(offered: &[ProtocolVersion]) -> Option<ProtocolVersion> {
    offered
        .iter()
        .copied()
        .find(|version| version.is_supported())
}

pub fn to_line(value: &impl Serialize) -> Result<Vec<u8>, String> {
    let mut line = serde_json::to_vec(value).map_err(|e| e.to_string())?;
    line.push(b'\n');
    Ok(line)
}

/// Bytes written to the PTY for an enumerated key. Anything else is refused.
pub fn key_bytes(name: &str) -> Option<&'static [u8]> {
    Some(match name {
        "esc" => b"\x1b",
        "enter" => b"\r",
        "up" => b"\x1b[A",
        "down" => b"\x1b[B",
        "right" => b"\x1b[C",
        "left" => b"\x1b[D",
        "digit1" => b"1",
        "digit2" => b"2",
        "digit3" => b"3",
        "y" => b"y",
        "n" => b"n",
        "ctrl_c" => b"\x03",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_one_point_zero_is_selected() {
        assert_eq!(
            select_version(&[
                ProtocolVersion { major: 2, minor: 0 },
                ProtocolVersion::V1_0
            ]),
            Some(ProtocolVersion::V1_0)
        );
        assert_eq!(
            select_version(&[ProtocolVersion { major: 2, minor: 0 }]),
            None
        );
        assert_eq!(
            select_version(&[ProtocolVersion { major: 1, minor: 1 }]),
            None
        );
    }

    #[test]
    fn enumerated_keys_are_stable_bytes() {
        assert_eq!(key_bytes("enter"), Some(b"\r".as_slice()));
        assert_eq!(key_bytes("ctrl_c"), Some(b"\x03".as_slice()));
        assert_eq!(key_bytes("esc"), Some(b"\x1b".as_slice()));
        assert_eq!(key_bytes("text"), None);
    }
}
