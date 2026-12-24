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
}

/// Whether the scan follows them (`BAREMETAL_TEXTURE_WORDS`, on unless `0`).
pub(super) fn on() -> bool {
    #[cfg(test)]
    if let Some(on) = HERE.get() {
        return on;
    }
    baremetal_core::switch_on!(baremetal_core::switches::TEXTURE_WORDS)
}

/// The words of both stages of a draw's pipeline.
pub(super) fn of(b: &Binding) -> impl Iterator<Item = &TextureWords> {
    std::iter::once(&b.texture_words).chain(b.ps.iter().map(|p| &p.texture_words)).filter(|w| !w.indices.is_empty())
}

#[allow(clippy::too_many_arguments)]
/// Calls `found` with each texture index `words` give for a draw with `roots` and the material slot it is
/// of, and `read` with what was read for
/// them; `again` as for [`TextureWords::follow`]. `values` is kept between calls for its room.
pub(super) fn follow<'a, B: PresentBackend + DescriptorBackend + 'a>(
    host: &crate::native::host::NativeHost<B>,
    memory: &PoolTable,
    words: &TextureWords,
    roots: impl Iterator<Item = (usize, RootRef<'a, B>)> + Clone,
    values: &mut Vec<Option<u32>>,
    mut read: impl FnMut(Read<'_, B>),
    again: impl FnOnce(u64) -> bool,
    mut found: impl FnMut(usize, u32),
) {
    let root = |slot: u8| roots.clone().find_map(|(i, r)| (i == usize::from(slot)).then_some(r));
    // A program reads a few buffers, each many times.
    let mut views: [Option<(u8, u32, Option<(u64, u32)>)>; 8] = [None; 8];
    let mut next = 0;
    words.follow(
        values,
        |slot, dword| match root(slot)? {
            RootRef::Constants(words) => words.get(dword as usize).copied(),
            _ => None,
        },
        |table, entry, at| {
            let known = views.iter().flatten().find(|v| (v.0, v.1) == (table, entry)).map(|v| v.2);
            let view = known.unwrap_or_else(|| {
                let view = (|| {
                    let RootRef::Table(heap, start) = root(table)? else { return None };
                    let entry = start.checked_add(entry as usize).filter(|_| heap.kind == HeapKind::Resource)?;
                    let record = host.entry_record(heap, entry);
                    read(Read::Record(heap, entry, record));
                    // Read in place (#13): `view_buffer` takes no lock of the view table.
                    match crate::descriptor::view_records().get(record).ok()? {
                        &View::Constant(address, size) if address != 0 && size != 0 => Some((address, size)),
                        view @ (View::Shader(..) | View::Placed(false, ..)) => host.view_buffer(view),
                        _ => None,
                    }
                })();
                views[next % 8] = Some((table, entry, view));
                next += 1;
                view
            });
            let (address, size) = view?;
            if at.checked_add(4)? > size {
                return None;
            }
            let address = address.checked_add(u64::from(at))?;
            let mut word = [0; 4];
            let there = read_title_bytes(memory, address, &mut word);
            read(Read::Word(address, there.then_some(word)));
            there.then(|| u32::from_le_bytes(word))
        },
        again,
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
}

/// Names the textures of a draw's index words to `found`: with `serial`, the number of this submission, not again
/// those of a material that was named in the last [`AGAIN`] submissions.
#[allow(clippy::too_many_arguments)]
pub(super) fn name<'a, B: PresentBackend + DescriptorBackend + 'a>(
    host: &crate::native::host::NativeHost<B>,
    memory: &PoolTable,
    b: &Binding,
    heap: u64,
    roots: impl Iterator<Item = (usize, RootRef<'a, B>)> + Clone,
    memo: &mut Memo,
    serial: Option<u64>,
    mut read: impl FnMut(Read<'_, B>),
    mut found: impl FnMut(usize),
) {
    if memo.named.len() > 1 << 14 {
        memo.named.clear();
    }
    let Memo { values, named } = memo;
    for w in of(b) {
        let again = |place: u64| {
            let Some(serial) = serial else { return true };
            let last = named.entry((heap, place)).or_insert(u64::MAX);
            // This submission's own draws of it too: its first draw named them.
            let due = *last == u64::MAX || !(*last..*last + AGAIN).contains(&serial);
            if due {
                *last = serial;
            }
            due
        };
        follow(host, memory, w, roots.clone(), values, &mut read, again, |index, _| found(index));
    }
}

#[cfg(test)]
#[path = "words_tests.rs"]
pub(in crate::native::textures::bake) mod tests;
