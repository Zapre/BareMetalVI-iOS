//! Table entries a draw or a dispatch reads whose texture was emptied: `BAREMETAL_EMPTIED_TABLES`.
//!
//! A texture whose memory another placement covers is given up once no work names it, and its entries are
//! emptied: the title is thought to be done with it (`Title::give_up_covered`). A thing that was out of sight
//! for that while and is drawn again reads the entry of its table and finds zeros: it is black, and stays so, for
//! binding a table brings nothing back (an old record among the entries of a table is no use of it). Here
//! the shader itself says which entries it reads ([`StageHeapElem::Table`]): such a texture is in use, and the scan before
//! the submission makes it again, as it does for one that is named by an index.
//!
//! Every stage counts: a road's mesh program reads the colour its pixels are multiplied by, and a compute
//! program that composes skin from an emptied texture writes black into the copy that is drawn from then on.

use super::*;

/// The heap entries found.
pub(super) type Found = Vec<usize>;

#[cfg(test)]
thread_local! {
    /// What a test has the switch be on its thread.
    pub(super) static HERE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

fn on() -> bool {
    #[cfg(test)]
    if let Some(on) = HERE.get() {
        return on;
    }
    baremetal_core::switch_on!(baremetal_core::switches::EMPTIED_TABLES)
}

/// Whether work with `b` reads entries of its tables, which are looked at then.
pub(super) fn reads(b: &Binding) -> bool {
    !b.bake_meta().table_reads.is_empty() && on()
}

/// The entries of `heap` that work with `roots` reads through its tables and whose texture was emptied
/// as covered.
pub(super) fn read_by<'a, B: PresentBackend + DescriptorBackend + 'a>(
    host: &crate::native::host::NativeHost<B>,
    b: &Binding,
    heap: &NativeHeap<B>,
    roots: impl Iterator<Item = (usize, RootRef<'a, B>)>,
    found: &mut Found,
) {
    let reads = &b.bake_meta().table_reads;
    if reads.is_empty() || !on() {
        return;
    }
    for (slot, root) in roots {
        let RootRef::Table(table, start) = root else { continue };
        if table.start != heap.start {
            continue;
        }
        let mut emptied = table.emptied.borrow_mut();
        for &(_, from, mask) in reads.iter().filter(|r| usize::from(r.0) == slot) {
            let at = start + from as usize;
            // Nearly always nothing.
            let mut left = emptied.from(at) & mask;
            while left != 0 {
                let index = at + left.trailing_zeros() as usize;
                left &= left - 1;
                match host.entry_texture(table, index) {
                    Some((key, _)) if table.shows_at(index).is_none() => {
                        if host.is_covered(key) {
                            found.push(index);
                        }
                    }
                    _ => emptied.clear(index),
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "emptied_tests.rs"]
mod tests;
