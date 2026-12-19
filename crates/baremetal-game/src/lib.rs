//! Everything specific to the title: its container formats, build
//! identities, and the hooks we place in its code (located by per-build
//! offsets or byte-pattern signatures). What may and may not be stored here
//! is defined in docs/asset-policy.md.

pub mod cityhash;
pub mod pipelines;
pub mod sgd5;
pub mod shaderpack;

/// A specific build of the title's executable we know how to run.
#[derive(Debug, Clone, Copy)]
pub struct KnownBuild {
    /// Our own label, e.g. "1.0.0 retail".
    pub label: &'static str,
    /// BLAKE3 of the original executable, hex.
    pub blake3: &'static str,
    /// RPF9 archive the title needs during startup, relative to its executable.
    pub startup_archive: &'static str,
    /// Read-only description of the build's title-screen engagement state.
    pub engagement_menu: Option<EngagementMenu>,
    /// Turns off the title's hang watchdog (`BAREMETAL_NO_HANG_WATCHDOG=1`):
    /// once a second it crashes the title on purpose if a registered
    /// thread's heartbeat is older than its limit, or the main thread has
    /// not finished a frame for 30 checks, which a world load streamed from
    /// slow storage and the first world frames outlast (#135).
    pub hang_watchdog: &'static [CodePatch],
    /// Fixes of the title's own bugs, applied to the lift's input when asked for
    /// (`tools/lift-win`'s `lift_input --title-fixes`): each a change of the same length, made only
    /// where its original bytes are found.
    pub title_fixes: &'static [TitleFix],
}

/// A fix of one of the title's own bugs: what it is, and its bytes.
#[derive(Debug, Clone, Copy)]
pub struct TitleFix {
    pub what: &'static str,
    pub patch: CodePatch,
}

#[derive(Debug, Clone, Copy)]
pub struct EngagementMenu {
    pub event_hub_rva: usize,
    pub event_id: u32,
    pub callback_rva: usize,
}

impl EngagementMenu {
    /// The account-picker callback is registered when the start screen becomes interactive.
    pub fn is_engaged(self, base: usize, mut read_pointer: impl FnMut(usize) -> Option<usize>) -> bool {
        let Some(hub) = base
            .checked_add(self.event_hub_rva)
            .and_then(&mut read_pointer)
            .filter(|address| *address != 0)
        else {
            return false;
        };
        let Some(callback) = base.checked_add(self.callback_rva) else {
            return false;
        };
        // The event map uses event ID modulo bucket count. Its nodes hold the
        // event ID, a listener list, and the next node in the same bucket.
        let Some(buckets) = hub.checked_add(0x20).and_then(&mut read_pointer) else {
            return false;
        };
        let count = hub.checked_add(0x28).and_then(&mut read_pointer).unwrap_or(0) as u32;
        if buckets == 0 || count == 0 {
            return false;
        }
        let offset = (self.event_id % count) as usize * size_of::<usize>();
        let mut node = buckets
            .checked_add(offset)
            .and_then(&mut read_pointer);
        // Bound both walks in case the title changes a list while it is being read.
        let mut listener = None;
        for _ in 0..256 {
            let Some(current) = node.filter(|address| *address != 0) else {
                break;
            };
            if read_pointer(current).map(|key| key as u32) == Some(self.event_id) {
                listener = current.checked_add(0x8).and_then(&mut read_pointer);
                break;
            }
            node = current
                .checked_add(0x28)
                .and_then(&mut read_pointer)
                .filter(|next| *next != current);
        }
        for _ in 0..256 {
            let Some(current) = listener.filter(|address| *address != 0) else {
                break;
            };
            if current
                .checked_add(0x8)
                .and_then(&mut read_pointer)
                == Some(callback)
            {
                return true;
            }
            listener = current
                .checked_add(0x10)
                .and_then(&mut read_pointer)
                .filter(|next| *next != current);
        }
        false
    }
}

/// Bytes to replace at an RVA of the mapped image, applied only where the
/// original bytes are found there.
#[derive(Debug, Clone, Copy)]
pub struct CodePatch {
    pub rva: u32,
    pub original: &'static [u8],
    pub replacement: &'static [u8],
}

/// Executables identified from a local package.
pub const KNOWN_BUILDS: &[KnownBuild] = &[KnownBuild {
    label: "Series 1.0.2.1",
    blake3: "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93",
    startup_archive: "appdata0.rpf",
    engagement_menu: Some(EngagementMenu {
        event_hub_rva: 0x7f00518,
        event_id: 0xe,
        callback_rva: 0x2355ef0,
    }),
    // Each jump to the crash path made a two-byte NOP: after the heartbeat
    // comparison, and where each of the loop's two forms counts down its
    // 30 checks without a finished frame.
    hang_watchdog: &[
        CodePatch {
            rva: 0x2215bdc,
            original: &[0x73, 0x2e],
            replacement: &[0x66, 0x90],
        },
        CodePatch {
            rva: 0x2215c70,
            original: &[0x74, 0x04],
            replacement: &[0x66, 0x90],
        },
        CodePatch {
            rva: 0x2215d84,
            original: &[0x74, 0x04],
            replacement: &[0x66, 0x90],
        },
    ],
    // Two bugs found by larpcity/larp (#211, #709) and carried by VODKA (GPL-3.0-or-later); the
    // code around each site was checked against this build's executable.
    title_fixes: &[
        // The audio mixer's update (+0x5267720) takes the mixer's lock first (the call to +0x4b40).
        // When the mixer has no output (its dword at +0x52c is 0), the branch here leaves through a
        // bare epilogue that never releases that lock, so the mixer's next update waits on it for
        // good. The branch now goes to the normal exit, which restores the same registers and
        // tail-calls the unlock (+0x4d9dab0) with the mixer in rcx: the jump's rel32 0x5ae becomes 0x532.
        TitleFix {
            what: "audio mixer unlock",
            patch: CodePatch {
                rva: 0x5267747,
                original: &[0x0f, 0x84, 0xae, 0x05, 0x00, 0x00],
                replacement: &[0x0f, 0x84, 0x32, 0x05, 0x00, 0x00],
            },
        },
        // The 16-bit range allocator's free-node test (+0xad52d0) refuses a node index equal to the
        // first of the two list heads the initializer reserves at the end of the node table. Two
        // workers can race through the allocator's size check, and a stale link of 0xffff can then
        // pass the test and reach a merge that scales it into an address far past the table. `je`
        // becomes `jbe`: every index at or above the first head is refused, 0xffff included. (VODKA
        // also serializes the allocator's slot code with a detour; that needs a hook.)
        TitleFix {
            what: "range allocator free-node test",
            patch: CodePatch {
                rva: 0xad52db,
                original: &[0x66, 0x39, 0x0d, 0x4e, 0x9d, 0x5b, 0x08, 0x74, 0x0a],
                replacement: &[0x66, 0x39, 0x0d, 0x4e, 0x9d, 0x5b, 0x08, 0x76, 0x0a],
            },
        },
    ],
}];

/// Looks up a build by the BLAKE3 hash of its executable.
pub fn identify(blake3_hex: &str) -> Option<&'static KnownBuild> {
    KNOWN_BUILDS
        .iter()
        .find(|b| b.blake3.eq_ignore_ascii_case(blake3_hex))
}

#[cfg(test)]
mod tests {
    use super::EngagementMenu;

    #[test]
    fn engagement_requires_the_menu_state_to_be_registered() {
        let menu = EngagementMenu {
            event_hub_rva: 0x100,
            event_id: 0xe,
            callback_rva: 0x200,
        };
        let mut memory = std::collections::HashMap::from([
            (0x1100, 0x2000), // relocated image to hub
            (0x2020, 0x2800), // event bucket array
            (0x2028, 8),
            (0x2830, 0x3100), // bucket 6, shared by event 6 and event 14
            (0x3100, 0x6),
            (0x3128, 0x3200),
            (0x3200, 0xe),
            (0x3208, 0x4000), // start event points to a different listener
            (0x4008, 0x1300),
            (0x4010, 0x4000), // interrupted, cyclic list
            (0x5008, 0x1200), // menu callback exists but is not listening yet
        ]);
        assert!(!menu.is_engaged(0x1000, |address| memory.get(&address).copied()));
        memory.insert(0x4010, 0x5000);
        assert!(menu.is_engaged(0x1000, |address| memory.get(&address).copied()));
    }
}
