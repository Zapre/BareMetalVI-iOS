//! The title's bottom-of-pipe value writes (`Write32BitValueX`, `Write64BitValueX`): what one of
//! them is to the GPU, and which of a submission need not run.
//!
//! A value write is one command ([`Cmd::Write`]) and becomes byte fills in a blit pass, one for each
//! run of equal bytes ([`fills`]).
//!
//! # Writes a later one replaces
//!
//! The title marks its place in the frame for its crash reports: before each pass of its frame
//! graph a list writes the hash of the pass's name into the list's own word of a small block of
//! memory, one word for each list that records at the same time, over the hash of the pass before.
//! Nothing in the title reads the block back. On the console such a write costs nothing. Here it is
//! a blit pass, so it ends the compute or render pass around it, and every encoder waits for the
//! one before it. By the encoder lists of eight runs a phone's world frame has 46 to 50 such passes
//! among some 70 blit passes, in 260 to 290 encoders: 38 to 42 of them are written over in the same
//! command buffer, and 26 to 28 compute encoders start only because of one.
//!
//! The lists of a submission run without a stop, so of its writes to one word only the last leaves
//! anything in memory: whoever polls the word may see the ones before it or not, as on the console.
//! They are left out ([`Replaced`]), and the dispatches on either side share an encoder, ordered by
//! the title's own barrier if it recorded one there. Draws share a pass only where it recorded
//! none, since a render pass has no barrier inside it. `BAREMETAL_LAST_VALUE_WRITE=0` runs them all.
//!
//! What this does not look for: a shader or a copy of the same submission that reads the word
//! between two writes to it. It would find the value from before the submission.

use baremetal_backend::resources::GraphicsBackend;

use super::list::{Cmd, NativeList};

/// The fills that write the low `bytes` bytes of `value` at `at`, little endian: (address, length,
/// byte) for each run of equal bytes, in order.
pub(super) fn fills(at: u64, value: u64, bytes: u8) -> impl Iterator<Item = (u64, usize, u8)> {
    let (value, bytes) = (value.to_le_bytes(), usize::from(bytes.min(8)));
    let mut from = 0;
    std::iter::from_fn(move || {
        let byte = *value[..bytes].get(from)?;
        let len = value[from..bytes].iter().take_while(|b| **b == byte).count();
        let run = (at + from as u64, len, byte);
        from += len;
        Some(run)
    })
}

/// The fills `cmd` is on the GPU: none unless it is a fill or a value write.
pub(super) fn fills_of<B: GraphicsBackend>(cmd: &Cmd<B>) -> impl Iterator<Item = (u64, usize, u8)> + use<B> {
    let (fill, write) = match *cmd {
        Cmd::Fill { dst, len, value } => (Some((dst, len, value)), None),
        Cmd::Write { at, value, bytes } => (None, Some(fills(at, value, bytes))),
        _ => (None, None),
    };
    fill.into_iter().chain(write.into_iter().flatten())
}

/// The blit operations `cmd` makes: a value write's fills, each (offset, length, byte), and one for
/// any other command, which says itself what it is.
pub(super) fn parts<B: GraphicsBackend>(cmd: &Cmd<B>) -> impl Iterator<Item = Option<(usize, usize, u8)>> + use<B> {
    let write = match *cmd {
        Cmd::Write { value, bytes, .. } => Some(fills(0, value, bytes)),
        _ => None,
    };
    let other = write.is_none().then_some(None);
    write.into_iter().flatten().map(|(at, len, byte)| Some((at as usize, len, byte))).chain(other)
}

/// The value writes of a submission that a later one of it writes over: asked about its commands
/// in their order.
#[derive(Default)]
pub(super) struct Replaced {
    /// (list, command), in order.
    at: Vec<(usize, usize)>,
    next: usize,
    /// One was left out since the last [`Self::splits`].
    left_out: bool,
}

impl Replaced {
    /// Those of `lists`, run one after the other. None with `BAREMETAL_LAST_VALUE_WRITE=0`.
    pub(super) fn of<B: GraphicsBackend>(lists: &[&NativeList<B>]) -> Replaced {
        let several = lists.iter().map(|l| l.value_writes).sum::<usize>() > 1;
        if !several || !on() {
            return Replaced::default();
        }
        Replaced::among(lists)
    }

    fn among<B: GraphicsBackend>(lists: &[&NativeList<B>]) -> Replaced {
        let writes: Vec<_> = lists
            .iter()
            .enumerate()
            .flat_map(|(li, l)| {
                let writes = l.cmds.iter().enumerate().filter_map(move |(ci, c)| match *c {
                    Cmd::Write { at, bytes, .. } => Some(((li, ci), at, at + u64::from(bytes))),
                    _ => None,
                });
                writes.take(l.value_writes)
            })
            .collect();
        let mut kept: Vec<(u64, u64)> = Vec::new();
        let mut at = Vec::new();
        for (place, from, to) in writes.into_iter().rev() {
            if kept.iter().any(|&(start, end)| start <= from && to <= end) {
                at.push(place);
            } else {
                kept.push((from, to));
            }
        }
        at.reverse();
        Replaced { at, ..Replaced::default() }
    }

    /// Whether command `ci` of list `li` is one of them.
    pub(super) fn holds(&mut self, li: usize, ci: usize) -> bool {
        let held = self.at.get(self.next) == Some(&(li, ci));
        self.next += usize::from(held);
        self.left_out |= held;
        held
    }

    /// Whether `next`, the first command kept after one that was left out, starts a pass of its own
    /// as it did behind the write's: a draw behind a barrier (`barrier`) does.
    pub(super) fn splits<B: GraphicsBackend>(&mut self, next: &Cmd<B>, barrier: bool) -> bool {
        std::mem::take(&mut self.left_out) && barrier && matches!(next, Cmd::Draw { .. })
    }
}

fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| baremetal_core::switches::LAST_VALUE_WRITE.on())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_value_write_is_a_fill_for_each_run_of_equal_bytes() {
        let of = |value, bytes| fills(0x1000, value, bytes).collect::<Vec<_>>();
        assert_eq!(of(0, 4), [(0x1000, 4, 0)]);
        assert_eq!(of(0x66b, 4), [(0x1000, 1, 0x6b), (0x1001, 1, 6), (0x1002, 2, 0)]);
        assert_eq!(of(0x10_0000, 8), [(0x1000, 2, 0), (0x1002, 1, 0x10), (0x1003, 5, 0)]);
        assert_eq!(of(u64::MAX, 8), [(0x1000, 8, 0xff)]);
        // Only the bytes asked for are written.
        assert_eq!(of(0xd4b0_9cdf_0000_0001, 4), [(0x1000, 1, 1), (0x1001, 3, 0)]);
        // Any value comes out as its little-endian bytes.
        for value in [0u64, 1, 0x0102, 0xd4b0_9cdf, 0x4_c68b_c130, 0x0101_0202_0303_0404, u64::MAX - 0xff00] {
            for bytes in [4u8, 8] {
                let mut memory = [0xaau8; 10];
                for (at, len, byte) in fills(1, value, bytes) {
                    memory[at as usize..at as usize + len].fill(byte);
                }
                let n = usize::from(bytes);
                assert_eq!(&memory[1..1 + n], &value.to_le_bytes()[..n], "{value:#x}");
                assert!(memory[0] == 0xaa && memory[1 + n..].iter().all(|b| *b == 0xaa), "past the value");
            }
        }
    }

    use crate::native::host::NativeHost;
    use crate::native::list::ComputePso;
    use crate::native::vertex_tests::{Capture, aliased_pool};
    use baremetal_backend::backend::BarrierBefore;
    use baremetal_backend::resources::{Format, TextureDesc, Topology};
    use std::rc::Rc;

    /// The bytes `fills` leave in a memory of `len` bytes at `base`.
    fn memory(fills: impl IntoIterator<Item = (u64, usize, u8)>, base: u64, len: usize) -> Vec<u8> {
        let mut bytes = vec![0xaa; len];
        for (at, n, byte) in fills {
            let from = (at - base) as usize;
            bytes[from..from + n].fill(byte);
        }
        bytes
    }

    /// Sequences of writes, some over the same words and some over a half of one, in up to three
    /// lists: the ones kept leave the same bytes, one for each word nothing later covers.
    #[test]
    fn the_writes_kept_leave_the_same_memory_as_all_of_them() {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        let mut left_out = 0;
        for _ in 0..500 {
            let mut lists: Vec<NativeList<Capture>> = (0..1 + next(3)).map(|_| NativeList::default()).collect();
            for _ in 0..next(24) {
                let at = 0x1000 + 4 * next(6);
                let bytes = if at % 8 == 0 && next(2) == 0 { 8 } else { 4 };
                let list = next(lists.len() as u64) as usize;
                lists[list].write_value(at, next(u64::MAX), bytes);
                if next(3) == 0 {
                    lists[list].fill(0x1100, 16, next(256) as u8);
                }
            }
            let lists: Vec<&NativeList<Capture>> = lists.iter().collect();
            let mut replaced = Replaced::among(&lists);
            let (mut all, mut kept) = (Vec::new(), Vec::new());
            for (li, l) in lists.iter().enumerate() {
                for (ci, c) in l.cmds.iter().enumerate() {
                    all.extend(fills_of(c));
                    if matches!(c, Cmd::Write { .. }) && replaced.holds(li, ci) {
                        left_out += 1;
                    } else {
                        kept.extend(fills_of(c));
                    }
                }
            }
            assert_eq!(replaced.next, replaced.at.len(), "each was asked about in order");
            assert_eq!(memory(kept, 0x1000, 0x200), memory(all, 0x1000, 0x200));
        }
        assert!(left_out > 1000, "{left_out} writes left out");
    }

    fn dispatches() -> NativeList<Capture> {
        let mut list = NativeList::default();
        list.set_compute_pipeline(&Rc::new(ComputePso { pso: (), threads: [64, 1, 1], binding: None }));
        list
    }

    /// The title's markers as its lists hold them, before each pass: the dispatches around the ones
    /// written over go to the GPU as one pass, with the title's barrier between them; the last
    /// marker and the write of another word stay where they were.
    #[test]
    fn dispatches_around_a_marker_written_over_share_a_pass() {
        if !on() {
            return;
        }
        let host = NativeHost::new(Capture::default());
        let mem = vec![0u8; 0x4000].into_boxed_slice();
        let title = aliased_pool(&host, &mem);
        let (marker, slot) = (title + 0x54, title + 0x100);
        let mut list = dispatches();
        list.write_value(marker, 0xd4b0_9cdf, 4);
        list.dispatch(1, 1, 1).unwrap();
        list.dispatch(1, 1, 1).unwrap();
        list.barrier();
        list.write_value(marker, 0xa728_068f, 4);
        list.dispatch(1, 1, 1).unwrap();
        list.write_value(marker, 0x6bf8_beec, 4);
        list.dispatch(1, 1, 1).unwrap();
        list.write_value(slot, 0x66b, 8);
        list.dispatch(1, 1, 1).unwrap();
        let mut second = dispatches();
        second.write_value(marker, 0x8369_aa68, 4);
        second.dispatch(1, 1, 1).unwrap();
        host.execute(&(), &[&list, &second], &[], &[]).unwrap();

        assert_eq!(*host.backend.passes.borrow(), [("compute", 4), ("blit", 3), ("compute", 1), ("blit", 4), ("compute", 1)]);
        use BarrierBefore::{None as NoBarrier, Title};
        assert_eq!(host.backend.compute_barriers.borrow()[0], [NoBarrier, NoBarrier, Title, NoBarrier]);
        let at = mem.as_ptr() as u64;
        let fills = host.backend.fills.borrow().iter().map(|&(p, len, byte)| (p as u64, len, byte)).collect::<Vec<_>>();
        let bytes = memory(fills, at, 0x200);
        assert_eq!(bytes[0x54..0x58], 0x8369_aa68u32.to_le_bytes());
        assert_eq!(bytes[0x100..0x108], 0x66bu64.to_le_bytes());
        assert!(mem.iter().all(|b| *b == 0), "the GPU's to write, not the host's");
    }

    /// Draws into the same targets on either side of a marker written over: one pass, unless the
    /// title recorded a barrier there, which only a pass of their own can keep.
    #[test]
    fn draws_around_a_marker_written_over_share_a_pass_unless_a_barrier_is_there() {
        if !on() {
            return;
        }
        for (barrier, passes) in [(false, vec![("render", 2), ("blit", 1)]), (true, vec![("render", 1), ("render", 1), ("blit", 1)])] {
            let host = NativeHost::new(Capture::default());
            let mem = vec![0u8; 0x4000].into_boxed_slice();
            let title = aliased_pool(&host, &mem);
            let mut list = NativeList::default();
            list.set_graphics_pipeline(&Rc::new(()), Topology::Triangles);
            list.set_render_targets(&[Rc::new(TextureDesc::d2(Format::Rgba8Unorm, 1, 1))], None);
            list.draw_instanced(3, 1, 0, 0).unwrap();
            list.write_value(title + 0x54, 0xd4b0_9cdf, 4);
            if barrier {
                list.barrier();
            }
            list.draw_instanced(3, 1, 0, 0).unwrap();
            list.write_value(title + 0x54, 0, 4);
            host.execute(&(), &[&list], &[], &[]).unwrap();
            assert_eq!(*host.backend.passes.borrow(), passes, "barrier: {barrier}");
        }
    }

    /// A submission the GPU never got is paid what its writes leave: the last of each word.
    #[test]
    fn a_lost_submission_is_paid_the_last_write_of_each_word() {
        let backend = Capture::default();
        backend.refuse.replace(Some((false, Vec::new())));
        let host = NativeHost::new(backend);
        let mem = vec![0u8; 0x4000].into_boxed_slice();
        let title = aliased_pool(&host, &mem);
        let mut list = NativeList::default();
        list.write_value(title + 0x54, 0xd4b0_9cdf, 4);
        list.write_value(title + 0x100, 0x1_0000_066b, 8);
        list.write_value(title + 0x54, 0xa728_068f, 4);
        assert!(host.execute(&(), &[&list], &[], &[]).is_err());
        assert_eq!(mem[0x54..0x58], 0xa728_068fu32.to_le_bytes());
        assert_eq!(mem[0x100..0x108], 0x1_0000_066bu64.to_le_bytes());
    }
}
