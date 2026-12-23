//! Render targets and clears without the title lock (#127), over any backend.
//!
//! [`Published`] holds the target sets the title bound or cleared so far. The first call that
//! names a set takes the lock and resolves it ([`bind_under_lock`], [`color_to_clear`],
//! [`depth_to_clear`]); later ones find it here. [`ListTargets`] is what one list keeps of the
//! sets it was recorded with, behind atomic counts ([`TitleOwned`]).
//!
//! **A set found here is the one the lock would give.** It follows from its view records, which are
//! the key, and from the host textures behind the resources they name. A host texture changes under
//! its key in three places, all under the lock: `Title::texture_released`, `Title::full_levels` and
//! `Title::replace_levels`. Each takes the sets of that key out before the lock is let go. The title
//! may not bind a view of a resource it is releasing, so no thread looks a set up in between.
//!
//! **Lifetimes.** A published set is one more reference to its textures. It goes with the first of
//! them that is released, as a list's own references go with `Reset`. Only attachments are
//! published ([`Title::attachment_stays`]): the budget gives a texture up by its reference count,
//! and never one of these.

use super::host::DescriptorBackend;
use super::list::{Cmd, NativeList, Targets};
use super::submit_ahead::{self, Facts};
use super::title::{TargetFormats, Title, TitleList};
use crate::descriptor::RtvRecord;
use baremetal_backend::resources::{ClearRect, GraphicsBackend, PresentBackend};
use baremetal_core::fast_hash::FxHashMap;
use std::rc::Rc;
use std::sync::{Arc, RwLock};

/// Wraps a `Title`-owned `Rc<T>` behind an atomic `Arc` so worker threads can retain and drop
/// references without touching `Rc`'s non-atomic count outside `TITLE`.
pub(crate) struct TitleOwned<T> {
    inner: Option<Rc<T>>,
    retire: fn(Rc<T>),
    /// What may be read of it without the lock (`BAREMETAL_SUBMIT_AHEAD`).
    facts: Option<Facts>,
}

// SAFETY: `inner` is private and only accessed through `new`/`get`, which by convention on the
// native host are called only while holding `TITLE` (what is published never comes from standalone
// test or `offline` `Title` instances). Outside `TITLE`, worker threads only clone/drop
// `Arc<TitleOwned<T>>`; `Drop` moves `Rc<T>` by value to the retired values without touching
// `Rc`'s refcount or `T`.
unsafe impl<T> Send for TitleOwned<T> {}
// SAFETY: Shared references `&TitleOwned<T>` only expose `inner` when the caller follows the
// `TITLE`-held convention above, serialising all `Rc` accesses onto the `TITLE` holder.
unsafe impl<T> Sync for TitleOwned<T> {}

impl<T> TitleOwned<T> {
    /// `retire` takes the `Rc` by value on whichever thread drops the last `Arc`; what it is given
    /// must be dropped under `TITLE`.
    pub(super) fn new<P: PresentBackend + DescriptorBackend>(
        _locked: &Title<P>,
        rc: Rc<T>,
        retire: fn(Rc<T>),
    ) -> Arc<Self> {
        Arc::new(Self {
            inner: Some(rc),
            retire,
            facts: None,
        })
    }

    /// [`Self::new`], with the facts [`submit_ahead`] needs of `rc` while it is on.
    pub(super) fn with_facts<P: PresentBackend + DescriptorBackend>(
        locked: &Title<P>,
        rc: Rc<T>,
        retire: fn(Rc<T>),
        facts: impl FnOnce(&T) -> Facts,
    ) -> Arc<Self> {
        let known = (submit_ahead::mode() != submit_ahead::Mode::Off).then(|| facts(&rc));
        let mut owned = Self::new(locked, rc, retire);
        Arc::get_mut(&mut owned).expect("new").facts = known;
        owned
    }

    pub(super) fn facts(&self) -> Option<&Facts> {
        self.facts.as_ref()
    }

    pub(super) fn get<P: PresentBackend + DescriptorBackend>(&self, _locked: &Title<P>) -> &Rc<T> {
        self.inner.as_ref().expect("live until Drop")
    }
}

impl<T> Drop for TitleOwned<T> {
    fn drop(&mut self) {
        if let Some(rc) = self.inner.take() {
            (self.retire)(rc);
        }
    }
}

/// Where a set goes that no list and no key holds any more.
pub(super) type Retire<B> = fn(Rc<Targets<B>>);

type SharedTargets<B> = Arc<TitleOwned<Targets<B>>>;

/// A view record as a key ([`RtvRecord::words`]); a render target view's differs from a depth
/// view's.
pub(super) type ViewWords = [u32; 10];

/// The keys of what `OMSetRenderTargets` names, the depth view's last. `None` when a colour slot
/// has no view: the pass is refused, which is the lock's to say.
pub(super) fn view_words(
    color: &[Option<RtvRecord>],
    depth: Option<&RtvRecord>,
) -> Option<Vec<ViewWords>> {
    let mut words = Vec::with_capacity(color.len() + 1);
    for view in color {
        words.push(view.as_ref()?.words());
    }
    words.extend(depth.map(RtvRecord::words));
    Some(words)
}

/// The attachments of an `OMSetRenderTargets` or a clear, and what a list keeps of them.
pub(crate) struct Set<B: GraphicsBackend> {
    targets: SharedTargets<B>,
    formats: TargetFormats,
    /// The resources the views name, in slot order, the depth view's last.
    keys: Vec<usize>,
}

struct Sets<B: GraphicsBackend> {
    by_views: FxHashMap<Box<[ViewWords]>, Arc<Set<B>>>,
    /// How many of them name each resource.
    naming: FxHashMap<usize, u32>,
}

impl<B: GraphicsBackend> Default for Sets<B> {
    fn default() -> Self {
        Sets {
            by_views: FxHashMap::default(),
            naming: FxHashMap::default(),
        }
    }
}

/// Sets kept at most. One more starts over with none, and each is resolved under the lock again.
const MAX_SETS: usize = 2048;

/// The sets the lock resolved so far, by the views they name.
pub(crate) struct Published<B: GraphicsBackend>(RwLock<Sets<B>>);

impl<B: GraphicsBackend> Default for Published<B> {
    fn default() -> Self {
        Published(RwLock::new(Sets::default()))
    }
}

impl<B: GraphicsBackend> Published<B> {
    fn read(&self) -> std::sync::RwLockReadGuard<'_, Sets<B>> {
        self.0.read().unwrap_or_else(|e| e.into_inner())
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, Sets<B>> {
        self.0.write().unwrap_or_else(|e| e.into_inner())
    }

    pub(super) fn get(&self, views: &[ViewWords]) -> Option<Arc<Set<B>>> {
        self.read().by_views.get(views).cloned()
    }

    /// Publishes what the lock just resolved `views` to, if every texture stays with its key.
    fn publish<P: PresentBackend + DescriptorBackend>(
        &self,
        t: &Title<P>,
        views: &[ViewWords],
        set: Set<B>,
    ) {
        if views.is_empty() || !set.keys.iter().all(|&key| t.attachment_stays(key)) {
            return;
        }
        let mut sets = self.write();
        // Another thread missed it at the same time: what it published is the same.
        if sets.by_views.contains_key(views) {
            return;
        }
        let full = sets.by_views.len() >= MAX_SETS;
        let old = full.then(|| std::mem::take(&mut *sets));
        for &key in &set.keys {
            *sets.naming.entry(key).or_default() += 1;
        }
        sets.by_views.insert(views.into(), Arc::new(set));
        drop(sets);
        drop(old);
    }

    /// The host texture of resource `key` changes or goes: so do the sets that name it.
    pub(super) fn forget(&self, key: usize) {
        if !self.read().naming.contains_key(&key) {
            return;
        }
        let mut sets = self.write();
        let gone: Vec<_> = sets
            .by_views
            .extract_if(|_, set| set.keys.contains(&key))
            .collect();
        for named in gone.iter().flat_map(|(_, set)| &set.keys) {
            if let Some(n) = sets.naming.get_mut(named) {
                *n -= 1;
                if *n == 0 {
                    sets.naming.remove(named);
                }
            }
        }
        drop(sets);
        drop(gone);
    }

    pub(super) fn clear(&self) {
        let gone = std::mem::take(&mut *self.write());
        drop(gone);
    }
}

/// No attachment at all.
const NO_SET: u32 = u32::MAX;

/// The target sets a list was recorded with; its draws and clears name them by index.
pub(crate) struct ListTargets<B: GraphicsBackend> {
    sets: Vec<SharedTargets<B>>,
    /// The set bound last.
    current: u32,
    /// It was bound off the lock: the recording's own state still names an earlier one, whose
    /// references only the lock's holder may drop.
    ahead: bool,
}

impl<B: GraphicsBackend> Default for ListTargets<B> {
    fn default() -> Self {
        ListTargets {
            sets: Vec::new(),
            current: NO_SET,
            ahead: false,
        }
    }
}

impl<B: GraphicsBackend> ListTargets<B> {
    pub(super) fn current(&self) -> u32 {
        self.current
    }

    /// The set `index` names; `None`: no attachment.
    pub(super) fn get<P: PresentBackend + DescriptorBackend>(
        &self,
        t: &Title<P>,
        index: u32,
    ) -> Option<&Targets<B>> {
        self.sets.get(index as usize).map(|set| &**set.get(t))
    }

    fn push(&mut self, set: SharedTargets<B>) -> u32 {
        self.sets.push(set);
        self.sets.len() as u32 - 1
    }

    /// The index in this list of `set`'s attachments, which the list keeps until it is reset.
    pub(super) fn keep(&mut self, set: &Set<B>) -> u32 {
        match self
            .sets
            .iter()
            .rposition(|kept| Arc::ptr_eq(kept, &set.targets))
        {
            Some(at) => at as u32,
            None => self.push(set.targets.clone()),
        }
    }

    /// Under the lock, before `list`'s own state is used: it takes the set bound last.
    pub(super) fn catch_up<P: PresentBackend + DescriptorBackend>(
        &mut self,
        t: &Title<P>,
        list: &mut NativeList<B>,
    ) {
        if std::mem::take(&mut self.ahead) {
            list.set_targets(self.get(t, self.current).cloned());
        }
    }

    /// Under the lock, once `list`'s own state names its targets: they are the current set.
    pub(super) fn follow<P: PresentBackend + DescriptorBackend>(
        &mut self,
        t: &Title<P>,
        list: &NativeList<B>,
        retire: Retire<B>,
    ) {
        self.ahead = false;
        let now = list.current_targets();
        let kept = self.sets.iter().rposition(|kept| kept.get(t).same(now));
        self.current = if now.color.is_empty() && now.depth.is_none() {
            NO_SET
        } else if let Some(at) = kept {
            at as u32
        } else {
            self.push(TitleOwned::new(t, Rc::new(now.clone()), retire))
        };
    }
}

/// `OMSetRenderTargets` under the lock. `false` when the host cannot make one of the views: then
/// nothing is bound. `retire` is `None` when lists record everything under the lock.
pub(super) fn bind_under_lock<B: PresentBackend + DescriptorBackend>(
    t: &mut Title<B>,
    l: &mut TitleList<B>,
    color: &[Option<RtvRecord>],
    depth: Option<RtvRecord>,
    retire: Option<Retire<B>>,
) -> bool {
    let mut made = t.attachments(color, depth);
    if let Some((targets, formats)) = &mut made
        && baremetal_core::switch_on!(baremetal_core::switches::DEBUG_NO_DEPTH_ATTACH)
    {
        (targets.depth, formats.depth) = (None, None);
    }
    let (targets, formats) = made.unzip();
    l.targets_ready = targets.is_some();
    l.target_keys.clear();
    if l.targets_ready {
        let views = color.iter().chain([&depth]).flatten();
        l.target_keys.extend(views.map(|v| v.resource as usize));
    }
    l.targets = formats.unwrap_or_default();
    l.list.set_targets(targets);
    let Some(retire) = retire else {
        return l.targets_ready;
    };
    l.sets.follow(t, &l.list, retire);
    if l.targets_ready
        && let Some(published) = &t.published
        && let Some(views) = view_words(color, depth.as_ref())
        && let Some(targets) = l.sets.sets.get(l.sets.current as usize)
    {
        let set = Set {
            targets: targets.clone(),
            formats: l.targets.clone(),
            keys: l.target_keys.clone(),
        };
        published.publish(t, &views, set);
    }
    l.targets_ready
}

/// `OMSetRenderTargets` off the lock: `set` is what the views name, `None` for no view at all.
pub(super) fn bind<B: GraphicsBackend>(l: &mut TitleList<B>, set: Option<&Set<B>>) {
    l.targets_ready = true;
    l.targets = set.map(|set| set.formats.clone()).unwrap_or_default();
    l.target_keys.clear();
    l.target_keys.extend(set.iter().flat_map(|set| &set.keys));
    l.sets.current = set.map_or(NO_SET, |set| l.sets.keep(set));
    l.sets.ahead = true;
}

/// The attachments of the one view of a clear under the lock.
fn to_clear<B: PresentBackend + DescriptorBackend>(
    t: &mut Title<B>,
    view: RtvRecord,
    made: Option<(Targets<B>, TargetFormats)>,
    retire: Retire<B>,
) -> Option<Rc<Targets<B>>> {
    let (targets, formats) = made?;
    let targets = Rc::new(targets);
    if let Some(published) = &t.published {
        let set = Set {
            targets: TitleOwned::new(t, targets.clone(), retire),
            formats,
            keys: vec![view.resource as usize],
        };
        published.publish(t, &[view.words()], set);
    }
    Some(targets)
}

/// What a clear of render target view `view` writes, under the lock.
pub(super) fn color_to_clear<B: PresentBackend + DescriptorBackend>(
    t: &mut Title<B>,
    view: RtvRecord,
    retire: Retire<B>,
) -> Option<Rc<B::Texture>> {
    let made = t.attachments(&[Some(view)], None);
    to_clear(t, view, made, retire)?.color.first().cloned()
}

/// What a clear of depth view `view` writes, under the lock.
pub(super) fn depth_to_clear<B: PresentBackend + DescriptorBackend>(
    t: &mut Title<B>,
    view: RtvRecord,
    retire: Retire<B>,
) -> Option<Rc<B::Texture>> {
    let made = t.attachments(&[], Some(view));
    to_clear(t, view, made, retire)?.depth.clone()
}

/// What a clear writes: a colour (the whole target or some rectangles of it), or the depth and
/// stencil planes it names.
pub(super) enum ClearTo {
    Color([f32; 4], Option<Box<[ClearRect]>>),
    Depth(Option<f32>, Option<u8>),
}

impl ClearTo {
    pub(super) fn color(color: [f32; 4], rects: &[ClearRect]) -> Self {
        ClearTo::Color(color, (!rects.is_empty()).then(|| rects.into()))
    }

    /// The command the lock would have recorded for a clear of `set`'s one attachment.
    pub(super) fn cmd<B: GraphicsBackend>(&self, set: &Targets<B>) -> Option<Cmd<B>> {
        let mut list = NativeList::default();
        match self {
            ClearTo::Color(color, None) => list.clear_render_target(set.color.first()?, *color),
            ClearTo::Color(color, Some(rects)) => {
                list.clear_render_target_rects(set.color.first()?, *color, rects);
            }
            ClearTo::Depth(depth, stencil) => {
                list.clear_depth_stencil(set.depth.as_ref()?, *depth, *stencil);
            }
        }
        list.cmds.pop()
    }
}

#[cfg(test)]
#[path = "off_lock_tests.rs"]
pub(super) mod tests;
