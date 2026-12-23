//! `BAREMETAL_POOL_TEXTURE_PAGES=1`: pool pages that only sampled textures lie on get no view.
//!
//! With views over runs of pages (`BAREMETAL_POOL_PAIRS=pages`) every page the title mapped for
//! the GPU is in a run with a buffer, and every shader that reads title memory at addresses it
//! computes names every run's view (it may read any of them), so the GPU keeps all of them in
//! memory: in build 0043 runs over 4.7 GiB of title pages, of 8.5 GB the phone had wired.
//!
//! The GPU never reads a sampled texture from title memory: it samples the host's copy, made and
//! refreshed on the CPU. So a page that lies wholly inside the title memory of sampled textures
//! (not targets, depth, ones viewed for unordered access or written by the GPU), and that no
//! command names as a buffer, needs no view. With the switch on, runs leave such pages out: a run
//! that holds one is dropped and its pages are covered again without them, and its buffer goes
//! once the work that names it is done, so the GPU stops holding those pages.
//! shortcut: a shader that reads a texture's memory at an address it computes (not through a view
//! a command names, which keeps its own run) reads zeros there and its writes are dropped. Off by
//! default until a phone run compares (`memory by kind: pool pages under sampled textures`).
//!
//! The title tells no one when it lets a placed texture go: it maps something else at the same
//! addresses, often a model, and the model's pages then counted as the old texture's for as long as
//! the host kept its copy. Shaders that found the model by address read zeros, for whole scenes:
//! buildings without walls. So ([`owned`], on unless `BAREMETAL_POOL_TEXTURE_PAGES_OWNED=0`):
//! * a texture counts only while the mappings under it are the ones it was counted with, or once
//!   work named it after they changed ([`Owners`]);
//! * a page that a lookup reached or a command named as a buffer is no texture's alone, and has its
//!   view for as long as the title's count has the page ([`Count::in_use`]).

use baremetal_core::fast_hash::{FxHashMap, FxHashSet};
use std::rc::Rc;

/// Bytes of a page of the page table ([`super::addr::PAGE`]).
const PAGE: u64 = super::addr::PAGE;

/// Whether `BAREMETAL_POOL_TEXTURE_PAGES` is on (off unless 1).
pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| baremetal_core::switches::POOL_TEXTURE_PAGES.on())
}

/// Whether only textures that still own their memory count, and only pages nothing reads as a
/// buffer (on unless `BAREMETAL_POOL_TEXTURE_PAGES_OWNED=0`).
pub(crate) fn owned() -> bool {
    baremetal_core::switch_on!(baremetal_core::switches::POOL_TEXTURE_PAGES_OWNED)
}

/// The pool pages that lie wholly inside the title memory of sampled textures.
#[derive(Default, Clone, Debug, PartialEq, Eq)]
pub(crate) struct TexturePages {
    /// Per pool, a bit per page. Asked for every page of every pool while the runs follow the
    /// mappings.
    bits: FxHashMap<usize, Vec<u64>>,
    /// Bytes of those pages.
    pub bytes: u64,
}

impl TexturePages {
    /// From `(pool, offset, length)` ranges of sampled textures' memory: the pages wholly inside
    /// one of them (a page a range only begins or ends in may hold something else too).
    pub(crate) fn build(ranges: impl IntoIterator<Item = (usize, u64, u64)>) -> TexturePages {
        let mut bits: FxHashMap<usize, Vec<u64>> = FxHashMap::default();
        let mut pages = 0u64;
        for (pool, offset, len) in ranges {
            let (first, end) = (offset.div_ceil(PAGE), offset.saturating_add(len) / PAGE);
            if first >= end {
                continue;
            }
            let words = bits.entry(pool).or_default();
            if words.len() < end.div_ceil(64) as usize {
                words.resize(end.div_ceil(64) as usize, 0);
            }
            for page in first..end {
                let (w, b) = ((page / 64) as usize, page % 64);
                if words[w] >> b & 1 == 0 {
                    words[w] |= 1 << b;
                    pages += 1;
                }
            }
        }
        TexturePages { bits, bytes: pages * PAGE }
    }

    /// Whether page `page` of pool `pool` lies wholly inside sampled textures' memory.
    pub(crate) fn has(&self, pool: usize, page: u64) -> bool {
        self.bits.get(&pool).and_then(|w| w.get((page / 64) as usize)).is_some_and(|w| w >> (page % 64) & 1 != 0)
    }

    /// Takes page `page` of pool `pool` out.
    fn remove(&mut self, pool: usize, page: u64) {
        if self.has(pool, page) {
            self.bits.get_mut(&pool).expect("has it")[(page / 64) as usize] &= !(1 << (page % 64));
            self.bytes -= PAGE;
        }
    }
}

/// The title's last count, as the host's runs go by it.
#[derive(Default)]
pub(crate) struct Count {
    /// The counted pages but for those in use as a buffer: they get no view.
    hidden: Rc<TexturePages>,
    /// Counted pages a lookup reached or a command named: they have one.
    in_use: FxHashSet<(usize, u64)>,
}

impl Count {
    /// The pages that get no view.
    pub(crate) fn hidden(&self) -> &Rc<TexturePages> {
        &self.hidden
    }

    /// A new count. Whether the pages that get no view changed.
    pub(crate) fn set(&mut self, mut pages: TexturePages) -> bool {
        self.in_use.retain(|&(pool, page)| pages.has(pool, page));
        for &(pool, page) in &self.in_use {
            pages.remove(pool, page);
        }
        let changed = *self.hidden != pages;
        if changed {
            self.hidden = Rc::new(pages);
        }
        changed
    }

    /// Bytes `[at, at + size)` of pool `pool` were read as a buffer: its pages have a view from the
    /// next look at the runs on, until a count without them. Whether one had none.
    pub(crate) fn in_use(&mut self, pool: usize, at: u64, size: u64) -> bool {
        let mut any = false;
        for page in at / PAGE..at.saturating_add(size.max(1)).div_ceil(PAGE) {
            if self.hidden.has(pool, page) {
                self.in_use.insert((pool, page));
                Rc::make_mut(&mut self.hidden).remove(pool, page);
                any = true;
            }
        }
        any
    }
}

/// Which textures still own the memory they were described over, as far as the host can tell.
#[derive(Default)]
pub(crate) struct Owners {
    known: FxHashMap<usize, Owner>,
    round: u64,
}

/// A texture as it was counted last.
struct Owner {
    /// Its title range.
    memory: (u64, u64),
    /// The pool ranges under it.
    pages: Vec<(usize, u64, u64)>,
    /// What said when work last named it.
    named: (u64, u64),
    /// The mappings changed and no work has named it since.
    gone: bool,
    round: u64,
}

impl Owners {
    /// Begins a count.
    pub(crate) fn begin(&mut self) {
        self.round += 1;
    }

    /// Whether texture `key` over title range `memory`, with the pool ranges `pages` under it and
    /// last named at `named`, still counts as owning them.
    pub(crate) fn owns(&mut self, key: usize, memory: (u64, u64), pages: &[(usize, u64, u64)], named: (u64, u64)) -> bool {
        let round = self.round;
        match self.known.get_mut(&key) {
            Some(o) if o.memory == memory => {
                o.round = round;
                if o.pages != pages {
                    // Whether the last name came before the change or after it is not known: the
                    // next one tells.
                    (o.pages, o.named, o.gone) = (pages.to_vec(), named, true);
                } else if o.named != named {
                    (o.named, o.gone) = (named, false);
                }
                !o.gone
            }
            _ => {
                self.known.insert(key, Owner { memory, pages: pages.to_vec(), named, gone: false, round });
                true
            }
        }
    }

    /// Ends a count: textures it did not ask for are forgotten.
    pub(crate) fn end(&mut self) {
        let round = self.round;
        self.known.retain(|_, o| o.round == round);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_pages_wholly_inside_a_texture_are_counted() {
        // Pool 3: one texture over pages 1 and 2 whole and half of 3; another over half of 5 to
        // the end of 6. Pool 4: one under a page long.
        let t = TexturePages::build([(3, PAGE, 2 * PAGE + PAGE / 2), (3, 5 * PAGE + PAGE / 2, PAGE + PAGE / 2), (4, 0, PAGE - 1)]);
        let pages: Vec<u64> = (0..8).filter(|&p| t.has(3, p)).collect();
        assert_eq!(pages, [1, 2, 6], "page 3 and 5 hold something else too, maybe");
        assert!(!t.has(4, 0), "a texture shorter than a page has no page of its own");
        assert!(!t.has(9, 1), "a pool no texture lies in");
        assert_eq!(t.bytes, 3 * PAGE);
        let again = TexturePages::build([(3, PAGE, 2 * PAGE), (3, PAGE, 2 * PAGE)]);
        assert_eq!(again.bytes, 2 * PAGE, "a page two textures lie on counts once");
    }

    /// A page a lookup or a command reads as a buffer has a view until a count without it.
    #[test]
    fn a_page_in_use_is_shown_until_the_count_drops_it() {
        let four = || TexturePages::build([(3, 0, 4 * PAGE)]);
        let mut c = Count::default();
        assert!(c.set(four()));
        assert!(!c.set(four()), "the same count changes nothing");
        assert!(c.in_use(3, PAGE + 8, PAGE), "a range over pages 1 and 2");
        assert!(!c.in_use(3, PAGE, 4), "already shown");
        assert!(!c.in_use(4, 0, 4), "another pool");
        let hidden = |c: &Count| (0..4).filter(|&p| c.hidden().has(3, p)).collect::<Vec<_>>();
        assert_eq!((hidden(&c), c.hidden().bytes), (vec![0, 3], 2 * PAGE));
        assert!(!c.set(four()), "counted again: still in use");
        assert_eq!(hidden(&c), [0, 3]);
        c.set(TexturePages::default());
        c.set(four());
        assert_eq!(hidden(&c), [0, 1, 2, 3], "forgotten with the count that had no texture there");
    }

    #[test]
    fn a_texture_owns_its_pages_until_they_change_and_again_once_named() {
        let (mut o, at) = (Owners::default(), (0x7000_0000, 4 * PAGE));
        let (old, new) = ([(3, 0, 4 * PAGE)], [(3, 8 * PAGE, 4 * PAGE)]);
        let mut count = |pages: &[(usize, u64, u64)], named| {
            o.begin();
            let owns = o.owns(1, at, pages, named);
            o.end();
            owns
        };
        assert!(count(&old, (5, 0)));
        assert!(count(&old, (5, 0)), "not named, not moved");
        assert!(!count(&new, (5, 0)), "something else was mapped there");
        assert!(!count(&new, (5, 0)));
        assert!(count(&new, (9, 0)), "named since: a texture that moved");
        assert!(!count(&old, (12, 0)), "named and moved between two counts: not known which was first");
        assert!(count(&old, (13, 0)));
    }
}
