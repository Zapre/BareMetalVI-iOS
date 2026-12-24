//! Reads title texture memory and stages data for the host upload.
use super::*;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// Reads put off so far because the allocator refused them room ([`refused`]).
static REFUSED: AtomicU64 = AtomicU64::new(0);

#[cfg(not(target_vendor = "apple"))]
type Bands = (Vec<Level>, u32);
#[cfg(not(target_vendor = "apple"))]
type Detiled = (Vec<Level>, u32, Result<(), String>);

impl Job {
    /// Reads its memory into `tiled` (kept from job to job: a fresh buffer each time maps and
    /// faults in new pages) and detiles it unless it is what the host texture holds. `None` when
    /// the allocator refused the room to read or detile it: nothing was read ([`refused`]).
    pub(super) fn read(&self, tiled: &mut Vec<u8>) -> Option<Ready> {
        archive::compare(self);
        if let Some(own) = &self.own {
            return self.read_own(own, tiled);
        }
        // Room first: a refused allocation here ended a phone run with 0.56 GB still under the
        // app's memory limit (11 MiB, launch 1797520401).
        let short = self.read_size != self.size;
        if short && (self.read_size > self.size || self.size as u64 != self.layout.size) {
            return None;
        }
        if !room_in(tiled, self.read_size) {
            return None;
        }
        let started = std::time::Instant::now();
        // Sampled before the whole read: a write between the two is then a change to the next
        // probe, not part of what it compares with.
        let probe = probe_hash(
            Some(&self.pools),
            self.memory,
            self.read_size,
            Some(&self.layout),
            false,
            self.partial,
            tiled,
        );
        if tiled.len() < self.read_size {
            tiled.resize(self.read_size, 0);
        }
        let tiled = &mut tiled[..self.read_size];
        let unreadable = retained::read_part(Some(&self.pools), self.memory, self.size, 0, tiled, self.partial);
        let read = started.elapsed();
        let hash = crate::native::content_hash::hash(tiled);
        let changed = self.last != Some(hash);
        // #14: the part hashes of a change, recorded at its upload; with those of what the host
        // texture holds, only the parts that differ are detiled.
        let parts = self.parts.as_ref().filter(|_| changed).and_then(|before| {
            let parts = subresource::Parts::of(&self.layout, self.dimension, tiled.len())?;
            let now = parts.hash(tiled);
            Some((parts, before.clone(), now))
        });
        let hashed = started.elapsed();
        let addressable = self.layout.addressable();
        let blank = changed && addressable && is_all_zero(tiled);
        // Detiling a change asks for about its size again, a level at a time.
        if changed && !(blank && self.uploaded_mips == 0) && !room(self.read_size) {
            return None;
        }
        #[cfg(target_vendor = "apple")]
        let mut comparison = self
            .snapshot
            .as_ref()
            .filter(|_| changed)
            .map(|snapshot| snapshot.compare(self, tiled, unreadable, blank));
        #[cfg(target_vendor = "apple")]
        let bands = comparison.as_mut().and_then(|c| c.bands.take());
        // The parts are narrowed against `self.last`: `sync_apply` drops them if that moved.
        #[cfg(target_vendor = "apple")]
        let narrowed = parts.as_ref().filter(|_| bands.is_none() && !(blank && self.uploaded_mips == 0)).and_then(
            |(parts, before, now)| {
                subresource::detile_parts(&self.layout, self.format, tiled, parts, before.as_deref()?, now, self.skip)
            },
        );
        #[cfg(target_vendor = "apple")]
        let row_base = (bands.is_some() || narrowed.is_some()).then_some(self.last).flatten();
        #[cfg(not(target_vendor = "apple"))]
        let (bands, narrowed): (Option<Bands>, Option<Detiled>) = (None, None);
        let levels = changed.then(|| {
            if let Some((bands, mips)) = bands {
                (bands, mips, Ok(()))
            } else if blank && self.uploaded_mips == 0 {
                // Guess: fresh host textures start zeroed (`MTLStorageMode::Shared`; Metal does not
                // document it, see docs/native-host.md), so a never-uploaded
                // all-zero texture needs neither staging allocation, CPU detile, nor `replaceRegion`.
                crate::native::dropped_work::ZERO_TEXTURE_READS
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                (Vec::new(), 0, Ok(()))
            } else if let Some(narrowed) = narrowed {
                narrowed
            } else {
                detile_changed(
                    &self.layout,
                    self.dimension,
                    self.format,
                    tiled,
                    self.uploaded_mips,
                    self.skip,
                    short,
                )
            }
        });
        #[cfg(target_vendor = "apple")]
        if self.read_size < self.size {
            memory_trace::retained_read(self.size, self.read_size, self.last.is_none());
        }
        Some(Ready {
            #[cfg(target_vendor = "apple")]
            comparison,
            #[cfg(target_vendor = "apple")]
            row_base,
            own: None,
            same_levels: false,
            key: self.key,
            serial: self.serial,
            bytes: self.read_size,
            hash,
            probe,
            unreadable,
            filled: self.filled(unreadable, self.skip),
            blank,
            levels,
            parts: parts.map(|(_, _, now)| (self.skip, now)),
            cost: [read, hashed - read, started.elapsed() - hashed],
        })
    }
}

/// Whether `tiled` holds `size` bytes or was given room for them; the allocator may refuse.
pub(super) fn room_in(tiled: &mut Vec<u8>, size: usize) -> bool {
    size <= tiled.len() || tiled.try_reserve_exact(size - tiled.len()).is_ok()
}

/// Whether the allocator gives `bytes` of room now (given back at once).
pub(super) fn room(bytes: usize) -> bool {
    let mut probe = Vec::<u8>::new();
    let given = probe.try_reserve_exact(bytes).is_ok();
    // Kept from the optimiser, which may remove an allocation nothing uses.
    std::hint::black_box(&mut probe);
    given
}

/// The allocator refused room to read texture `key` (`bytes` of title memory): instead of ending
/// the app, the read waits for the next sync (its key is dirty again), and memory pressure is
/// raised, so that sync first gives up what can be made again (`pressure.rs`).
pub(super) fn refused(key: usize, bytes: usize) {
    watch(|w| {
        w.dirty.insert(key);
    });
    baremetal_metal::pressure::allocation_refused();
    let n = REFUSED.fetch_add(1, Relaxed) + 1;
    if n <= 4 || n.is_power_of_two() {
        tracing::warn!(key, bytes, refused = n, "texture read put off: the allocator refused room for it; memory pressure raised");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::host::mirror_tests::Recording;
    use baremetal_formats::texture::{Desc, Swizzle};

    /// A read the allocator refuses room for gives `prepare` nothing for its texture, marks it
    /// dirty for the next sync and raises memory pressure, where it used to end the app.
    #[test]
    fn a_read_refused_room_waits_for_the_next_sync() {
        let desc = Desc {
            dimension: Dimension::Tex2d,
            width: 64,
            height: 64,
            depth: 1,
            mips: 1,
            element_bytes: 4,
            block: 1,
            samples: 1,
            swizzle: Swizzle::LINEAR,
        };
        let layout = Layout::new(&desc).unwrap();
        let mem = vec![0x5au8; layout.size as usize];
        let mut t = Title::new(Recording::default(), Arc::new(PoolTable::default()));
        let info = TextureInfo {
            dimension: Dimension::Tex2d,
            format: 28,
            width: 64,
            height: 64,
            depth_or_layers: 1,
            flags: 0,
            layout,
            memory: mem.as_ptr(),
            size: mem.len(),
        };
        t.texture_created(7, info);
        assert!(t.realize(7));
        let mut jobs = t.jobs(vec![7]);
        assert_eq!(jobs.len(), 1);
        assert_eq!(prepare(&jobs).ready.len(), 1, "read with room");
        // More than any allocator gives.
        jobs[0].size = isize::MAX as usize;
        jobs[0].read_size = jobs[0].size;
        watch(|w| w.dirty.remove(&7));
        let before = REFUSED.load(Relaxed);
        assert!(prepare(&jobs).ready.is_empty(), "nothing read");
        assert_eq!(REFUSED.load(Relaxed), before + 1);
        assert!(watch(|w| w.dirty.remove(&7)), "read again at the next sync");
        // Off Apple nothing else takes the pressure.
        #[cfg(not(target_vendor = "apple"))]
        assert!(baremetal_metal::pressure::take().is_some_and(|p| p.refused_allocations >= 1), "pressure raised");
    }
}
