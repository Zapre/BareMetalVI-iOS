//! Table entries a draw's pixel stage reads whose texture was emptied: `BAREMETAL_EMPTIED_TABLES`.
//!
//! A texture whose memory another placement covers is given up once no work names it, and its entries are
//! emptied: the title is thought to be done with it (`Title::give_up_covered`). A thing that was out of sight
//! for that while and is drawn again reads the entry of its table and finds zeros: it is black, and stays so, for
//! binding a table brings nothing back (an old record among the entries of a table is no use of it). Here
//! the shader itself says which entries it reads ([`StageHeapElem::Table`]): such a texture is in use, and the scan before
//! the submission makes it again, as it does for one that is named by an index.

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

/// Whether the pixel stage of a draw with `b` reads entries of its tables, which are looked at then.
pub(super) fn reads(b: &Binding) -> bool {
    b.bake_meta().ps_sbuf_masks.iter().any(|&m| m != 0) && on()
}

/// The entries of `heap` that the pixel stage of a draw with `roots` reads through its tables and whose
/// texture was emptied as covered.
pub(super) fn read_by<'a, B: PresentBackend + DescriptorBackend + 'a>(
    host: &crate::native::host::NativeHost<B>,
    b: &Binding,
    heap: &NativeHeap<B>,
    roots: impl Iterator<Item = (usize, RootRef<'a, B>)>,
    found: &mut Found,
) {
    if !on() {
        return;
    }
    // Bit n: the pixel stage reads entry n of the slot's table (no program known reads past the 64th).
    let masks = &b.bake_meta().ps_sbuf_masks;
    for (slot, root) in roots {
        let (RootRef::Table(table, at), Some(&mask)) = (root, masks.get(slot)) else { continue };
        if mask == 0 || table.start != heap.start {
            continue;
        }
        let mut emptied = table.emptied.borrow_mut();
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

#[cfg(test)]
#[path = "emptied_tests.rs"]
mod tests;
