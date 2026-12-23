//! Null views past the retry list. A buffer view whose first page the title has not mapped shows
//! the null view, and is tried again when a mapping changes over it (`NativeHeap::unmapped`,
//! `NativeHost::refresh_spans`), which goes through the whole list and so keeps 4,096 entries at
//! most. Any past that stayed all zeros until every page of the view was mapped
//! (`NativeHost::follow_title_pages`), where the others showed the pages there were. Those wait
//! here by their first page: a change finds them without a walk
//! (`BAREMETAL_UNMAPPED_VIEWS_ALL=0`: they do not wait).

use std::collections::BTreeSet;

/// Bytes of a title page.
const PAGE: u64 = 1 << 16;
/// The most that wait: many times what a world heap holds.
const MOST: usize = 1 << 18;

#[derive(Default)]
pub struct WaitingViews {
    /// `(first page, entry)`. An entry written again since may still be here: mirroring it once
    /// more changes nothing.
    by_page: BTreeSet<(u64, u32)>,
}

impl WaitingViews {
    /// Entry `index`, whose view at `addr` shows nothing, waits for the page at `addr`.
    pub(crate) fn wait(&mut self, index: usize, addr: u64) {
        if baremetal_core::switch_on!(baremetal_core::switches::UNMAPPED_VIEWS_ALL)
            && self.by_page.len() < MOST
            && let Ok(index) = u32::try_from(index)
        {
            self.by_page.insert((addr / PAGE, index));
        }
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
}
