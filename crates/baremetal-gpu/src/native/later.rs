//! Calls that change the title's state without waiting for its lock (#127), over any backend.
//!
//! What such a call would do under the lock is queued ([`Later`]), and whoever takes the lock next
//! does it first, in the order the calls were made. The title's state is read and changed by the
//! lock's holder alone, so nothing sees it as it was before a call that has returned. The queue is
//! the one descriptor creations and copies wait in already: a view made of a texture comes after
//! the texture.
//!
//! What a call takes from outside the title's state it takes when it is made: descriptions, view
//! records, footprints. A call whose work reads title memory cannot wait here: the title may
//! change it as soon as the call returns. That is the release of a texture
//! (`Title::follow_memory`).
//!
//! **Commands.** A copy or an unordered access clear needs the host textures of its resources,
//! which only the lock's holder can make. The list keeps its place ([`Late`]), and the holder
//! fills it in. The list is submitted under the lock too, after the call, so it is filled by then.
//!
//! **Lifetimes.** A resource object is freed by the work that releases it. Its address names no
//! other object before that, so work queued earlier finds the object it means.

use super::host::DescriptorBackend;
use super::list::{Cmd, NativeList};
use super::title::Title;
use baremetal_backend::resources::{GraphicsBackend, PresentBackend};
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, OnceLock};

/// Work for the lock's next holder.
pub(super) type UnderLock<B> = Box<dyn FnOnce(&mut Title<B>) + Send>;

/// What waits for the lock's next holder: descriptor mirrors (`M`), of which there are thousands
/// and which are done a run at a time, and other work between them.
pub(super) struct Later<M, W> {
    mirrors: Vec<M>,
    /// Each with the number of mirrors queued before it.
    work: Vec<(usize, W)>,
}

impl<M, W> Default for Later<M, W> {
    fn default() -> Self {
        Later::new()
    }
}

/// The next thing to do: a run of mirrors with no work in between, or one piece of work.
pub(super) enum Next<'a, M, W> {
    Mirrors(&'a [M]),
    Work(W),
}

impl<M, W> Later<M, W> {
    pub(super) const fn new() -> Self {
        Later {
            mirrors: Vec::new(),
            work: Vec::new(),
        }
    }

    pub(super) fn len(&self) -> usize {
        self.mirrors.len() + self.work.len()
    }

    pub(super) fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[cfg(test)]
    pub(super) fn mirrors(&self) -> &[M] {
        &self.mirrors
    }

    /// Queues mirrors; `true` if none waited before.
    pub(super) fn mirror(&mut self, mirrors: impl IntoIterator<Item = M>) -> bool {
        let first = self.mirrors.is_empty();
        self.mirrors.extend(mirrors);
        first
    }

    pub(super) fn work(&mut self, work: W) {
        self.work.push((self.mirrors.len(), work));
    }

    /// Hands everything to `each`, in the order it was queued.
    pub(super) fn in_order(self, mut each: impl FnMut(Next<'_, M, W>)) {
        let mut from = 0;
        for (at, work) in self.work {
            if at > from {
                each(Next::Mirrors(&self.mirrors[from..at]));
                from = at;
            }
            each(Next::Work(work));
        }
        if from < self.mirrors.len() {
            each(Next::Mirrors(&self.mirrors[from..]));
        }
    }
}

/// Where the commands go of a call that no list holds any more.
pub(super) type RetireCmds<B> = fn(Vec<Cmd<B>>);

/// The place in a list of a call whose commands the lock's next holder makes.
pub(crate) struct Late<B: GraphicsBackend> {
    made: OnceLock<Made<B>>,
    retire: RetireCmds<B>,
}

struct Made<B: GraphicsBackend> {
    cmds: Vec<Cmd<B>>,
    /// They write the texture the call names as its destination.
    wrote: bool,
}

// SAFETY: the commands hold `Rc`s. They are made, read and cloned by the lock's holder alone
// (`make`, `cmds`). Elsewhere threads only clone and drop the `Arc` around this, and the last one
// moves the commands to `retire` without touching a count.
unsafe impl<B: GraphicsBackend> Send for Late<B> {}
// SAFETY: as above; `wrote` and whether there are commands yet are plain values behind the
// `OnceLock`'s own ordering.
unsafe impl<B: GraphicsBackend> Sync for Late<B> {}

impl<B: GraphicsBackend> Late<B> {
    /// `retire` takes the commands on whichever thread drops the last use; it must have them
    /// dropped under the lock.
    pub(super) fn new(retire: RetireCmds<B>) -> Arc<Self> {
        Arc::new(Late {
            made: OnceLock::new(),
            retire,
        })
    }

    /// By the lock's holder, once.
    pub(super) fn make<P: PresentBackend + DescriptorBackend>(
        &self,
        _locked: &Title<P>,
        cmds: Vec<Cmd<B>>,
        wrote: bool,
    ) {
        let first = self.made.set(Made { cmds, wrote }).is_ok();
        debug_assert!(first, "made twice");
    }

    /// The call's commands, in order.
    pub(super) fn cmds<P: PresentBackend + DescriptorBackend>(
        &self,
        _locked: &Title<P>,
    ) -> &[Cmd<B>] {
        let made = self.made.get();
        debug_assert!(made.is_some(), "a list submitted before a call into it");
        made.map_or(&[], |made| &made.cmds)
    }
}

impl<B: GraphicsBackend> Drop for Late<B> {
    fn drop(&mut self) {
        if let Some(made) = self.made.take()
            && !made.cmds.is_empty()
        {
            (self.retire)(made.cmds);
        }
    }
}

/// Leaves to the lock's next holder what `record` records, and gives its place in the list, which
/// the caller puts at the list's end. `later` queues the work. `record` says whether the commands
/// write texture `writes`.
pub(super) fn record<B: PresentBackend + DescriptorBackend + 'static>(
    later: impl FnOnce(UnderLock<B>),
    drew: &Mutex<Drew<B>>,
    retire: RetireCmds<B>,
    writes: Option<usize>,
    record: impl FnOnce(&mut Title<B>, &mut NativeList<B>) -> bool + Send + 'static,
) -> Arc<Late<B>> {
    let place = Late::new(retire);
    let late = place.clone();
    later(Box::new(move |t| {
        let mut list = NativeList::default();
        let wrote = record(t, &mut list);
        late.make(t, list.cmds, wrote);
    }));
    // Last: a submission that takes this mark queues its own work behind the work above.
    if let Some(key) = writes {
        let mut drew = drew.lock().unwrap_or_else(|e| e.into_inner());
        drew.late.push((key, place.clone()));
    }
    place
}

/// Textures a recorded draw, clear or copy writes: the GPU's from the next submission on
/// (`Title::gpu_written`), also if the title's CPU writes them between the two.
pub(super) struct Drew<B: GraphicsBackend> {
    keys: BTreeSet<usize>,
    /// Those a call names whose commands the lock's next holder makes: written if it made any.
    late: Vec<(usize, Arc<Late<B>>)>,
}

impl<B: GraphicsBackend> Default for Drew<B> {
    fn default() -> Self {
        Drew::new()
    }
}

impl<B: GraphicsBackend> Drew<B> {
    pub(super) const fn new() -> Self {
        Drew {
            keys: BTreeSet::new(),
            late: Vec::new(),
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.keys.is_empty() && self.late.is_empty()
    }

    pub(super) fn insert(&mut self, key: usize) {
        self.keys.insert(key);
    }

    /// Texture `key` is released.
    pub(super) fn remove(&mut self, key: usize) {
        self.keys.remove(&key);
        self.late.retain(|&(k, _)| k != key);
    }

    /// By the lock's holder: the textures written so far, in the order of their keys. Those of
    /// calls whose work is still queued stay.
    pub(super) fn take<P: PresentBackend + DescriptorBackend>(
        &mut self,
        _locked: &Title<P>,
    ) -> BTreeSet<usize> {
        let mut keys = std::mem::take(&mut self.keys);
        self.late.retain(|(key, late)| {
            let Some(made) = late.made.get() else {
                return true;
            };
            if made.wrote {
                keys.insert(*key);
            }
            false
        });
        keys
    }
}

impl<B: PresentBackend + DescriptorBackend> Drew<B> {
    /// By the lock's holder, for a submission that took these marks when it was made: its work
    /// came after that of every call among them.
    pub(super) fn apply(mut self, t: &mut Title<B>) {
        for key in self.take(t) {
            t.gpu_written(key);
        }
        debug_assert!(
            self.is_empty(),
            "a mark taken before its call's work was queued"
        );
    }
}

#[cfg(test)]
#[path = "later_tests.rs"]
mod tests;
