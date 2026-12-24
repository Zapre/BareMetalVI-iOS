//! `BAREMETAL_TYPED_VIEWS`: which entries of a program's descriptor tables get a Metal texture.
//!
//! A program reads a buffer it opens as a typed buffer through a Metal texture over the buffer's
//! memory, and one it opens raw or structured by its address alone. A view's record does not say how
//! it will be opened (a structured view of 4, 8 or 16 bytes may be opened either way), so an entry
//! starts as an address with a mark ([`PendingTyped`]), and gets its texture when a program is bound
//! that may open it as typed. `program`: any entry the tables of a program with a typed buffer
//! reach. The title writes a new table for nearly every draw, so on the phone that made some 800
//! textures a frame, while a recorded frame's programs open 16 of those entries as typed.
//! `entry`: only the entries the program's code opens as typed ([`TypedEntries`], which
//! `list::scan_dxil_info` finds). An entry left alone keeps its mark, so the first program that does
//! open it gives it its texture.
//!
//! A typed buffer at a heap index the program computes is no entry the scan can name. Made of root
//! constants and of words read from memory, the index names the entry the title chose, and as before
//! the views of a typed format get their textures in the whole heap for it. Only when a part of the
//! index is a table's address, or nothing the scan knows ([`in_a_table`]), may it be any entry of a
//! bound table: then the whole reach is taken as with `program`. So it is when the scan does not
//! understand the program. And a program that computes the index of a typed buffer also gets the
//! textures of the entries its tables declare and its code never names: a view it names as another
//! kind of buffer is not the one it computes.
//!
//! `entry,quick`: a structured view of 4, 8 or 16 bytes that the program at hand does not open as
//! typed is written on the quick path of the plain buffer views, with its mark. Before, each took
//! the general path (a look for its snapshot, a decode, a snapshot made and kept for the texture it
//! mostly never got): 1,200 to 2,000 a frame on the phone.
use super::list::{Binding, PendingTyped};

/// The root slots and the entries of each table a set names. A stage that opens a typed buffer past
/// them has no set.
const SLOTS: usize = 4;
const ENTRIES: usize = 256;
type Table = [u64; ENTRIES / 64];

/// The table entries a program's stages open as typed buffers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TypedEntries {
    /// By root slot: a bit an entry, from the table's first.
    slots: [Table; SLOTS],
    /// Whether they also open one at a heap index that is no entry of a table.
    pub elsewhere: bool,
}

impl TypedEntries {
    /// Adds an entry; `false` when a set cannot name it.
    pub(super) fn add(&mut self, slot: u8, entry: u32) -> bool {
        let word = self.slots.get_mut(usize::from(slot)).and_then(|table| table.get_mut(entry as usize / 64));
        word.map(|word| *word |= 1 << (entry % 64)).is_some()
    }

    /// Whether `all` has everything this set has.
    fn inside(&self, all: &Self) -> bool {
        (all.elsewhere || !self.elsewhere)
            && self.slots.iter().flatten().zip(all.slots.iter().flatten()).all(|(a, b)| a & !b == 0)
    }

    /// What two stages open together, if it is known of both.
    pub(super) fn join(a: Option<Self>, b: Option<Self>) -> Option<Self> {
        let (mut all, b) = (a?, b?);
        for (x, y) in all.slots.iter_mut().flatten().zip(b.slots.iter().flatten()) {
            *x |= y;
        }
        all.elsewhere |= b.elsewhere;
        Some(all)
    }

    /// Whether every entry lies below `ends`, the declared length of each root slot's table.
    pub(super) fn within(&self, ends: &[u16; 16]) -> bool {
        self.slots.iter().zip(ends).all(|(table, &end)| {
            let end = usize::from(end).min(ENTRIES);
            let last = table.iter().rposition(|w| *w != 0).map_or(0, |n| n * 64 + 64 - table[n].leading_zeros() as usize);
            last <= end
        })
    }

    /// With every entry below `ends` that is not in `named`: the ones a program declares and never
    /// names, which only an index it computes could mean. `None` when a set cannot name them.
    pub(super) fn with_unnamed(mut self, named: &Self, ends: &[u16; 16]) -> Option<Self> {
        for (slot, &end) in ends.iter().enumerate() {
            for n in 0..usize::from(end) {
                let known = named.slots.get(slot)?.get(n / 64)?;
                self.slots[slot][n / 64] |= !known & 1 << (n % 64);
            }
        }
        Some(self)
    }

    /// The entries by root slot, for tests and tools.
    #[cfg(test)]
    pub(super) fn list(&self) -> Vec<(usize, usize)> {
        let of = |slot: usize| (0..ENTRIES).filter(move |n| self.slots[slot][n / 64] >> (n % 64) & 1 != 0).map(move |n| (slot, n));
        (0..SLOTS).flat_map(of).collect()
    }
}

/// `BAREMETAL_TYPED_VIEWS`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Rule {
    pub entries: bool,
    /// Structured views that only get a mark take the quick path.
    pub quick: bool,
}

impl Rule {
    /// `entry` or `entry,quick`; anything else, and nothing: a program's whole tables.
    pub(super) fn of(text: Option<&str>) -> Self {
        let text = text.map(str::trim);
        let quick = text == Some("entry,quick");
        Self { entries: quick || text == Some("entry"), quick }
    }

    pub(super) fn read() -> Self {
        Self::of(baremetal_core::switches::TYPED_VIEWS.var().ok().as_deref())
    }

    /// What `binding`'s stages open as typed, if the rule asks for it and all of it is known.
    #[inline]
    pub(super) fn opened(self, binding: Option<&Binding>) -> Option<&TypedEntries> {
        if !self.entries {
            return None;
        }
        let set = binding?.typed_entries.as_ref()?;
        // A computed heap index could mean an entry the program declares but never names.
        let set = if set.elsewhere { binding?.bake_meta().typed_or_unnamed.as_ref()? } else { set };
        // The first stage's binding has the pixel stage's entries too (`shaders::make_render`).
        match &binding?.ps {
            Some(ps) if ps.typed_buffers && !ps.typed_entries.is_some_and(|p| p.inside(set)) => None,
            _ => Some(set),
        }
    }
}

/// Which entries of a bound table get their textures for the program at hand.
#[derive(Clone, Copy, Debug)]
pub(super) enum TypedPromote {
    None,
    All,
    /// These, counted from heap entry `at`.
    Entries { at: usize, set: Table },
}

impl TypedPromote {
    /// For the table bound at root `slot` from heap entry `at`: `typed`, whether the program opens
    /// any typed buffer, and what it opens ([`Rule::opened`]).
    #[inline]
    pub(super) fn of(typed: bool, opened: Option<&TypedEntries>, slot: usize, at: usize) -> Self {
        match (typed, opened) {
            (false, _) => Self::None,
            (true, None) => Self::All,
            (true, Some(opened)) => Self::Entries { at, set: opened.slots.get(slot).copied().unwrap_or_default() },
        }
    }

    #[inline]
    pub(super) fn wants(&self, index: usize) -> bool {
        match self {
            Self::None => false,
            Self::All => true,
            Self::Entries { at, set } => index
                .checked_sub(*at)
                .and_then(|n| Some(set.get(n / 64)? >> (n % 64) & 1 != 0))
                .unwrap_or(false),
        }
    }

    /// Moves the wanted ones of the marked entries `[start, end)` from `pending` to `out`, in order.
    pub(super) fn drain(&self, (start, end): (usize, usize), pending: &mut PendingTyped, out: &mut Vec<usize>) {
        match self {
            Self::None => {}
            Self::All => pending.drain_range(start, end, out),
            Self::Entries { at, set } => {
                for (word, &bits) in set.iter().enumerate() {
                    let mut bits = bits;
                    while bits != 0 {
                        let index = at + word * 64 + bits.trailing_zeros() as usize;
                        bits &= bits - 1;
                        if (start..end).contains(&index) && pending.take(index) {
                            out.push(index);
                        }
                    }
                }
            }
        }
    }
}

/// The most values a heap index is followed through.
const PARTS: usize = 512;

/// Whether the heap index `index` may name an entry of a bound table. `parts` adds the values one is
/// made of; `false`: it is a table's address, or nothing the scan knows.
pub(super) fn in_a_table(index: u32, mut parts: impl FnMut(u32, &mut Vec<u32>) -> bool) -> bool {
    let (mut open, mut seen) = (vec![index], Vec::new());
    while let Some(value) = open.pop() {
        if seen.contains(&value) {
            continue;
        }
        if seen.len() == PARTS || !parts(value, &mut open) {
            return true;
        }
        seen.push(value);
    }
    false
}

/// The buffer handles of one function that are made from the root signature: a typed one is no
/// entry of a heap.
#[derive(Default)]
pub(super) struct RootHandles(Vec<u64>);

impl RootHandles {
    pub(super) fn made(&mut self, id: u64) {
        self.0.push(id);
    }

    /// A handle was given its kind. Whether it is a root one that may be typed.
    pub(super) fn may_be_typed(&mut self, id: u64, typed: bool) -> bool {
        let root = self.0.iter().position(|&made| made == id);
        root.map(|n| self.0.swap_remove(n)).is_some() && typed
    }

    /// Whether every one was given its kind.
    pub(super) fn all_known(&self) -> bool {
        self.0.is_empty()
    }
}
