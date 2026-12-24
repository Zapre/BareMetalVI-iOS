//! `BAREMETAL_TABLE_REACH`: how much of a bound descriptor table a submission checks.
//!
//! The host checked at least 16 entries of every table, a floor from before the translator told how
//! long a program's tables are. Most of the title's tables are shorter, and it writes nearly every
//! draw one of its own: what follows in the ring is no part of the table, and was read, classified and
//! mirrored for nothing (a fifth of the entries of a recorded town frame). `declared`: a table is as
//! long as the stages declare it.
//!
//! Only where that is proven. `list::scan_dxil_info` finds every heap index a program takes a view at
//! and every read of the host's copy of the entries' words. If one may come from a table's address and
//! is no entry the scan can name, or lies past what is declared, or the scan does not understand the
//! program, the floor stays. An index made of other words names an entry of the title's own choice;
//! those are mirrored when the title writes them and by the scan for textures, as before.
//!
//! `check`: everything as without the switch, and the entries that `declared` would leave out are
//! counted, with those among them that this submission mirrors.
use super::host::{DescriptorBackend, NativeHost};
use super::list::{Binding, NativeHeap};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Mode {
    #[default]
    Floor,
    Declared,
    Check,
}

impl Mode {
    /// `declared` or `check`; anything else, and nothing: at least 16 entries.
    fn of(text: Option<&str>) -> Self {
        match text.map(str::trim) {
            Some("declared") => Self::Declared,
            Some("check") => Self::Check,
            _ => Self::Floor,
        }
    }
}

#[cfg(test)]
thread_local! {
    pub(super) static FORCED: std::cell::Cell<Option<Mode>> = const { std::cell::Cell::new(None) };
}

#[inline]
pub(super) fn mode() -> Mode {
    #[cfg(test)]
    if let Some(mode) = FORCED.get() {
        return mode;
    }
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| Mode::of(baremetal_core::switches::TABLE_REACH.var().ok().as_deref()))
}

/// The entries `binding`'s stages can read of the table at root `slot`, if that is proven.
#[inline]
pub(super) fn declared(binding: Option<&Binding>, slot: u8) -> Option<usize> {
    let declared = binding?.bake_meta().table_declared.as_ref()?;
    declared.get(usize::from(slot)).map(|&n| usize::from(n))
}

/// Whether an entry with no record now, whose last attempt was `pending`, must be cleared. The attempt
/// left what the slot showed before, and with fewer entries checked that may be older. Without the
/// switch such a slot is left alone.
#[inline]
pub(super) fn emptied(pending: Option<&([u8; 12], u64, u64)>) -> bool {
    pending.is_some_and(|p| p.0 != [0; 12]) && mode() == Mode::Declared
}

static LEFT_OUT: AtomicU64 = AtomicU64::new(0);
static STALE: AtomicU64 = AtomicU64::new(0);
static UNPROVEN: AtomicU64 = AtomicU64::new(0);

impl<B: DescriptorBackend> NativeHost<B> {
    /// Counts what `declared` would not check of entries `[at, end)`, bound at root `slot`.
    #[cold]
    pub(super) fn left_out(&self, heap: &NativeHeap<B>, slot: usize, at: usize, end: usize, binding: Option<&Binding>) {
        let Some(n) = u8::try_from(slot).ok().and_then(|slot| declared(binding, slot)) else {
            UNPROVEN.fetch_add(1, Relaxed);
            return;
        };
        let from = (at + n).min(end);
        let stale = (from..end).filter(|&i| {
            let record = self.entry_record(heap, i);
            record != [0; 12] && !self.shows_record(heap, i, &record)
        });
        STALE.fetch_add(stale.count() as u64, Relaxed);
        let before = LEFT_OUT.fetch_add((end - from) as u64, Relaxed);
        let all = before + (end - from) as u64;
        // At each doubling.
        if all.checked_ilog2() != before.checked_ilog2() && all >= 1 << 16 {
            tracing::info!(left_out = all, stale = STALE.load(Relaxed), unproven_tables = UNPROVEN.load(Relaxed),
                "table entries past what the shaders declare");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Mode;

    #[test]
    fn only_the_two_words_change_anything() {
        assert_eq!([Some(" declared "), Some("check"), Some("1"), None].map(Mode::of), [Mode::Declared, Mode::Check, Mode::Floor, Mode::Floor]);
    }
}
