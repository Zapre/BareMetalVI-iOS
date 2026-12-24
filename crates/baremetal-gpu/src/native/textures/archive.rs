//! With `BAREMETAL_TEXTURE_DROP_TOP_MIP=3,retained`: whether the format the title gives a texture is the one its
//! archive names. The host leaves levels off by the first ([`TextureInfo::dropped_levels`]); a pack without those levels
//! leaves them out by the second. Where they differ, the host shows a level the pack rebuilt from the one below.
//!
//! A storage read says what it wrote and where ([`wrote`]); a read of a texture ([`compare`]) looks up the pages it
//! shows. Both only take notes and count: nothing here changes a picture. The log has the first differences and, at the
//! 1st, 2nd, 4th, ... texture, the totals.
//!
//! shortcut: a page counts as the archive's until another storage read lands in it, so one the title filled itself since
//! then is compared with an old note. That can only make the count of differences too high.
use super::*;
use std::sync::Mutex;

/// A page of the notes: what the finer levels of a large texture are aligned to.
const PAGE: usize = 64 << 10;
/// Writes that wait for the next texture read at most.
const WAITING: usize = 1 << 16;
/// Differences the log names one by one.
const NAMED: u64 = 32;

/// What a storage read wrote.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wrote {
    /// Something else than a stream of a texture archive.
    Other,
    /// A stream of a texture of this DXGI format, as the archive has it.
    Level(u32),
    /// The same, of a level the pack lacks: the level below, blown up.
    Rebuilt(u32),
    /// The same, not written: a level that is never shown.
    Nothing(u32),
}

impl Wrote {
    /// A read of `len` bytes that gave `written` (`None`: it failed), from a stream of a texture archive: its format
    /// there, and whether the pack rebuilds it. A stream that is never shown is answered with a few bytes.
    pub fn of(stream: Option<(u32, bool)>, len: usize, written: Option<usize>) -> Self {
        match (stream, written) {
            (Some((format, _)), Some(n)) if n < len.min(4096) => Self::Nothing(format),
            (Some((format, true)), Some(_)) => Self::Rebuilt(format),
            (Some((format, false)), Some(_)) => Self::Level(format),
            _ => Self::Other,
        }
    }
}

/// Totals since the start.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Totals {
    /// Reads of textures that notes were found for, and that none were found for.
    compared: u64,
    unknown: u64,
    /// The title's format is not the archive's; and one of the two is a [`data_map`]'s, the other not.
    other_format: u64,
    other_rule: u64,
    /// A level shown is one the pack rebuilt, or one it did not write (the memory's old bytes).
    rebuilt_shown: u64,
    old_shown: u64,
    /// Streams answered with a rebuilt level, and streams whose place in the pools was not found.
    rebuilt_streams: u64,
    lost_streams: u64,
}

#[derive(Default)]
struct Notes {
    waiting: Vec<(usize, usize, Wrote)>,
    /// By pool and page.
    pages: FastMap<(usize, usize), Wrote>,
    totals: Totals,
}

static NOTES: Mutex<Option<Notes>> = Mutex::new(None);

/// Whether anyone wants to know ([`wrote`] does nothing else).
pub fn on() -> bool {
    retained::setting().0 >= 3
}

/// A storage read wrote `len` bytes at `address`, a title address or one in a pool's own mapping.
pub fn wrote(address: usize, len: usize, what: Wrote) {
    if on() {
        NOTES.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_default().wrote(address, len, what);
    }
}

/// The writes no texture read has looked at yet, oldest first (for checks).
pub fn waiting() -> Vec<(usize, usize, Wrote)> {
    NOTES.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|n| n.waiting.clone()).unwrap_or_default()
}

/// `job` is about to be read: compares its format with the notes over the bytes it shows.
pub(super) fn compare(job: &Job) {
    let side = job.layout.desc.width.max(job.layout.desc.height);
    // Only block-compressed textures that have a level above the ones data maps show.
    if !on() || side <= shrink::TAIL_SIDE || !(70..=99).contains(&job.format) || job.size < PAGE {
        return;
    }
    let mut notes = NOTES.lock().unwrap_or_else(|e| e.into_inner());
    let notes = notes.get_or_insert_default();
    notes.place(&job.pools);
    notes.compare(&job.pools, job.memory, job.read_size, job.format, side);
}

impl Notes {
    fn wrote(&mut self, address: usize, len: usize, what: Wrote) {
        if self.waiting.len() == WAITING {
            self.totals.lost_streams += 1;
            return;
        }
        self.waiting.push((address, len, what));
        self.totals.rebuilt_streams += u64::from(matches!(what, Wrote::Rebuilt(_)));
    }

    /// Finds the pages of the writes that wait. Those left when the pool table is busy wait on.
    fn place(&mut self, pools: &PoolTable) {
        let waiting = std::mem::take(&mut self.waiting);
        for (i, &(address, len, what)) in waiting.iter().enumerate() {
            let mut found = false;
            let mut at = address;
            while at < address + len {
                match pools.try_resolve(at as u64) {
                    None => {
                        self.waiting = waiting[i..].to_vec();
                        return;
                    }
                    Some(None) => {}
                    Some(Some((pool, offset))) => {
                        found = true;
                        let page = (pool.id, offset as usize / PAGE);
                        if what == Wrote::Other {
                            self.pages.remove(&page);
                        } else {
                            self.pages.insert(page, what);
                        }
                    }
                }
                at = (at / PAGE + 1) * PAGE;
            }
            self.totals.lost_streams += u64::from(!found);
        }
    }

    fn compare(&mut self, pools: &PoolTable, memory: usize, shown: usize, format: u32, side: u32) {
        let (mut archive, mut rebuilt, mut old) = (None, false, false);
        for at in (memory..memory + shown).step_by(PAGE) {
            let Some(Some((pool, offset))) = pools.try_resolve(at as u64) else { continue };
            match self.pages.get(&(pool.id, offset as usize / PAGE)) {
                None | Some(Wrote::Other) => {}
                Some(&Wrote::Level(f)) => archive = Some(f),
                Some(&Wrote::Rebuilt(f)) => (archive, rebuilt) = (Some(f), true),
                Some(&Wrote::Nothing(f)) => (archive, old) = (Some(f), true),
            }
        }
        let t = &mut self.totals;
        let Some(archive) = archive else {
            t.unknown += 1;
            return;
        };
        t.compared += 1;
        t.rebuilt_shown += u64::from(rebuilt);
        t.old_shown += u64::from(old);
        if archive != format {
            t.other_format += 1;
            t.other_rule += u64::from(data_map(archive) != data_map(format));
            if t.other_format <= NAMED {
                tracing::info!(title = format, archive, side, rebuilt, "textures: the title's format is not the archive's");
            }
        }
        if t.compared.is_power_of_two() {
            tracing::info!(totals = ?*t, "textures: the title's formats against the archives' so far (3,retained)");
        }
    }
}

#[cfg(test)]
#[path = "archive_tests.rs"]
mod tests;
