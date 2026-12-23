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

use baremetal_core::fast_hash::FxHashMap;

/// Bytes of a page of the page table ([`super::addr::PAGE`]).
const PAGE: u64 = super::addr::PAGE;

/// Whether `BAREMETAL_POOL_TEXTURE_PAGES` is on (off unless 1).
pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| baremetal_core::switches::POOL_TEXTURE_PAGES.on())
}

/// The pool pages that lie wholly inside the title memory of sampled textures.
#[derive(Default, Debug, PartialEq, Eq)]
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
}
