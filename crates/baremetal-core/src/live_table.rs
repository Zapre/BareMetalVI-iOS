//! Names for the numbers a tool attached to the running app reads.
//!
//! The counters that say how a run goes (frames presented, draws, dispatches) have no names in the
//! linked program, for the linker merges them, and their places move with every build. Each is
//! entered here under a name instead (`baremetal-gpu`'s `live_names`), and the log says once where
//! [`TABLE`] lies (`live table at 0x...`); a tool that can read the process's memory finds the rest
//! from there. The app itself never reads the table, and entering a number costs a few stores, once.

use std::sync::atomic::Ordering::{Acquire, Relaxed, Release};
use std::sync::atomic::{AtomicU64, AtomicUsize};

/// The first bytes of [`TABLE`], so that a tool can tell it has the right place.
pub const MARK: [u8; 16] = *b"baremetal live 1";
/// The most names.
const ROWS: usize = 16;

/// A name of up to 16 letters and the address it stands for, 0 while the row is free.
#[repr(C)]
struct Row {
    name: [AtomicU64; 2],
    at: AtomicUsize,
}

/// [`MARK`], the number of rows in use, then the rows.
#[repr(C)]
pub struct Table {
    mark: [u8; 16],
    used: AtomicUsize,
    rows: [Row; ROWS],
}

pub static TABLE: Table = Table::new();

impl Table {
    const fn new() -> Self {
        const FREE: Row = Row {
            name: [const { AtomicU64::new(0) }; 2],
            at: AtomicUsize::new(0),
        };
        Table {
            mark: MARK,
            used: AtomicUsize::new(0),
            rows: [FREE; ROWS],
        }
    }

    /// Enters `what` under `name`. False if the name is too long or the table is full.
    fn enter<T: Sync>(&self, name: &str, what: &'static T) -> bool {
        let mut letters = [0; 16];
        let Some(room) = letters.get_mut(..name.len()) else {
            return false;
        };
        room.copy_from_slice(name.as_bytes());
        // A row is taken first and shown by its address last, so a reader never sees half of one.
        let Ok(i) = self.used.fetch_update(Relaxed, Relaxed, |n| (n < ROWS).then_some(n + 1)) else {
            return false;
        };
        for (word, bytes) in self.rows[i].name.iter().zip(letters.chunks_exact(8)) {
            word.store(u64::from_le_bytes(bytes.try_into().expect("8 bytes")), Relaxed);
        }
        self.rows[i].at.store(std::ptr::from_ref(what) as usize, Release);
        true
    }

    /// The rows as a tool reads them.
    pub fn read(&self) -> Vec<(String, usize)> {
        let rows = self.rows.iter().map(|row| (row.at.load(Acquire), row));
        rows.filter(|(at, _)| *at != 0)
            .map(|(at, row)| {
                let letters: Vec<u8> = row.name.iter().flat_map(|w| w.load(Relaxed).to_le_bytes()).collect();
                (String::from_utf8_lossy(&letters).trim_end_matches('\0').to_owned(), at)
            })
            .collect()
    }
}

/// Enters `place` in [`TABLE`] under `name`: a counter, or something a tool knows the look of.
/// False if there is no room for it.
pub fn enter<T: Sync>(name: &str, place: &'static T) -> bool {
    TABLE.enter(name, place)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the tool on the PC does: it has the table's address and reads bytes.
    fn as_the_tool_reads(table: &Table) -> Vec<(String, u64)> {
        let base = std::ptr::from_ref(table).cast::<u8>();
        // SAFETY: inside `table`, which lives through the call.
        let bytes = unsafe { std::slice::from_raw_parts(base, size_of::<Table>()) };
        assert_eq!(bytes[..16], *b"baremetal live 1");
        let word = |at: usize| u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap());
        (0..word(16) as usize)
            .map(|i| {
                let at = 24 + 24 * i;
                let name = String::from_utf8(bytes[at..at + 16].to_vec()).unwrap();
                // SAFETY: every address in the test's table is a static counter.
                let number = unsafe { &*(word(at + 16) as usize as *const AtomicU64) };
                (name.trim_end_matches('\0').to_owned(), number.load(Relaxed))
            })
            .collect()
    }

    #[test]
    fn a_tool_finds_every_number_by_its_name() {
        static FRAMES: AtomicU64 = AtomicU64::new(41);
        static LONG: AtomicU64 = AtomicU64::new(7);
        static TABLE: Table = Table::new();
        assert!(TABLE.read().is_empty() && as_the_tool_reads(&TABLE).is_empty());
        assert!(TABLE.enter("frames", &FRAMES));
        assert!(TABLE.enter("exactly 16 chars", &LONG));
        FRAMES.fetch_add(1, Relaxed);
        assert_eq!(as_the_tool_reads(&TABLE), [("frames".to_owned(), 42), ("exactly 16 chars".to_owned(), 7)]);
        assert!(!TABLE.enter("one letter too long", &LONG), "a name is never cut");
        assert_eq!(TABLE.read().len(), 2);
    }

    #[test]
    fn a_full_table_takes_no_more() {
        static ONE: AtomicU64 = AtomicU64::new(1);
        static TABLE: Table = Table::new();
        for _ in 0..ROWS {
            assert!(TABLE.enter("one", &ONE));
        }
        assert!(!TABLE.enter("one more", &ONE));
        assert_eq!(as_the_tool_reads(&TABLE).len(), ROWS);
    }
}
