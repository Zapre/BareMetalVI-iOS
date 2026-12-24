//! `BAREMETAL_TEXTURE_FILL_FIRST=1`: a texture made again is filled before anything shows it.
//!
//! [`Title::replace_levels`] gives a key its new host texture at once and queues the fill. Heap
//! entries are read by the GPU while it runs, so work in flight sampled the empty texture until
//! the upload came, and one whose pages the title had unmapped since was filled with zeros: a
//! texture the budget had shrunk came back black when it was looked at again. With the switch the
//! key gets a [`Wish`] instead. The same sync reads the levels wanted ([`Job::read_own`]); only a
//! read that found all of them makes the new texture, uploads it and then rewrites the entries.
//! Otherwise the old copy goes on being shown. The old texture lives on in the heaps' retired
//! lists until the work that may read it is done, as for any entry written over.
//!
//! Two more rules, under the same switch: a texture's upload in place never puts zeros of pages
//! that were unmapped since over texels it has ([`lost`]), and levels that are mapped but still
//! all zero under coarser ones that are not count as not there yet ([`filled_from`]).

use super::super::host::DescriptorBackend;
use super::*;
use crate::native::content_hash::{self, Hash};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// When heap entries may take another host texture (`BAREMETAL_TEXTURE_SWAP_WAIT`).
#[path = "swap.rs"]
pub(super) mod swap;

/// Syncs until a key whose title memory did not hold what a wish asked for may be asked again,
/// doubled each time up to the longest wait.
const FIRST_WAIT: u64 = 16;
const LONGEST_WAIT: u64 = 512;

/// Why a title texture gets a new host texture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::native) enum Why {
    /// The budget leaves levels off (`shrink.rs`).
    Shrunk,
    /// Finer levels were mapped since it was made ([`Title::upgrade_trimmed_textures`]).
    Upgraded,
    /// One the budget had shrunk is named again or fits again ([`Title::restore_shrunk`]).
    Restored,
    /// One the budget's last resort had cut gets back the size it had (`patience.rs`).
    Uncut,
    /// Its memory holds something else (`marks.rs`).
    Changed,
}

/// A host texture title texture `key` is to get, shown only once it is filled.
pub(in crate::native) struct Wish<T> {
    why: Why,
    /// Top title levels to leave off.
    dropped: usize,
    /// The copy it takes the place of ([`Tracked::serial`]).
    serial: u64,
    /// Made, and being filled.
    made: Option<(Rc<T>, TextureDesc)>,
    /// The sync that asked for it.
    asked: u64,
    /// `swap.rs`: one that waited already was filled again, and it goes on with its mark; and since
    /// when it, or one it takes the place of, has waited.
    named: Option<u64>,
    since: Option<std::time::Instant>,
    /// `swap.rs`: its memory was written since it was asked for, so its read does not wait for room;
    /// and made for the submission being made, with nothing in flight that read the copy there is.
    rewritten: bool,
    unread: bool,
}

impl<T> Wish<T> {
    fn new(why: Why, dropped: usize, serial: u64, asked: u64) -> Self {
        Self { why, dropped, serial, made: None, asked, named: None, since: None, rewritten: false, unread: false }
    }
}

/// A key a wish was refused for.
struct Later {
    /// The sync that may ask again, and the wait it comes after.
    at: u64,
    wait: u64,
    /// [`Incoming::due`] has listed it.
    listed: bool,
}

/// The wishes of a title, by the key that owns the copy.
pub(in crate::native) struct Incoming<T> {
    pub(in crate::native) fill_first: bool,
    /// `BAREMETAL_TEXTURE_FILL_COPIED`: the same for a texture a GPU copy gives all its levels
    /// ([`Title::full_levels`]).
    pub(super) fill_copied: bool,
    wishes: FastMap<usize, Wish<T>>,
    /// Filled textures whose turn to be shown has not come (`swap.rs`).
    pub(super) swap: swap::Swap<T>,
    later: FastMap<usize, Later>,
    /// The first sync at which a wait of `later` not listed yet ends.
    next: u64,
}

impl<T> Incoming<T> {
    pub(in crate::native) fn from_env() -> Self {
        Self {
            fill_first: baremetal_core::switches::TEXTURE_FILL_FIRST.on(),
            fill_copied: baremetal_core::switches::TEXTURE_FILL_COPIED.on(),
            wishes: FastMap::default(),
            swap: swap::Swap::new(baremetal_core::switches::TEXTURE_SWAP_WAIT.on()),
            later: FastMap::default(),
            next: u64::MAX,
        }
    }

    /// The keys whose wait after a refused wish has ended by sync `serial`, each listed once.
    fn due(&mut self, serial: u64) -> Vec<usize> {
        if serial < self.next {
            return Vec::new();
        }
        let mut keys = Vec::new();
        self.next = u64::MAX;
        for (&key, l) in &mut self.later {
            if l.listed {
                continue;
            }
            if serial >= l.at {
                l.listed = true;
                keys.push(key);
            } else {
                self.next = self.next.min(l.at);
            }
        }
        keys
    }

    /// Texture `key` is gone, or has another copy now.
    pub(super) fn forget(&mut self, key: usize) {
        self.swap.forget(key);
        if !self.wishes.is_empty() {
            self.wishes.remove(&key);
        }
        if !self.later.is_empty() {
            self.later.remove(&key);
        }
    }

    /// Whether a new copy of texture `key` is on its way: its memory is read for that.
    pub(super) fn is_wished(&self, key: usize) -> bool {
        self.wishes.contains_key(&key)
    }

    /// The memory of texture `key`, for which there is a wish, holds other contents now.
    pub(super) fn rewritten(&mut self, key: usize) {
        if let Some(w) = self.wishes.get_mut(&key) {
            w.rewritten = true;
        }
    }

    fn is_wished_small(&self, key: usize) -> bool {
        self.wishes.get(&key).is_some_and(|w| w.why == Why::Shrunk)
    }

    /// Whether texture `key` gets another copy: one is wished for, or filled and waiting (`swap.rs`).
    pub(super) fn is_coming(&self, key: usize) -> bool {
        self.wishes.contains_key(&key) || self.swap.contains(key)
    }

    /// What texture `key` was refused for may be there now.
    pub(super) fn ask_now(&mut self, key: usize) {
        self.later.remove(&key);
    }

    #[cfg(test)]
    pub(super) fn why(&self, key: usize) -> Option<Why> {
        self.wishes.get(&key).map(|w| w.why)
    }
}

/// What a wish asks of [`Job::read_own`] besides what every job says.
pub(super) struct Own {
    /// The copy shows texels: memory that is all zeros does not take their place.
    picture: bool,
    /// Every level wanted must hold texels: the copy has them all.
    exact: bool,
    /// What the copy was read from, when the read is of the levels it has.
    last: Option<Hash>,
    /// The bytes the copy was read from, and their hash.
    copy: Option<(usize, Hash)>,
    /// The bytes a copy without its top `skip + i` levels is read from ([`Tracked::sync_size_at`]).
    sizes: Vec<usize>,
}

/// What title memory held for a wish.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Found {
    /// Not all of it is mapped.
    Missing,
    /// Zeros, and the copy has texels.
    Blank,
    /// What the copy was read from.
    Same,
    /// All of it, for a texture without its top this many levels.
    New(usize),
}

/// Since the last line ([`say`]): made whole again, given finer levels, shrunk, shrunk from the
/// copy because memory no longer held it, wishes refused, uploads refused ([`lost`]), and given
/// new contents (`marks.rs`).
static DONE: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

fn say() {
    static SAID: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if said.is_some_and(|t| t.elapsed().as_secs() < 10) {
        return;
    }
    *said = Some(std::time::Instant::now());
    let n = |i: usize| DONE[i].swap(0, Relaxed);
    tracing::info!(
        restored = n(0),
        upgraded = n(1),
        shrunk = n(2),
        shrunk_from_copy = n(3),
        kept = n(4),
        zeros_kept_out = n(5),
        new_contents = n(6),
        "textures made again and shown once filled, and those that kept their picture because title memory did not hold it, since the last line"
    );
}

/// Bytes at the start of a slice that hold its levels from `skip` down: the coarse levels lie
/// first and the finest last, and the levels of a tail share its block.
pub(super) fn kept_end(layout: &Layout, skip: usize) -> usize {
    match skip.min(layout.first_tail_mip as usize) {
        0 => layout.slice_size as usize,
        n => layout.mips[n - 1].offset as usize,
    }
}

/// Bytes of the levels from `skip` down, and how many of them are mapped.
fn mapped_levels(pools: &PoolTable, memory: usize, layout: &Layout, skip: usize) -> (usize, usize) {
    let (slices, slice, end) = (layout.slices.max(1) as usize, layout.slice_size as usize, kept_end(layout, skip));
    (slices * end, (0..slices).map(|s| pools.mapped_len(memory + s * slice, end)).sum())
}

/// Whether every byte of the levels from `skip` down is mapped.
fn levels_mapped(pools: &PoolTable, memory: usize, layout: &Layout, skip: usize) -> bool {
    let (bytes, mapped) = mapped_levels(pools, memory, layout, skip);
    bytes == mapped
}

/// The last level that may become the top of a copy of `info`: the first of its tail.
fn last_top(info: &TextureInfo) -> usize {
    (info.layout.first_tail_mip as usize).min(info.layout.mips.len().saturating_sub(1))
}

/// The fewest top levels to leave off `info`, at least `floor`, for the rest to be mapped whole
/// ([`mapped_mip_drop`] counts a level with one mapped page as there); `None` when not even its
/// coarsest levels are. Memory outside the pools: `floor`, and the read says whether it is there.
pub(super) fn finest_mapped(info: &TextureInfo, pools: &PoolTable, floor: usize) -> Option<usize> {
    let memory = info.memory as usize;
    if !pools.any_mapped(memory as u64, info.size as u64) {
        return Some(floor);
    }
    let last = if info.dimension == Dimension::Tex3d || info.written_kind() { floor } else { last_top(info).max(floor) };
    (floor..=last).find(|&skip| levels_mapped(pools, memory, &info.layout, skip))
}

/// The first level from `skip` with texels in it, `detiled` being those [`detile_changed`] did not
/// find all zero. Guess: a level of zeros over coarser ones that are not is one the title mapped
/// and has not filled yet, since the coarser ones are averages of it.
fn filled_from(layout: &Layout, skip: usize, detiled: u32) -> usize {
    let last = (layout.first_tail_mip as usize).min(layout.mips.len().saturating_sub(1));
    (skip..last).find(|&mip| mip >= 32 || detiled & (1 << mip) != 0).unwrap_or(last.max(skip))
}

/// What title memory held when a host texture was read from it.
#[derive(Clone, Copy, Default)]
pub(super) struct Filled {
    /// Bytes of its levels that were mapped; `usize::MAX` for a picture taken over whole.
    held: usize,
}

impl Filled {
    /// Bytes of its levels that were mapped.
    pub(super) fn held(self) -> usize {
        self.held
    }
}

/// Whether a read that found `now` must not be uploaded into `t`: its picture was filled from more
/// of its memory, so what is missing was unmapped since, and would come out as zeros.
pub(super) fn lost<B: ResourceBackend>(t: &Tracked<B>, now: Filled) -> bool {
    t.uploads > 0 && !t.blank && !t.info.render_target() && now.held < t.filled.held
}

/// Books a read [`lost`] refused: the picture stays, and the next probe and scanner round compare
/// with what is there now, not with what is gone.
pub(super) fn keep_picture<B: ResourceBackend>(t: &mut Tracked<B>, probe: Hash) {
    t.partial = true;
    t.skipped = 0;
    t.probe = Some(probe);
    DONE[5].fetch_add(1, Relaxed);
    say();
}

impl Job {
    /// What a read of the levels from `skip` down found there.
    pub(super) fn filled(&self, unreadable: bool, skip: usize) -> Filled {
        let held = if unreadable {
            mapped_levels(&self.pools, self.memory, &self.layout, skip).1
        } else {
            self.layout.slices.max(1) as usize * kept_end(&self.layout, skip)
        };
        Filled { held }
    }

    /// The read for a [`Wish`]: what title memory holds of the levels wanted, detiled for a fresh
    /// texture when all of it is there. `None` when the allocator refused room ([`Job::read`]).
    pub(super) fn read_own(&self, own: &Own, tiled: &mut Vec<u8>) -> Option<Ready> {
        let short = self.read_size != self.size;
        if (short && (self.read_size > self.size || self.size as u64 != self.layout.size))
            || !staging::room_in(tiled, self.read_size)
        {
            return None;
        }
        let started = std::time::Instant::now();
        let probe = probe_hash(Some(&self.pools), self.memory, self.read_size, Some(&self.layout), false, self.partial, tiled);
        if tiled.len() < self.read_size {
            tiled.resize(self.read_size, 0);
        }
        let tiled = &mut tiled[..self.read_size];
        let unreadable = retained::read_part(Some(&self.pools), self.memory, self.size, 0, tiled, self.partial);
        let read = started.elapsed();
        let hash = content_hash::hash(tiled);
        let hashed = started.elapsed();
        let mut ready = Ready {
            #[cfg(target_vendor = "apple")]
            comparison: None,
            #[cfg(target_vendor = "apple")]
            row_base: None,
            own: Some(Found::Missing),
            same_levels: false,
            key: self.key,
            serial: self.serial,
            bytes: self.read_size,
            hash,
            probe,
            unreadable,
            filled: Filled::default(),
            blank: false,
            levels: None,
            parts: None,
            cost: [read, hashed - read, std::time::Duration::ZERO],
        };
        if !self.layout.addressable() || (unreadable && !levels_mapped(&self.pools, self.memory, &self.layout, self.skip)) {
            return Some(ready);
        }
        if own.last == Some(hash) {
            ready.own = Some(Found::Same);
            return Some(ready);
        }
        let blank = is_all_zero(tiled);
        if blank && own.picture {
            ready.own = Some(Found::Blank);
            return Some(ready);
        }
        // Detiling asks for about its size again, a level at a time.
        if !blank && !staging::room(self.read_size) {
            return None;
        }
        let (mut levels, mips, detiled) = if blank {
            (Vec::new(), 0, Ok(()))
        } else {
            detile_changed(&self.layout, self.dimension, self.format, tiled, 0, self.skip, short)
        };
        ready.cost[2] = started.elapsed() - hashed;
        if detiled.is_err() {
            return Some(ready);
        }
        let first = if blank { self.skip } else { filled_from(&self.layout, self.skip, mips) };
        if own.exact && first != self.skip {
            return Some(ready);
        }
        let off = (first - self.skip).min(own.sizes.len() - 1);
        for level in &mut levels {
            level.mip -= off;
        }
        let size = own.sizes[off];
        if size != self.read_size {
            // The copy is read from fewer bytes than were read here: its hash and its samples are
            // of those, as every later look at it takes them.
            let kept = &tiled[..size];
            ready.hash = content_hash::hash(kept);
            ready.probe = probe_hash(None, kept.as_ptr() as usize, size, Some(&self.layout), false, false, &mut Vec::new());
        }
        ready.same_levels = own.copy.is_some_and(|(size, last)| {
            hash == last || size < self.read_size && content_hash::hash(&tiled[..size]) == last
        });
        ready.unreadable = unreadable && self.pools.mapped_len(self.memory, size) < size;
        ready.filled = self.filled(unreadable, self.skip + off);
        ready.own = Some(Found::New(self.skip + off));
        ready.bytes = size;
        ready.blank = blank;
        ready.levels = Some((levels, mips, detiled));
        Some(ready)
    }
}

impl<B: PresentBackend + DescriptorBackend> Title<B> {
    /// Whether a new copy of texture `key` is filled before it is shown: with the switch, and when
    /// the one it has was filled itself (an empty one is worth no wait).
    pub(super) fn fills_first(&self, key: usize) -> bool {
        self.incoming.fill_first && self.textures.get(&key).is_some_and(|t| t.uploads > 0)
    }

    /// Texture `key` is to be made again without its top `dropped` levels. `false` when its
    /// contents are the GPU's.
    fn wish(&mut self, key: usize, why: Why, dropped: usize) -> bool {
        let Some(t) = self.textures.get(&key).filter(|t| !t.kept_from_memory()) else { return false };
        self.incoming.wishes.insert(key, Wish::new(why, dropped, t.serial, self.sync_serial));
        true
    }

    /// The keys a sync reads besides those found changed: never filled, and those with a wish.
    pub(super) fn take_unloaded(&mut self) -> FastSet<usize> {
        self.show_turns();
        let mut keys = std::mem::take(&mut self.unloaded);
        if self.incoming.wishes.is_empty() {
            return keys;
        }
        let over = |(k, w): &(&usize, &Wish<B::Texture>)| {
            self.textures.get(k).is_none_or(|t| t.serial != w.serial || t.kept_from_memory())
        };
        let over: Vec<usize> = self.incoming.wishes.iter().filter(over).map(|(&k, _)| k).collect();
        for key in over {
            self.drop_wish(key);
        }
        let anothers: Vec<usize> = self.incoming.wishes.iter().filter(|(k, w)| w.made.is_none() && self.is_anothers(**k)).map(|(&k, _)| k).collect();
        for key in anothers {
            self.drop_anothers(key);
        }
        keys.extend(self.wishes_to_read());
        keys
    }

    /// The wish for such a texture comes to nothing; new contents are asked for again once work names it.
    fn drop_anothers(&mut self, key: usize) {
        let changed = self.incoming.wishes.get(&key).is_some_and(|w| w.why == Why::Changed);
        self.drop_wish(key);
        if changed {
            watch(|w| w.dirty.insert(key));
        }
    }

    /// What the wish for texture `key` asks of its read, and the levels it leaves off.
    pub(super) fn own_read(&self, key: usize, t: &Tracked<B>) -> Option<(usize, Own)> {
        if self.incoming.wishes.is_empty() {
            return None;
        }
        let w = self.incoming.wishes.get(&key).filter(|w| w.serial == t.serial && w.made.is_none())?;
        // Levels may be left off besides only where a texture may lack its top ones at all.
        let whole = self.full.contains(&key) || t.info.dimension == Dimension::Tex3d || t.info.written_kind();
        let last = if whole { w.dropped } else { last_top(&t.info).max(w.dropped) };
        let sizes = (w.dropped..=last).map(|d| t.sync_size_at(d)).collect();
        let last = t.last.filter(|_| w.why == Why::Changed && w.dropped == t.dropped);
        let copy = t.last.filter(|_| self.incoming.swap.on).map(|last| (t.sync_size(), last));
        Some((w.dropped, Own { picture: !t.blank, exact: w.why == Why::Shrunk, last, copy, sizes }))
    }

    /// Whether texture `key` may be wished for: none is waiting, and none was refused just now.
    pub(super) fn may_wish(&self, key: usize) -> bool {
        !self.incoming.wishes.contains_key(&key)
            && !self.incoming.swap.is_current(key)
            && self.incoming.later.get(&key).is_none_or(|l| self.sync_serial >= l.at)
    }

    /// Title memory did not hold what texture `key` was wished for: not asked again for a while.
    fn ask_later(&mut self, key: usize) {
        let wait = self.incoming.later.get(&key).map_or(FIRST_WAIT, |l| (l.wait * 2).min(LONGEST_WAIT));
        let at = self.sync_serial.saturating_add(wait);
        self.incoming.later.insert(key, Later { at, wait, listed: false });
        self.incoming.next = self.incoming.next.min(at);
        DONE[4].fetch_add(1, Relaxed);
    }

    /// The wish for texture `key` comes to nothing: it keeps the copy it has.
    fn drop_wish(&mut self, key: usize) {
        match self.incoming.wishes.remove(&key).map(|w| w.why) {
            // An earlier one that is small waits for its turn.
            Some(Why::Shrunk) if self.waits_small(key) => {}
            Some(Why::Shrunk) => {
                self.shrunk.remove(&key);
                self.trim_if_coarser(key);
            }
            Some(Why::Uncut) => self.patience.cut_again(key),
            _ => {}
        }
    }

    /// Texture `key` gets its missing levels when their pages are mapped, and at the next sync those
    /// mapped since its copy was asked for: the round over the trimmed textures that this mapping
    /// brought went by without it.
    pub(super) fn trim_if_coarser(&mut self, key: usize) {
        if self.textures.get(&key).is_some_and(|t| t.dropped > t.info.dropped_levels()) && self.trimmed.insert(key) {
            self.marks.finer.push(key);
        }
    }

    /// [`Title::shrink_by`] for a filled copy: smaller once the smaller one is filled. The bytes
    /// it will free (0: not wished for).
    pub(super) fn wish_smaller(&mut self, key: usize, dropped: usize) -> u64 {
        let Some(t) = self.textures.get(&key) else { return 0 };
        let Some(desc) = t.info.host_desc_without(dropped) else { return 0 };
        let frees = t.host_bytes.saturating_sub(host_texture_bytes(&desc));
        if frees == 0 || !self.wish(key, Why::Shrunk, dropped) {
            return 0;
        }
        self.trimmed.remove(&key);
        self.trimmed_queue.retain(|&k| k != key);
        self.shrunk.insert(key);
        frees
    }

    /// [`Title::restore_shrunk`] for a filled copy: whole again once the whole one is filled. One
    /// whose pages are gone stays as it is.
    pub(super) fn wish_whole(&mut self, key: usize) {
        let (wished, waits) = (self.incoming.is_wished_small(key), self.waits_small(key));
        if wished {
            self.drop_wish(key);
        }
        if waits {
            self.drop_waiting(key);
        }
        if wished || waits {
            return;
        }
        if self.waits_uncut(key) {
            self.drop_waiting(key);
        }
        // Whole instead of the size it had. It stays listed as cut until it is: its memory may be gone.
        if self.incoming.wishes.get(&key).is_some_and(|w| w.why == Why::Uncut && w.made.is_none()) {
            self.drop_wish(key);
        }
        if !self.may_wish(key) {
            return;
        }
        let Some(t) = self.textures.get(&key) else { return };
        let (floor, has) = (t.info.dropped_levels(), t.dropped);
        let levels = if self.full.contains(&key) { Some(0) } else { finest_mapped(&t.info, &self.host.memory(), floor) };
        match levels {
            Some(levels) if levels < has => {
                self.wish(key, Why::Restored, levels);
            }
            // It has what its pages hold: no longer small on purpose, but for want of them.
            Some(_) => {
                self.shrunk.remove(&key);
                self.trim_if_coarser(key);
            }
            None => self.ask_later(key),
        }
    }

    /// Texture `key`, which the last resort cut, gets back its levels from `levels` down once they
    /// are filled. `false` when it may not be asked for now.
    pub(super) fn wish_uncut(&mut self, key: usize, levels: usize) -> bool {
        self.may_wish(key) && self.wish(key, Why::Uncut, levels)
    }

    /// The memory of texture `key` holds other bytes than its copy (`marks.rs`): the copy is made
    /// again with the levels mapped now, as few of them as the budget left it, and no more than it
    /// has while its finest wait to be named (`tops`). `false` when not even its coarsest levels
    /// are all there.
    pub(super) fn wish_changed(&mut self, key: usize) -> bool {
        let Some(t) = self.textures.get(&key) else { return true };
        let waits = self.trimmed.contains(&key)
            && tops::waits(tops::on(), t.last_named_epoch, self.heap_read_lately(key), self.is_named(key));
        let floor = if waits || self.shrunk.contains(&key) { t.dropped } else { t.info.dropped_levels() };
        let levels = if self.full.contains(&key) { Some(0) } else { finest_mapped(&t.info, &self.host.memory(), floor) };
        levels.is_some_and(|levels| self.wish(key, Why::Changed, levels))
    }

    /// The textures that lack mapped levels a wish was refused for, whose wait has ended.
    pub(super) fn trimmed_due(&mut self) -> Vec<usize> {
        let mut keys = self.incoming.due(self.sync_serial);
        keys.retain(|k| self.trimmed.contains(k));
        keys
    }

    /// [`Title::upgrade_trimmed_textures`] for a filled copy: the finer levels mapped since, once
    /// they are filled.
    pub(super) fn wish_finer(&mut self, key: usize, pools: &PoolTable) {
        if self.incoming.is_wished(key) {
            // That one may come to nothing, and the round that brought this one is over then.
            self.marks.finer.push(key);
            return;
        }
        if !self.may_wish(key) {
            return;
        }
        let Some(t) = self.textures.get(&key) else { return };
        let (floor, has) = (t.info.dropped_levels(), t.dropped);
        let levels = if self.full.contains(&key) { Some(0) } else { finest_mapped(&t.info, pools, floor) };
        if let Some(levels) = levels.filter(|&l| l < has) {
            self.wish(key, Why::Upgraded, levels);
        }
    }

    /// The texture a read for a wish calls for, made and empty, with the levels to fill it from in
    /// `r`. `None` when there is none: released or replaced since, or memory did not hold it. A
    /// read that found only the levels the copy has is left in `r` as one for that copy
    /// ([`Ready::own`] is `None` then): they may have changed.
    pub(super) fn make_wished(&mut self, r: &mut Ready) -> Option<Rc<B::Texture>> {
        let found = r.own?;
        let w = self.incoming.wishes.get(&r.key).filter(|w| w.serial == r.serial)?;
        let (why, wanted) = (w.why, w.dropped);
        if self.is_anothers(r.key) {
            // Since it was read, or while.
            self.drop_anothers(r.key);
            return None;
        }
        let Some(t) = self.textures.get(&r.key).filter(|t| t.serial == r.serial && !t.kept_from_memory()) else {
            self.drop_wish(r.key);
            return None;
        };
        let dropped = match found {
            // The GPU's or another switch's by now: read again whole at the next sync.
            Found::New(d) if t.sync_size_at(d) != r.bytes => return None,
            Found::New(d) if d >= t.dropped && matches!(why, Why::Upgraded | Why::Restored | Why::Uncut) => {
                // The finer levels are mapped and still empty.
                if d == t.dropped {
                    r.own = None;
                }
                self.drop_wish(r.key);
                self.drop_behind(r.key);
                self.ask_later(r.key);
                return None;
            }
            Found::New(d) => d,
            Found::Missing | Found::Blank if why == Why::Shrunk => wanted,
            // A write that changed nothing: booked as any other read that found nothing new.
            Found::Same => {
                self.drop_wish(r.key);
                self.drop_changed(r.key);
                self.found_same(r.key);
                r.own = None;
                return None;
            }
            // Nothing to show instead (yet): unmapped again, or not filled.
            Found::Missing | Found::Blank if why == Why::Changed => {
                self.drop_wish(r.key);
                self.drop_behind(r.key);
                if found == Found::Blank {
                    self.zeros_found(r.key);
                } else if self.any_memory(r.key) {
                    // What there is of it: into the copy it has.
                    self.read_in_place(r.key);
                }
                return None;
            }
            Found::Missing | Found::Blank => {
                self.drop_wish(r.key);
                self.drop_behind(r.key);
                self.ask_later(r.key);
                if found == Found::Missing {
                    // Unmapped since the wish was made; what the copy shows may have changed.
                    watch(|w| w.dirty.insert(r.key));
                }
                say();
                return None;
            }
        };
        if !r.same_levels && why != Why::Shrunk && dropped <= t.dropped && self.goes_in_place(r, dropped) {
            if dropped == t.dropped {
                self.drop_wish(r.key);
                self.written_in_place(r.key);
                r.own = None;
                return None;
            }
            self.write_levels_it_has(r, dropped);
            r.same_levels = true;
        }
        let Some(desc) = t.info.host_desc_without(dropped) else {
            self.drop_wish(r.key);
            return None;
        };
        if !r.same_levels {
            let same = self.same_texture(r, dropped, why == Why::Shrunk);
            // A smaller one of levels nothing can be compared with is of the texture there is: the
            // budget shrinks what was not written lately.
            r.same_levels = same.unwrap_or(why == Why::Shrunk);
            if same == Some(true) && dropped < t.dropped {
                self.write_levels_it_has(r, dropped);
            }
        }
        if r.levels.is_none() {
            // Smaller, from the copy itself: its memory holds something else, or nothing.
            let Some((levels, mips)) = levels_of_copy(&self.host.backend, &t.texture, t.dropped, dropped, &desc) else {
                self.drop_wish(r.key);
                return None;
            };
            r.levels = Some((levels, mips, Ok(())));
            // The picture is whole, whatever memory held.
            r.filled.held = usize::MAX;
            DONE[3].fetch_add(1, Relaxed);
        }
        let (waited, named, since) = self.waited_for(r.key, dropped, r);
        let Some(tex) = waited.or_else(|| self.host.texture(&desc).ok()) else {
            self.drop_wish(r.key);
            if why == Why::Changed {
                self.no_room(r.key);
            } else if why != Why::Shrunk {
                self.ask_later(r.key);
            }
            return None;
        };
        let w = self.incoming.wishes.get_mut(&r.key).expect("looked up above");
        (w.dropped, w.named, w.since) = (dropped, named, since);
        w.made = Some((tex.clone(), desc));
        Some(tex)
    }

    /// The texture made for `key` is filled: it takes the old copy's place, and every entry that
    /// shows the old one is written again. Its serial, or `None` when the texture went meanwhile.
    pub(super) fn show_wished(&mut self, key: usize) -> Option<u64> {
        let w = self.incoming.wishes.get_mut(&key)?;
        let (why, dropped, serial) = (w.why, w.dropped, w.serial);
        let (tex, desc) = w.made.take()?;
        let current = self.textures.get(&key).is_some_and(|t| t.serial == serial && !t.kept_from_memory());
        if !current {
            self.drop_wish(key);
            return None;
        }
        self.incoming.wishes.remove(&key);
        self.incoming.later.remove(&key);
        let floor = self.textures[&key].info.dropped_levels();
        self.put_in_place(key, tex, dropped, &desc, floor)?;
        self.marks.not_refused(key);
        match why {
            Why::Shrunk => {}
            // Still smaller on purpose, until it is named, unless that was its whole size.
            Why::Uncut => {
                if dropped <= floor {
                    self.shrunk.remove(&key);
                }
            }
            Why::Restored | Why::Upgraded => {
                self.shrunk.remove(&key);
                self.trimmed.remove(&key);
                self.trim_if_coarser(key);
            }
            Why::Changed => {
                self.marks.shown(key, self.sync_serial);
                if self.marks.take_found(key)
                    && let Some(t) = self.textures.get_mut(&key)
                {
                    // Probed for a while, as after an upload in place: nobody hears of the next.
                    t.hot_until = self.sync_serial.wrapping_add(u64::from(HOT)).max(1);
                    self.hot_keys.push(key);
                }
                if !self.shrunk.contains(&key) {
                    self.trimmed.remove(&key);
                    self.trim_if_coarser(key);
                }
            }
        }
        DONE[match why {
            Why::Restored | Why::Uncut => 0,
            Why::Upgraded => 1,
            Why::Shrunk => 2,
            Why::Changed => 6,
        }]
        .fetch_add(1, Relaxed);
        say();
        self.textures.get(&key).map(|t| t.serial)
    }

    /// Texture `key` made again at once without its top `dropped` levels, out of the copy it has and
    /// not of its memory, which holds another texture by now: its entries show the small one, filled,
    /// from here on. It counts as shrunk, so it is made whole when work names it. `false` (nothing
    /// done) when there is no such texture.
    pub(super) fn cut_from_copy(&mut self, key: usize, dropped: usize) -> bool {
        let Some(t) = self.textures.get(&key) else { return false };
        let Some(desc) = t.info.host_desc_without(dropped) else { return false };
        let Some((levels, mips)) = levels_of_copy(&self.host.backend, &t.texture, t.dropped, dropped, &desc) else { return false };
        let (floor, last) = (t.info.dropped_levels(), t.last);
        let Ok(tex) = self.host.texture(&desc) else { return false };
        upload_levels(&self.host.backend, &tex, &levels);
        if !self.cut_waits(key, &tex, dropped, &desc, mips) {
            self.incoming.swap.shown_now(&tex);
            if self.put_in_place(key, tex, dropped, &desc, floor).is_none() {
                return false;
            }
            self.note_cut(key, mips, last);
        }
        self.trimmed.remove(&key);
        self.trimmed_queue.retain(|&k| k != key);
        self.shrunk.insert(key);
        true
    }

    /// Texture `key` shows a copy that was filled out of its last one, which was read from bytes
    /// hashed `last`.
    pub(super) fn note_cut(&mut self, key: usize, mips: u32, last: Option<Hash>) {
        let Some(t) = self.textures.get_mut(&key) else { return };
        // Its picture is whole. The hash is of what the large one was read from, more bytes than this
        // one would be: no look at its memory finds it unchanged.
        (t.uploads, t.uploaded_mips, t.last, t.filled.held) = (1, mips, last, usize::MAX);
    }

    /// The picture of texture `key` in its host texture `from`, which has none of the top `had`, as every level of one of `desc`: the levels it lacks are the
    /// next smaller one with each of its blocks four times. For a texture whose memory does not hold
    /// them. `None` for a volume.
    #[cfg(any(test, target_vendor = "apple"))]
    fn levels_for_whole(&self, key: usize, from: &B::Texture, had: usize) -> Option<Vec<Level>> {
        let info = &self.textures.get(&key)?.info;
        let desc = info.desc()?;
        let (mut levels, _) = levels_of_copy(&self.host.backend, from, had, had, &info.host_desc_without(had)?)?;
        levels.iter_mut().for_each(|l| l.mip += had);
        let (block, bytes) = desc.format.block();
        for mip in (0..had).rev() {
            let blocks = |side: usize| (side >> mip).max(1).div_ceil(block);
            let (wide, high) = (blocks(desc.width as usize), blocks(desc.height as usize));
            let mut larger = Vec::new();
            for l in levels.iter().filter(|l| l.mip == mip + 1) {
                let (from_wide, from_high) = (l.row / bytes, l.slice_pitch / l.row);
                let mut texels = Vec::with_capacity(wide * high * bytes);
                for y in 0..high {
                    let row = &l.texels[(y / 2).min(from_high - 1) * l.row..][..l.row];
                    for x in 0..wide {
                        texels.extend_from_slice(&row[(x / 2).min(from_wide - 1) * bytes..][..bytes]);
                    }
                }
                larger.push(Level { rows: None, mip, slice: l.slice, texels, row: wide * bytes, slice_pitch: wide * high * bytes });
            }
            levels.append(&mut larger);
        }
        Some(levels)
    }

    /// Fills texture `key`, just made with every level and shown by nothing yet: from title memory
    /// where all of it is there, else with the picture of its last one, `from`, which had none of the
    /// top `had` levels.
    #[cfg(any(test, target_vendor = "apple"))]
    pub(super) fn fill_whole(&mut self, key: usize, from: &B::Texture, had: usize) {
        let jobs = self.jobs(vec![key]);
        self.sync(jobs);
        if self.textures.get(&key).is_some_and(|t| t.uploads == 0 || t.blank || t.partial)
            && let Some(levels) = self.levels_for_whole(key, from, had)
            && let Some(t) = self.textures.get_mut(&key)
        {
            upload_levels(&self.host.backend, &t.texture, &levels);
            (t.uploads, t.uploaded_mips, t.blank, t.filled.held) = (t.uploads.max(1), u32::MAX, false, usize::MAX);
            self.blank_keys.retain(|&k| k != key);
        }
        if self.textures.get(&key).is_some_and(|t| t.last.is_none()) {
            self.unloaded.insert(key);
        }
    }

    /// Makes, fills and shows the textures `ready` was read for on behalf of wishes, and leaves
    /// their metadata to the caller's loop: their levels are uploaded, their serials the new ones.
    pub(super) fn settle_wishes(&mut self, ready: &mut Vec<Ready>) {
        if ready.iter().all(|r| r.own.is_none()) {
            return;
        }
        // With `swap.rs`, shown once all of them are filled and resident.
        let mut filled = Vec::new();
        for mut r in std::mem::take(ready) {
            if r.own.is_some()
                && let Some(tex) = self.make_wished(&mut r)
            {
                let Some((levels, mips, detiled)) = r.levels.take() else { continue };
                upload_levels(&self.host.backend, &tex, &levels);
                r.levels = Some((Vec::new(), mips, detiled));
                r.own = None;
                if self.incoming.swap.on {
                    filled.push(r);
                    continue;
                }
                let Some(serial) = self.show_wished(r.key) else { continue };
                r.serial = serial;
            }
            if r.own.is_none() {
                ready.push(r);
            }
        }
        ready.extend(self.show_in_turn(filled));
    }
}

#[cfg(target_vendor = "apple")]
impl Title<baremetal_metal::metal::Metal> {
    /// [`Self::settle_wishes`] up to the uploads, which the caller makes without the lock.
    pub(super) fn start_wishes(&mut self, ready: &mut Vec<Ready>) -> Vec<PendingUpload> {
        let mut uploads = Vec::new();
        if ready.iter().all(|r| r.own.is_none()) {
            return uploads;
        }
        for mut r in std::mem::take(ready) {
            if r.own.is_none() {
                ready.push(r);
                continue;
            }
            let Some(tex) = self.make_wished(&mut r) else {
                if r.own.is_none() {
                    ready.push(r);
                }
                continue;
            };
            let Some((levels, detiled_mips, detiled)) = r.levels.take() else { continue };
            uploads.push(PendingUpload {
                own: true,
                same_levels: r.same_levels,
                target: baremetal_metal::gfx::upload_target(&tex),
                read_size: r.bytes,
                levels,
                key: r.key,
                serial: r.serial,
                hash: r.hash,
                r_probe: r.probe,
                unreadable: r.unreadable,
                filled: r.filled,
                blank: r.blank,
                detiled_mips,
                detiled,
                comparison: None,
            });
        }
        uploads
    }

    /// The uploads [`Self::start_wishes`] listed are made: their textures are shown, and those
    /// whose title texture went meanwhile are dropped from the list.
    pub(super) fn show_wishes(&mut self, uploads: &mut Vec<PendingUpload>) {
        let waits = self.incoming.swap.on;
        let reads = uploads.iter().filter(|u| waits && u.own).map(PendingUpload::read).collect();
        let shown: FastMap<usize, u64> = self.show_in_turn(reads).iter().map(|r| (r.key, r.serial)).collect();
        uploads.retain_mut(|u| {
            if !u.own {
                return true;
            }
            let shown = if waits { shown.get(&u.key).copied() } else { self.show_wished(u.key) };
            u.serial = shown.unwrap_or(u.serial);
            shown.is_some()
        });
    }
}

#[cfg(target_vendor = "apple")]
impl PendingUpload {
    /// The read it was made from, its levels being uploaded.
    fn read(&self) -> Ready {
        Ready {
            comparison: None,
            row_base: None,
            own: None,
            same_levels: self.same_levels,
            key: self.key,
            serial: self.serial,
            bytes: self.read_size,
            hash: self.hash,
            probe: self.r_probe,
            unreadable: self.unreadable,
            filled: self.filled,
            blank: self.blank,
            levels: Some((Vec::new(), self.detiled_mips, self.detiled.clone())),
            parts: None,
            cost: Default::default(),
        }
    }
}

/// The levels of host texture `from`, which has none of the title's top `had`, that one without the title's top `dropped` levels (`desc`)
/// keeps, read back, and the title levels they are. `None` for a volume, whose depth halves too.
fn levels_of_copy<B: ResourceBackend>(backend: &B, from: &B::Texture, had: usize, dropped: usize, desc: &TextureDesc) -> Option<(Vec<Level>, u32)> {
    let off = dropped.checked_sub(had)?;
    let slices = match desc.dim {
        TexDim::D2 => 1,
        TexDim::D2Array => desc.depth_or_layers,
        TexDim::D3 => return None,
    };
    let (block, _) = desc.format.block();
    let (mut levels, mut mips) = (Vec::new(), 0u32);
    for mip in 0..desc.mips {
        let row = desc.format.row_bytes((desc.width >> mip).max(1));
        let slice_pitch = row * (desc.height >> mip).max(1).div_ceil(block);
        for slice in 0..slices {
            let mut texels = vec![0u8; slice_pitch];
            backend.read_texture(from, mip + off, slice, &mut texels, row, slice_pitch);
            levels.push(Level { rows: None, mip, slice, texels, row, slice_pitch });
        }
        mips |= 1u32.checked_shl((mip + dropped) as u32).unwrap_or(0);
    }
    Some((levels, mips))
}

#[cfg(test)]
#[path = "incoming_tests.rs"]
pub(super) mod tests;
