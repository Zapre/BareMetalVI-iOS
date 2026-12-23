//! Null views past the retry list. A buffer view whose first page the title has not mapped shows
//! the null view, and is tried again when a mapping changes over it (`NativeHeap::unmapped`,
//! `NativeHost::refresh_spans`), which goes through the whole list and so keeps 4,096 entries at
//! most. Any past that stayed all zeros until every page of the view was mapped
//! (`NativeHost::follow_title_pages`), where the others showed the pages there were. Those wait
//! here by their first page: a change finds them without a walk
//! (`BAREMETAL_UNMAPPED_VIEWS_ALL=0`: they do not wait).

use std::collections::{BTreeSet, HashMap};

/// Bytes of a title page.
const PAGE: u64 = 1 << 16;
/// The most that wait: many times what a world heap holds.
const MOST: usize = 1 << 18;

#[derive(Default)]
pub struct WaitingViews {
    /// `(first page, entry)`, one page an entry, until the entry is written again ([`Self::forget`]).
    by_page: BTreeSet<(u64, u32)>,
    /// The page each entry waits for. Without it, entries written again and again over new
    /// addresses would fill the list with pages nothing waits for any more.
    page_of: HashMap<u32, u64>,
}

impl WaitingViews {
    /// Entry `index`, whose view at `addr` shows nothing, waits for the page at `addr`.
    pub(crate) fn wait(&mut self, index: usize, addr: u64) {
        if baremetal_core::switch_on!(baremetal_core::switches::UNMAPPED_VIEWS_ALL)
            && let Ok(index) = u32::try_from(index)
        {
            let page = addr / PAGE;
            self.drop_entry(index);
            if self.by_page.len() < MOST {
                self.by_page.insert((page, index));
                self.page_of.insert(index, page);
            } else {
                static FULL: std::sync::Once = std::sync::Once::new();
                FULL.call_once(|| {
                    tracing::warn!(
                        entries = MOST,
                        "a heap's list of null views that wait for their page is full: more stay null until every page of theirs is mapped (said once)"
                    );
                });
            }
        }
    }

    /// Entry `index` is written again: what it showed before waits no more.
    pub(crate) fn forget(&mut self, index: usize) {
        if !self.page_of.is_empty()
            && let Ok(index) = u32::try_from(index)
        {
            self.drop_entry(index);
        }
    }

    fn drop_entry(&mut self, index: u32) {
        if let Some(old) = self.page_of.remove(&index) {
            self.by_page.remove(&(old, index));
        }
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        assert_eq!(self.by_page.len(), self.page_of.len());
        self.by_page.len()
    }

    /// The entries whose first page is mapped now (`mapped`, of its address), of those whose
    /// first page a change went over (`changed`: sorted title ranges; `None`: any). They wait no more.
    pub(crate) fn ready(
        &mut self,
        changed: Option<&[(usize, usize)]>,
        mapped: impl Fn(u64) -> bool,
    ) -> Vec<usize> {
        if self.by_page.is_empty() {
            return Vec::new();
        }
        let mut out: Vec<(u64, u32)> = match changed {
            None => self.by_page.iter().copied().collect(),
            Some(c) => c
                .iter()
                .flat_map(|&(a, b)| {
                    self.by_page
                        .range((a as u64 / PAGE, 0)..((b as u64).div_ceil(PAGE), 0))
                        .copied()
                })
                .collect(),
        };
        let mut last = None;
        out.retain(|&(page, _)| match last {
            Some((p, is)) if p == page => is,
            _ => {
                let is = mapped(page * PAGE);
                last = Some((page, is));
                is
            }
        });
        for w in &out {
            self.by_page.remove(w);
            self.page_of.remove(&w.1);
        }
        out.into_iter().map(|(_, index)| index as usize).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_entries_over_a_page_mapped_now_are_ready_and_once() {
        let mut w = WaitingViews::default();
        for (index, addr) in [
            (7, 5 * PAGE + 16),
            (9, 5 * PAGE),
            (8, 6 * PAGE),
            (3, 90 * PAGE),
        ] {
            w.wait(index, addr);
        }
        let at = |page: u64| (page * PAGE) as usize;
        assert!(
            w.ready(Some(&[(at(10), at(20))]), |_| panic!("nothing waits there"))
                .is_empty()
        );
        assert_eq!(
            w.ready(Some(&[(at(4), at(7))]), |a| a == 5 * PAGE),
            [7, 9],
            "page 6 was unmapped"
        );
        assert!(
            w.ready(Some(&[(at(5), at(6))]), |_| true).is_empty(),
            "they wait no more"
        );
        assert_eq!(
            w.ready(None, |_| true),
            [8, 3],
            "the log does not reach back: all that are mapped"
        );
    }

    /// An entry written again over another null address waits for the new page only, so the list
    /// holds no more than the heap has entries, however often they are written.
    #[test]
    fn an_entry_written_again_waits_for_its_new_page_only() {
        let mut w = WaitingViews::default();
        for round in 0..80 {
            for index in 0..4096 {
                w.wait(index, (round * 4096 + index as u64) * PAGE);
            }
        }
        assert_eq!((w.by_page.len(), w.page_of.len()), (4096, 4096));
        // There is room for one more, and only the last addresses wake anything.
        w.wait(5000, 7 * PAGE);
        assert_eq!(w.ready(None, |a| a < 79 * 4096 * PAGE), [5000]);
        assert_eq!(w.ready(None, |_| true).len(), 4096);
        assert!(w.by_page.is_empty() && w.page_of.is_empty());
    }

    /// A full list takes no more, and has room again for each entry that is written again.
    #[test]
    fn a_full_list_has_room_again_once_an_entry_is_forgotten() {
        let mut w = WaitingViews::default();
        for index in 0..MOST + 2 {
            w.wait(index, index as u64 * PAGE);
        }
        assert_eq!(w.len(), MOST);
        w.forget(MOST);
        w.forget(7);
        w.forget(7);
        assert_eq!(w.len(), MOST - 1);
        w.wait(MOST, 3 * PAGE);
        assert_eq!(w.len(), MOST);
        let at = |page: u64| (page * PAGE) as usize;
        assert_eq!(w.ready(Some(&[(at(3), at(8))]), |_| true), [3, MOST, 4, 5, 6]);
    }
}
