//! The textures a submission's tables name, asked twice: before title textures are brought in step
//! (those must not be given up meanwhile), and as the work is encoded (which work a texture was last
//! named by). The title may write records in between with plain stores, so both read them. The
//! second look goes over the entries the first one went over, each once, and asks the view table
//! only for views the first did not ask for ([`NativeHost::named_since`]).
use super::*;
use crate::descriptor::View;

const TICKETS: usize = 4096;

/// Views remembered by ticket, each at its [`place`]. One pushed out by another is only asked for
/// again. 0 is no ticket.
pub(in crate::native) type Tickets = [u64; TICKETS];

pub(in crate::native) fn place(ticket: u64) -> usize {
    (ticket ^ ticket >> 12) as usize % TICKETS
}

/// Entries of the heap at `heap`: a bit each, and the words of `bits` that are not 0.
#[derive(Default)]
struct Marked {
    heap: u64,
    bits: Vec<u64>,
    words: Vec<u32>,
    /// No entry from here on.
    end: usize,
}

impl Marked {
    fn mark(&mut self, mut at: usize, end: usize) {
        if self.bits.len() * 64 < end {
            self.bits.resize(end.div_ceil(64), 0);
        }
        self.end = self.end.max(end);
        while at < end {
            let n = (64 - at % 64).min(end - at);
            let word = &mut self.bits[at / 64];
            if *word == 0 {
                self.words.push((at / 64) as u32);
            }
            *word |= (!0 >> (64 - n)) << (at % 64);
            at += n;
        }
    }

    fn clear(&mut self) {
        for word in self.words.drain(..) {
            self.bits[word as usize] = 0;
        }
        self.end = 0;
    }
}

/// The last walk over tables.
pub(super) struct Walked {
    heaps: Vec<Marked>,
    tickets: Box<Tickets>,
    /// Walks so far, and whether the last one is all here (it read every record in place).
    walks: u64,
    whole: bool,
}

impl Default for Walked {
    fn default() -> Self {
        Self { heaps: Vec::new(), tickets: Box::new([0; TICKETS]), walks: 0, whole: false }
    }
}

impl Walked {
    /// Heaps whose bits are kept for the next walk.
    const HEAPS: usize = 8;

    fn begin(&mut self) {
        if self.heaps.len() > Self::HEAPS {
            self.heaps.clear();
        }
        self.heaps.iter_mut().for_each(Marked::clear);
        self.tickets.fill(0);
        self.walks += 1;
    }

    fn mark(&mut self, heap: u64, at: usize, end: usize) {
        let i = self.heaps.iter().position(|m| m.heap == heap).unwrap_or_else(|| {
            self.heaps.push(Marked { heap, ..Marked::default() });
            self.heaps.len() - 1
        });
        self.heaps[i].mark(at, end);
    }
}

impl<B: DescriptorBackend> NativeHost<B> {
    /// The resource `view` names, if it may be a texture (one not known here is).
    pub(super) fn named_by(view: &View, resources: &CacheMap<usize, Res<Rc<B::Texture>>>) -> Option<usize> {
        match view {
            View::Shader(r, _) | View::Unordered(r, ..) => (!matches!(resources.get(r), Some(Res::Buffer(..)))).then_some(*r),
            View::Placed(_, res, d) if res[0] > 1 => {
                Some(super::super::textures::placed_key(u64::from(d[10]) | u64::from(d[11]) << 32, res))
            }
            _ => None,
        }
    }

    /// [`Self::resources_named_from_tables`] over resource heaps whose every record can be read in
    /// place.
    pub(super) fn named_in_place(&self, tables: &[(u64, usize, usize, bool)]) -> CacheSet<usize> {
        let mut walked = self.walked.borrow_mut();
        walked.begin();
        walked.whole = true;
        for &(heap, at, end, _) in tables {
            walked.mark(heap, at, end);
        }
        self.look(&mut walked, true)
    }

    /// A walk that read records another way: there is nothing to look at again.
    pub(super) fn walked_otherwise(&self) {
        let mut walked = self.walked.borrow_mut();
        walked.walks += 1;
        walked.whole = false;
    }

    /// The last walk was over what another thread had left of a submission's tables: that one went over
    /// `tables`, and asked for the views of `tickets`.
    #[cfg(any(test, target_vendor = "apple"))]
    pub(in crate::native) fn walked_ahead(&self, tables: &[(u64, usize, usize)], tickets: &Tickets) {
        let mut walked = self.walked.borrow_mut();
        tables.iter().for_each(|&(heap, at, end)| walked.mark(heap, at, end));
        walked.tickets.iter_mut().zip(tickets).filter(|(seen, _)| **seen == 0).for_each(|(seen, &ticket)| *seen = ticket);
    }

    /// Which walk over tables was the last, if [`Self::named_since`] can look at its entries again.
    pub(in crate::native) fn last_walk(&self) -> Option<u64> {
        let walked = self.walked.borrow();
        walked.whole.then_some(walked.walks)
    }

    /// What the entries of the last walk name now that it did not find. `None`: not all of them can
    /// be read in place now.
    pub(in crate::native) fn named_since(&self) -> Option<CacheSet<usize>> {
        let mut walked = self.walked.borrow_mut();
        let heaps = self.heaps.borrow();
        let readable = |m: &Marked| {
            let heap = heaps.iter().find(|h| h.start == m.heap && h.kind == HeapKind::Resource);
            heap.is_some_and(|h| m.end <= h.count && self.records_readable(h))
        };
        let whole = walked.whole && walked.heaps.iter().all(|m| m.end == 0 || readable(m));
        whole.then(|| self.look(&mut walked, false))
    }

    /// The resources the marked entries name, but for those of views remembered. The `first` look
    /// remembers them. A later one does not: a pump looks again for each piece of work it runs, and
    /// each has to give its textures its own epoch.
    fn look(&self, walked: &mut Walked, first: bool) -> CacheSet<usize> {
        let guest_on = self.guest_descriptors_on();
        let step = Self::step(HeapKind::Resource);
        let resources = self.resources.borrow();
        let mut views = None;
        let mut named = CacheSet::default();
        let Walked { heaps, tickets, .. } = walked;
        for m in heaps.iter() {
            for &word in &m.words {
                let mut bits = m.bits[word as usize];
                while bits != 0 {
                    let handle = m.heap + (u64::from(word) * 64 + u64::from(bits.trailing_zeros())) * step;
                    bits &= bits - 1;
                    // SAFETY: the callers know from `records_readable` that the whole heap can be read;
                    // a slot of a resource heap is 32 bytes.
                    let head = unsafe { (handle as *const [u8; 16]).read_volatile() };
                    if head[..4] != *b"vVIE" {
                        continue;
                    }
                    let check = u32::from_le_bytes(head[12..].try_into().expect("4 bytes"));
                    if guest_on && check != 0 {
                        // SAFETY: the second half of the same slot.
                        let v = unsafe { ((handle + 16) as *const [u8; 16]).read_volatile() };
                        if check == baremetal_backend::guest_descriptor::check_word(&v) {
                            continue;
                        }
                    }
                    let record: [u8; 12] = head[..12].try_into().expect("12 bytes");
                    let ticket = u64::from_ne_bytes(record[4..].try_into().expect("8 bytes"));
                    // One ticket names the same resource for as long as it names any.
                    let seen = &mut tickets[place(ticket)];
                    if ticket != 0 && *seen == ticket {
                        continue;
                    }
                    if first {
                        *seen = ticket;
                    }
                    let views = views.get_or_insert_with(crate::descriptor::view_records);
                    named.extend(views.get(record).ok().and_then(|v| Self::named_by(v, &resources)));
                }
            }
        }
        named
    }
}

#[cfg(test)]
#[path = "named_tests.rs"]
mod named_tests;
