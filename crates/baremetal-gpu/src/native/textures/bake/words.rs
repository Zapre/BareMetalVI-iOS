//! The texture indices a draw samples through that are the same for all of it, however many buffers
//! away their words are ([`TextureWords`]): `BAREMETAL_TEXTURE_WORDS`.
//!
//! The scan before a submission makes the textures its draws name and shows them in their heap entries,
//! those among them that were emptied because another placement covers their memory. It names a texture by
//! an index in the draw's constants, in a small bound buffer, or in a raw buffer at a place its root
//! constants give ([`StageTextureIndex`]). A person's program goes further: it reads the person's block, from
//! that the number of a material, and the material's indices at that number times 100 bytes. No analysis
//! followed that, so nobody named the skin's and the cloth's textures; once emptied, their entries read
//! zeros, and what is drawn with them is black, until the title happens to place or copy them again.
//!
//! The records of a table (`BAREMETAL_TEXTURE_RECORDS`): the near ground is drawn from pages the title
//! composes on the GPU, once each, of the layers of up to four materials. The program reads a material's
//! number for each pixel, and the textures of its layers in the record of that number, whose size it reads as
//! well. Nobody named them: they were emptied under other placements, followed late when other bytes came into
//! their block, and never got their fine levels. A page composed at such a moment kept that look, black or
//! another material's, until it was composed again. So every record's textures are named, and at once when the
//! table or the heap entries it names have changed.

use super::*;
use crate::native::list::TextureWords;

/// What was read on the way: a held segment's result holds while these stay the same.
pub(super) enum Read<'r, B: GraphicsBackend> {
    Record(&'r Rc<NativeHeap<B>>, usize, [u8; 12]),
    Word(u64, Option<[u8; 4]>),
}

#[cfg(test)]
thread_local! {
    /// What a test has the switch be on its thread.
    pub(super) static HERE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    /// The same for [`records_on`].
    pub(super) static RECORDS_HERE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Whether the scan follows them (`BAREMETAL_TEXTURE_WORDS`, on unless `0`).
pub(super) fn on() -> bool {
    #[cfg(test)]
    if let Some(on) = HERE.get() {
        return on;
    }
    baremetal_core::switch_on!(baremetal_core::switches::TEXTURE_WORDS)
}

/// Whether the records of tables are followed as well (`BAREMETAL_TEXTURE_RECORDS`, on unless `0`).
pub(super) fn records_on() -> bool {
    #[cfg(test)]
    if let Some(on) = RECORDS_HERE.get() {
        return on;
    }
    baremetal_core::switch_on!(baremetal_core::switches::TEXTURE_RECORDS)
}

/// Whether the trace of the ground's layers wants the records read, also where the scan does not name them.
fn seen() -> bool {
    #[cfg(any(test, target_vendor = "apple"))]
    return ground::on();
    #[cfg(not(any(test, target_vendor = "apple")))]
    false
}

/// The words of both stages of a draw's pipeline, and whether they are of the records of a table.
pub(super) fn of(b: &Binding) -> impl Iterator<Item = (&TextureWords, bool)> {
    let stage = |b| {
        let b: &Binding = b;
        [(&b.texture_words, false), (&b.texture_records, true)]
    };
    let records = records_on() || seen();
    let all = stage(b).into_iter().chain(b.ps.iter().flat_map(move |p| stage(p)));
    all.filter(move |&(w, of_records)| !w.indices.is_empty() && (records || !of_records))
}

/// A view on the way: its table and entry, its buffer's address and bytes, and the bytes of a record of it.
type OnTheWay = (u8, u32, Option<(u64, u32, u32)>);

/// The most bytes of a table that are read at once.
const TABLE_BYTES: u32 = 64 << 10;

/// The bytes of the tables this submission's draws pick records from: each is read once.
#[derive(Default)]
pub(super) struct Tables {
    serial: u64,
    /// Address, size, and where it is in `bytes` (none: it cannot be read at once).
    at: Vec<(u64, u32, Option<usize>)>,
    bytes: Vec<u8>,
}

impl Tables {
    /// Those of submission `serial`.
    fn of(&mut self, serial: u64) -> &mut Self {
        if self.serial != serial {
            self.serial = serial;
            self.at.clear();
            self.bytes.clear();
        }
        self
    }

    /// The word at byte `at` of the table of `size` bytes at `address`.
    fn word(&mut self, memory: &PoolTable, address: u64, size: u32, at: u32) -> Option<[u8; 4]> {
        let known = self.at.iter().find(|t| (t.0, t.1) == (address, size)).map(|t| t.2);
        let start = known.unwrap_or_else(|| {
            let start = self.bytes.len();
            let there = size <= TABLE_BYTES && {
                self.bytes.resize(start + size as usize, 0);
                read_title_bytes(memory, address, &mut self.bytes[start..])
            };
            if !there {
                self.bytes.truncate(start);
            }
            let start = there.then_some(start);
            self.at.push((address, size, start));
            start
        })?;
        self.bytes[start + at as usize..].first_chunk().copied()
    }
}

#[allow(clippy::too_many_arguments)]
/// Calls `found` with each texture index `words` give for a draw with `roots` and the material slot it is
/// of, and `read` with what was read for
/// them; `again` as for [`TextureWords::follow`]. `values` is kept between calls for its room. `tables` has what
/// this submission read of the tables of records, if it is to be used.
pub(super) fn follow<'a, B: PresentBackend + DescriptorBackend + 'a>(
    host: &crate::native::host::NativeHost<B>,
    memory: &PoolTable,
    words: &TextureWords,
    roots: impl Iterator<Item = (usize, RootRef<'a, B>)> + Clone,
    values: &mut Vec<Option<u32>>,
    mut tables: Option<&mut Tables>,
    mut read: impl FnMut(Read<'_, B>),
    again: impl FnOnce(u64) -> bool,
    mut found: impl FnMut(usize, u32),
) {
    let root = |slot: u8| roots.clone().find_map(|(i, r)| (i == usize::from(slot)).then_some(r));
    // A program reads a few buffers, each many times.
    let views: [std::cell::Cell<Option<OnTheWay>>; 8] = Default::default();
    let next = std::cell::Cell::new(0);
    let read = std::cell::RefCell::new(&mut read);
    let view = |table: u8, entry: u32| {
        if let Some(known) = views.iter().filter_map(|v| v.get()).find(|v| (v.0, v.1) == (table, entry)) {
            return known.2;
        }
        let view = (|| {
            let RootRef::Table(heap, start) = root(table)? else { return None };
            let entry = start.checked_add(entry as usize).filter(|_| heap.kind == HeapKind::Resource)?;
            let record = host.entry_record(heap, entry);
            read.borrow_mut()(Read::Record(heap, entry, record));
            // Read in place (#13): `view_buffer` takes no lock of the view table.
            let records = crate::descriptor::view_records();
            let view = records.get(record).ok()?;
            let (address, size) = match view {
                &View::Constant(address, size) if address != 0 && size != 0 => (address, size),
                view @ (View::Shader(..) | View::Placed(false, ..)) => host.view_buffer(view)?,
                _ => return None,
            };
            Some((address, size, host.stride_word(Some(view)) & baremetal_shader::emit::VIEW_STRIDE_BITS))
        })();
        views[next.get() % 8].set(Some((table, entry, view)));
        next.set(next.get() + 1);
        view
    };
    words.follow(
        values,
        |slot, dword| match root(slot)? {
            RootRef::Constants(words) => words.get(dword as usize).copied(),
            _ => None,
        },
        |table, entry, at| {
            let (address, size, _) = view(table, entry)?;
            if at.checked_add(4)? > size {
                return None;
            }
            let address = address.checked_add(u64::from(at))?;
            let mut word = [0; 4];
            let held = tables.as_mut().and_then(|t| t.word(memory, address - u64::from(at), size, at));
            let there = held.is_some() || read_title_bytes(memory, address, &mut word);
            word = held.unwrap_or(word);
            read.borrow_mut()(Read::Word(address, there.then_some(word)));
            there.then(|| u32::from_le_bytes(word))
        },
        |table, entry| view(table, entry).map(|(_, size, record)| (record, size)),
        // The same numbers in the buffer of another table are another place.
        |place| {
            if words.of_records() {
                words.slot_views().for_each(|(table, entry)| _ = view(table, entry));
            }
            again(views.iter().filter_map(|v| v.get()?.2).fold(place, |h, (address, ..)| super::fold(h, address)))
        },
        |word, slot| found(texture_index(word.to_le_bytes()), slot),
    );
}

/// Submissions for which the textures of one material are taken for named, once they were: well below
/// [`super::super::HEAP_READ_KEEP`], for which none of them is given up.
const AGAIN: u64 = 8;

/// Room kept between the draws of a scan, and which materials were named lately.
#[derive(Default)]
pub(super) struct Memo {
    values: Vec<Option<u32>>,
    named: HashMap<(u64, u64), u64>,
    /// The textures of a table's records, and what they and their heap entries were when they were last
    /// named, by heap and place as in `named`: with the submission of that.
    found: Vec<(usize, u32)>,
    records: HashMap<(u64, u64), (u64, u64)>,
    tables: Tables,
    /// The scan is a second look at work another one saw ([`Memo::forget`]).
    pub(super) again: bool,
    /// The tables of records a scan of a list on its own has read.
    alone: HashSet<(u64, u64)>,
}

impl Memo {
    /// Every material and record is named again when it is met.
    pub(super) fn forget(&mut self) {
        self.again = true;
        self.named.clear();
        self.records.clear();
    }

    /// A scan begins.
    pub(super) fn new_scan(&mut self) {
        self.alone.clear();
    }

    #[cfg(any(test, target_vendor = "apple"))]
    /// The textures of the table the last draw picked from, with their records, if it was the first of this submission.
    pub(super) fn layers(&self) -> &[(usize, u32)] {
        &self.found
    }
}

/// Names the textures of a draw's index words to `found`, in the submission of this number: if `once`, not again
/// those of a material that was named in the last [`AGAIN`] submissions. Else a list is scanned on its own, for a
/// result that is kept: then all are named, those of one table of records by the first draw of the scan. The records of a table are read by the
/// first such draw of each submission, and named again at once if they or the heap entries they name have changed:
/// what is composed of them once is kept.
#[allow(clippy::too_many_arguments)]
pub(super) fn name<'a, B: PresentBackend + DescriptorBackend + 'a>(
    host: &crate::native::host::NativeHost<B>,
    memory: &PoolTable,
    b: &Binding,
    heap: &NativeHeap<B>,
    roots: impl Iterator<Item = (usize, RootRef<'a, B>)> + Clone,
    memo: &mut Memo,
    (serial, once): (u64, bool),
    mut read: impl FnMut(Read<'_, B>),
    mut found: impl FnMut(usize),
) {
    if memo.named.len() > 1 << 14 {
        memo.named.clear();
        memo.records.clear();
    }
    let Memo { values, named, found: textures, records, tables, alone, .. } = memo;
    textures.clear();
    for (w, of_records) in of(b) {
        let mut at = 0;
        let again = |place: u64| {
            at = place;
            if !once {
                return !of_records || alone.insert((heap.start, place));
            }
            let last = named.entry((heap.start, place)).or_insert(u64::MAX);
            // This submission's own draws of it too: its first draw named them.
            let due = *last == u64::MAX || !(*last..*last + if of_records { 1 } else { AGAIN }).contains(&serial);
            if due {
                *last = serial;
            }
            due
        };
        if !of_records || !once {
            let tables = of_records.then(|| tables.of(serial));
            follow(host, memory, w, roots.clone(), values, tables, &mut read, again, |index, _| if !of_records || records_on() { found(index) });
            continue;
        }
        textures.clear();
        follow(host, memory, w, roots.clone(), values, Some(tables.of(serial)), &mut read, again, |index, slot| textures.push((index, slot)));
        textures.retain(|t| t.0 < heap.count);
        if textures.is_empty() || !records_on() {
            continue;
        }
        let state = textures.iter().fold(0, |h, &(index, _)| super::fold_record(super::fold(h, index as u64), &host.entry_record(heap, index)));
        let last = records.entry((heap.start, at)).or_insert((state, u64::MAX));
        if last.0 != state || last.1 == u64::MAX || !(last.1..last.1 + AGAIN).contains(&serial) {
            *last = (state, serial);
            textures.iter().for_each(|t| found(t.0));
        }
    }
}

#[cfg(test)]
#[path = "words_tests.rs"]
pub(in crate::native::textures::bake) mod tests;
#[cfg(test)]
#[path = "records_tests.rs"]
pub(super) mod records_tests;
