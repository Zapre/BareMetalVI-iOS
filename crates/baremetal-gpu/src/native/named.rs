//! The textures a submission's tables name, asked twice: before title textures are brought in step
//! (those must not be given up meanwhile), and as the work is encoded (which work a texture was last
//! named by). The title may write records in between with plain stores, so both read them. The
//! second look goes over the tables of the piece of work that runs and of no other
//! ([`NativeHost::named_by_work`]). Each look reads an entry once, and asks what a view names only if
//! no look before it has.
use super::*;
use crate::descriptor::View;

const TICKETS: usize = 4096;

/// Entries of the heap at `heap`: a bit each, and the words of `bits` that are not 0.
#[derive(Default)]
struct Marked {
    heap: u64,
    bits: Vec<u64>,
    words: Vec<u32>,
}

impl Marked {
    fn mark(&mut self, mut at: usize, end: usize) {
        if self.bits.len() * 64 < end {
            self.bits.resize(end.div_ceil(64), 0);
        }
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
    }
}

/// The entries of one look, and what the views of the looks so far name. A view has a place by its
/// ticket. One pushed out by another is only asked for again.
pub(super) struct Walked {
    heaps: Vec<Marked>,
    /// 0 is no ticket.
    tickets: Box<[u64; TICKETS]>,
    /// The texture each names, 0 for none.
    names: Box<[usize; TICKETS]>,
    /// The look that last came across each.
    looks: Box<[u32; TICKETS]>,
    look: u32,
}

impl Default for Walked {
    fn default() -> Self {
        Self {
            heaps: Vec::new(),
            tickets: Box::new([0; TICKETS]),
            names: Box::new([0; TICKETS]),
            looks: Box::new([0; TICKETS]),
            look: 0,
        }
    }
}

impl Walked {
    /// Heaps whose bits are kept for the next look.
    const HEAPS: usize = 8;

    fn begin(&mut self) {
        if self.heaps.len() > Self::HEAPS {
            self.heaps.clear();
        }
        self.heaps.iter_mut().for_each(Marked::clear);
        self.look = self.look.checked_add(1).unwrap_or_else(|| {
            self.looks.fill(0);
            1
        });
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
        for &(heap, at, end, _) in tables {
            walked.mark(heap, at, end);
        }
        let mut named = CacheSet::default();
        self.look(&mut walked, |name| {
            named.insert(name);
        });
        named
    }

    /// What [`Self::resources_named`] gives for `lists`, some of it twice: for the epoch of work that
    /// runs.
    pub(in crate::native) fn named_by_work<'a>(&self, lists: impl Iterator<Item = &'a NativeList<B>> + Clone) -> Vec<usize>
    where
        B: 'a,
    {
        let mut walked = self.walked.borrow_mut();
        walked.begin();
        let mut whole = Self::reads_in_place();
        Self::each_table(lists.clone(), |heap, span| {
            whole = whole && self.records_readable(heap);
            if whole {
                walked.mark(heap.start, span.start, span.end);
            }
        });
        if !whole {
            drop(walked);
            return self.resources_named(lists).into_iter().collect();
        }
        let mut named = Vec::with_capacity(1024);
        self.look(&mut walked, |name| named.push(name));
        named
    }

    /// Gives `found` the resource each view of the marked entries names, once a view as a rule.
    fn look(&self, walked: &mut Walked, mut found: impl FnMut(usize)) {
        let guest_on = self.guest_descriptors_on();
        let step = Self::step(HeapKind::Resource);
        let resources = self.resources.borrow();
        let mut views = None;
        let Walked { heaps, tickets, names, looks, look } = walked;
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
                    let place = (ticket ^ ticket >> 12) as usize % TICKETS;
                    let known = ticket != 0 && tickets[place] == ticket;
                    if known && looks[place] == *look {
                        continue;
                    }
                    let views = views.get_or_insert_with(crate::descriptor::view_records);
                    if !known {
                        let name = views.get(record).ok().and_then(|v| Self::named_by(v, &resources));
                        (tickets[place], names[place]) = (ticket, name.unwrap_or(0));
                    } else if names[place] != 0 && !views.current(record) {
                        // A ticket goes stale with the resource it names, for good. Until then it names
                        // no other.
                        names[place] = 0;
                    }
                    looks[place] = *look;
                    if names[place] != 0 {
                        found(names[place]);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "named_tests.rs"]
mod named_tests;
