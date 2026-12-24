use super::entries::Entries;
use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PrepMode {
    Off,
    On,
    Verify,
}

impl PrepMode {
    pub(crate) fn read(switch: &baremetal_core::switches::Switch) -> Self {
        match switch.value().as_str() {
            "1" => Self::On,
            "verify" => Self::Verify,
            _ => Self::Off,
        }
    }
}

#[cold]
pub(super) fn entries<T>(entries: &Entries<T>, range: Range<usize>, f: impl FnMut(usize, &T)) {
    let (mut reference, mut candidate) = (Vec::new(), Vec::new());
    entries.walk(range.clone(), false, |i, v| reference.push((i, v)));
    entries.walk(range.clone(), true, |i, v| candidate.push((i, v)));
    compared(range, reference, candidate, f);
}

/// The walk by bits against the one by slots, whose visits are the ones made.
#[cold]
pub(super) fn entry_bits<T>(entries: &Entries<T>, range: Range<usize>, f: impl FnMut(usize, &T)) {
    let (mut reference, mut candidate) = (Vec::new(), Vec::new());
    entries.walk(range.clone(), false, |i, v| reference.push((i, v)));
    entries.walk_bits(range.clone(), |i, v| candidate.push((i, v)));
    compared(range, reference, candidate, f);
}

fn compared<'a, T>(range: Range<usize>, reference: Vec<(usize, &'a T)>, candidate: Vec<(usize, &'a T)>, mut f: impl FnMut(usize, &'a T)) {
    if !reference
        .iter()
        .zip(&candidate)
        .all(|(&(a, v), &(b, w))| a == b && std::ptr::eq(v, w))
        || reference.len() != candidate.len()
    {
        static MISMATCHES: AtomicU64 = AtomicU64::new(0);
        #[cfg(target_vendor = "apple")]
        baremetal_metal::frame_time::count(
            baremetal_metal::frame_time::Metric::EntriesPageLiveMismatch,
            1,
        );
        let mismatch = MISMATCHES.fetch_add(1, Relaxed) + 1;
        if mismatch <= 64 {
            tracing::warn!(
                mismatch,
                ?range,
                reference = reference.len(),
                candidate = candidate.len(),
                "descriptor entry page walk differed from the reference"
            );
        }
    }
    for (i, v) in reference {
        f(i, v);
    }
}
