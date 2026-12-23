//! A file or folder named `offline` in Documents opts out of every PC connection.
//! The decision is fixed before UIKit starts. Close the app before adding or removing the marker.

use std::io::ErrorKind;
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    Normal,
    Local,
    Unavailable(ErrorKind),
}

impl Mode {
    /// Fail closed if the marker cannot be checked, including when Documents itself is unavailable.
    pub(crate) fn at_launch(documents: Option<&Path>) -> Self {
        let Some(dir) = documents else {
            return Self::Unavailable(ErrorKind::NotFound);
        };
        match std::fs::symlink_metadata(dir.join("offline")) {
            Ok(_) => Self::Local,
            Err(e) if e.kind() == ErrorKind::NotFound && dir.is_dir() => Self::Normal,
            Err(e) => Self::Unavailable(e.kind()),
        }
    }

    /// Sync, settings, uploads and both live sources use this gate before creating a link.
    pub(crate) fn link_key(self, configured: Option<&str>) -> Option<[u8; 32]> {
        match self {
            Self::Normal => configured.and_then(crate::sync::key_from_hex),
            Self::Local | Self::Unavailable(_) => None,
        }
    }
}

/// The connected test profile can write a half-GiB trace and thousands of timing
/// records. Keep it intact on disk. A second marker lets a developer profile an
/// offline run without allowing a PC connection.
pub(crate) fn quiet(mode: Mode, profile_marker: bool) -> bool {
    mode == Mode::Local && !profile_marker
}

/// These diagnostics are enabled by presence, numeric value or a path. Remove them
/// from the process environment, since setting "0" still enables some of them.
pub(crate) const CAPTURES: &[&str] = &[
    "BAREMETAL_POOL_TRACE",
    "BAREMETAL_PASS_SPANS",
    "BAREMETAL_PASS_TIMING",
    "BAREMETAL_PASS_TIMING_BY_PROGRAM",
    "BAREMETAL_TRACE_FRAME_TIME",
    "BAREMETAL_TRACE_RESIDENCY",
    "BAREMETAL_TRACE_TITLE_LOCK",
    "BAREMETAL_TRACE_HELD_WRITES",
];

/// A sparse builder's .done file records the number of original bytes kept. This is an
/// advisory only. An unrecognised marker cannot establish that the pack is complete.
pub(crate) fn sparse_marker(text: &str) -> bool {
    let number = |field: &str| {
        let (_, rest) = text.split_once(field)?;
        let value = rest.trim_start().strip_prefix(':')?.trim_start();
        let end = value
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(value.len());
        value[..end].parse::<u64>().ok()
    };
    matches!((number("\"kept\""), number("\"original\"")), (Some(kept), Some(original)) if kept < original)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marker_disables_the_link_until_a_new_launch() {
        let dir = std::env::temp_dir().join(format!("bm-offline-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let marker = dir.join("offline");
        let key = "ab".repeat(32);
        let mode = || Mode::at_launch(Some(&dir));
        assert_eq!(mode().link_key(Some(&key)), Some([0xab; 32]));
        assert_eq!(mode().link_key(None), None);
        std::fs::write(&marker, []).unwrap();
        let local = mode();
        assert_eq!(local, Mode::Local);
        std::fs::remove_file(&marker).unwrap();
        assert_eq!(local.link_key(Some(&key)), None);
        assert_eq!(mode(), Mode::Normal);
        std::fs::create_dir(&marker).unwrap();
        assert_eq!(mode().link_key(Some(&key)), None);
        std::fs::remove_dir(&marker).unwrap();
        std::fs::remove_dir(&dir).unwrap();
        assert!(matches!(mode(), Mode::Unavailable(_)));
        assert_eq!(mode().link_key(Some(&key)), None);
        assert_eq!(Mode::at_launch(None).link_key(Some(&key)), None);
    }

    #[test]
    fn ordinary_offline_play_skips_recording_without_changing_link_policy() {
        assert!(quiet(Mode::Local, false));
        assert!(!quiet(Mode::Local, true));
        assert!(!quiet(Mode::Normal, false));
        assert!(!quiet(Mode::Normal, true));
        assert!(CAPTURES.contains(&"BAREMETAL_POOL_TRACE"));
        assert!(!CAPTURES.contains(&"BAREMETAL_TRACE_GPU_FAILS"));
        assert!(!CAPTURES.contains(&"BAREMETAL_FAULT_STACK"));
        assert!(Mode::Local.link_key(Some(&"aa".repeat(32))).is_none());
    }

    #[test]
    fn sparse_warning_uses_original_bytes_kept_instead_of_compressed_size() {
        assert!(sparse_marker(
            r#"{"boot":true, "original": 500, "kept":400}"#
        ));
        assert!(!sparse_marker(r#"{"kept":500,"pack":99,"original":500}"#));
        assert!(!sparse_marker(r#"{"post": {"verified": true}}"#));
        assert!(!sparse_marker(r#"{"kept": "bad", "original": 500}"#));
    }
}
