//! `BAREMETAL_TRACE_VIEW_HOLES=1`: every ten seconds, one line on where shaders read zeros of
//! title memory although the title may have bytes there, and how much of that has lasted ten
//! seconds (a building without walls lasts; a view the title is still filling does not):
//! * heap entries with the null view though part of their range is mapped, and entries shown
//!   through a buffer that has zeros where a page is missing;
//! * pages a lookup by address reached that no view shows (`use_marks`; with
//!   `BAREMETAL_POOL_RUNS_IDLE`), and of those the ones counted as a texture's
//!   (`BAREMETAL_POOL_TEXTURE_PAGES`).
//!
//! It costs a walk of the heaps' views every ten seconds and nothing when off.

use super::*;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const EVERY: Duration = Duration::from_secs(10);

/// An entry and the title address it reads: heap start, entry, address.
type Place = (u64, usize, u64);

#[derive(Default)]
struct State {
    said: Option<Instant>,
    /// Entries with a hole at the last line, and since when.
    views: HashMap<Place, Instant>,
    /// Pages reached without a view: when first and last since a view last showed them, and
    /// whether counted as a texture's.
    pages: HashMap<(usize, u64), (Instant, Instant, bool)>,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

#[inline]
fn on() -> bool {
    baremetal_core::switch_on!(baremetal_core::switches::TRACE_VIEW_HOLES)
}

impl State {
    fn page(&mut self, page: (usize, u64), held: bool, texture: bool, now: Instant) {
        if held {
            self.pages.remove(&page);
        } else {
            let p = self.pages.entry(page).or_insert((now, now, texture));
            (p.1, p.2) = (now, texture);
        }
    }

    /// The entries with a hole now; how many of them had it ten seconds ago too.
    fn lasting(&mut self, now: Instant, holes: impl Iterator<Item = Place>) -> (usize, usize) {
        let old = std::mem::take(&mut self.views);
        self.views = holes
            .map(|at| (at, old.get(&at).copied().unwrap_or(now)))
            .collect();
        (
            self.views.len(),
            self.views
                .values()
                .filter(|&&since| now - since >= EVERY)
                .count(),
        )
    }

    /// The pages reached without a view in the last ten seconds, `(all, still, still a
    /// texture's)`: still are those first reached so ten seconds ago or more.
    fn pages(&mut self, now: Instant) -> (usize, usize, usize) {
        self.pages.retain(|_, p| now - p.1 < EVERY);
        let still = || self.pages.values().filter(|p| now - p.0 >= EVERY);
        (
            self.pages.len(),
            still().count(),
            still().filter(|p| p.2).count(),
        )
    }
}

/// A sweep found the page at byte `at` of pool `pool` reached by a lookup; `held`: a view shows
/// it; `texture`: whether it is counted as a texture's.
#[inline]
pub(super) fn page(pool: usize, at: u64, held: bool, texture: impl FnOnce() -> bool) {
    if on() {
        let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
        let texture = !held && texture();
        state.get_or_insert_default().page(
            (pool, at / super::super::regions::PAGE),
            held,
            texture,
            Instant::now(),
        );
    }
}

impl<B: DescriptorBackend> NativeHost<B> {
    /// Whether byte `at` of pool `pool` has no view because it is counted as a texture's. Never
    /// with `BAREMETAL_POOL_TEXTURE_PAGES` off: the count is then made for the memory trace only.
    pub(super) fn texture_hides(&self, pool: usize, at: u64) -> bool {
        super::super::texture_pages::on()
            && self
                .texture_pages
                .borrow()
                .hidden()
                .has(pool, at / super::super::regions::PAGE)
    }

    /// The line, when it is due. Called once a sweep.
    pub(super) fn say_view_holes(&self) {
        if !on() {
            return;
        }
        let now = Instant::now();
        let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
        let state = state.get_or_insert_default();
        if state.said.is_some_and(|t| now - t < EVERY) {
            return;
        }
        state.said = Some(now);
        let (null, unmapped, spanned) = self.view_holes();
        let through = spanned.len();
        let (views, still) = state.lasting(now, null.into_iter().chain(spanned));
        let (pages, pages_still, texture) = state.pages(now);
        tracing::info!(
            views,
            still,
            through,
            unmapped,
            pages,
            pages_still,
            texture,
            "view holes: heap entries with a hole now, those that had it 10 s ago too, of all those shown through a buffer with zeros in the hole, entries with nothing mapped under them; pages reached by address without a view in 10 s, those without one for 10 s and more, and of these the ones counted as a texture's"
        );
    }

    /// The entries that show nothing though the title maps part of their range, how many have
    /// nothing mapped at all, and the entries shown through a span buffer with a hole.
    fn view_holes(&self) -> (Vec<Place>, usize, Vec<Place>) {
        let (mut null, mut unmapped, mut spanned) = (Vec::new(), 0, Vec::new());
        // Many entries show one range.
        let mut known: HashMap<(u64, u64), bool> = HashMap::new();
        let spans = self.spans.borrow();
        for heap in self.heaps.borrow().iter() {
            for (index, &(addr, len, sig)) in heap.title_views.borrow().iter() {
                if sig.is_some() {
                    continue;
                }
                if *known
                    .entry((addr, len))
                    .or_insert_with(|| self.memory.any_mapped(addr, len))
                {
                    null.push((heap.start, index, addr));
                } else {
                    unmapped += 1;
                }
            }
            for (index, &(key, _)) in heap.spanned.borrow().iter() {
                if spans
                    .get(&key)
                    .is_some_and(|s| s.layout.iter().map(|p| p.1).sum::<usize>() < key.1)
                {
                    spanned.push((heap.start, index, key.0 as u64));
                }
            }
        }
        (null, unmapped, spanned)
    }
}

#[cfg(test)]
mod tests {
    use super::super::mirror_tests::Recording;
    use super::*;
    use crate::native::memory::{PoolInfo, PoolObserver};

    #[test]
    fn a_hole_counts_as_lasting_after_ten_seconds() {
        let (mut s, t0) = (State::default(), Instant::now());
        let at = |secs| t0 + Duration::from_secs(secs);
        assert_eq!(s.lasting(t0, [(1, 2, 3), (1, 5, 3)].into_iter()), (2, 0));
        assert_eq!(
            s.lasting(at(10), [(1, 2, 3), (1, 5, 9)].into_iter()),
            (2, 1),
            "entry 5 reads elsewhere now"
        );
        assert_eq!(s.lasting(at(20), [].into_iter()), (0, 0));

        s.page((20, 7), false, true, t0);
        s.page((20, 8), false, false, t0);
        s.page((20, 9), false, false, t0);
        s.page((20, 7), false, true, at(11));
        s.page((20, 8), true, false, at(4));
        s.page((20, 8), false, false, at(11));
        assert_eq!(
            s.pages(at(12)),
            (2, 1, 1),
            "8 was shown in between, 9 not reached again"
        );
    }

    /// The memory trace counts textures' pages with the switch off too: they hide nothing then.
    #[test]
    fn a_counted_page_is_a_textures_only_with_the_switch() {
        use crate::native::texture_pages::{TexturePages, on};
        let h = NativeHost::new(Recording::default());
        h.set_texture_pages(TexturePages::build([(20, 0, 4 * 65536)]));
        assert!(h.texture_pages.borrow().hidden().has(20, 2));
        assert_eq!(h.texture_hides(20, 2 * 65536 + 5), on());
        assert!(!h.texture_hides(20, 9 * 65536));
    }

    /// A view with its first page missing is null and has a hole; one with a later page missing is
    /// shown with zeros there; one over nothing is only unmapped.
    #[test]
    fn views_with_a_hole_are_found() {
        use crate::descriptor::{View, record};
        const PAGE: usize = 65536;
        let h = NativeHost::new(Recording::default());
        let records = [0u32; 8 * 8];
        let start = records.as_ptr() as u64;
        let heap = h.heap(HeapKind::Resource, start, 8).unwrap();
        let pool = PoolInfo {
            id: 1,
            base: 0x3000_0000,
            len: 16 * PAGE,
            memory_entry: None,
        };
        let va = 0x7100_0000;
        h.memory.mapped(va + PAGE, PAGE, &pool, 0);
        for (i, at) in [va + PAGE - 64, va + 2 * PAGE - 64, va + 8 * PAGE, va + PAGE]
            .into_iter()
            .enumerate()
        {
            record(start + 32 * i as u64, View::Constant(at as u64, 128));
            let _ = h.mirror(start + 32 * i as u64);
        }
        let (null, unmapped, spanned) = h.view_holes();
        assert_eq!(null, [(heap.start, 0, (va + PAGE - 64) as u64)]);
        assert_eq!(unmapped, 1);
        assert_eq!(spanned, [(heap.start, 1, (va + PAGE) as u64)]);
        std::hint::black_box(&records);
    }
}
