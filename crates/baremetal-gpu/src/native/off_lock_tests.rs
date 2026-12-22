//! The sets recording threads use without the title lock are the ones the lock would give, and a
//! list recorded without it holds the commands the lock would have recorded.

use super::*;
use crate::descriptor::{create_dsv, create_rtv, dsv_record, rtv_record};
use crate::native::host::mirror_tests::Recording;
use crate::native::later::Late;
use crate::native::memory::PoolTable;
use crate::native::textures::TextureInfo;
use crate::object::This;
use baremetal_formats::texture::{Desc, Dimension, Layout, Swizzle};
use std::rc::Weak;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

/// What a thread that dropped the last use of something leaves to the lock's next holder
/// (`list_local`'s own such queue).
static RETIRED: Mutex<Vec<Retired>> = Mutex::new(Vec::new());

enum Retired {
    Targets(#[allow(dead_code)] Rc<Targets<Recording>>),
    List(#[allow(dead_code)] Box<List>),
    Cmds(#[allow(dead_code)] Vec<Cmd<Recording>>),
}

// SAFETY: moved in by value, and dropped by the lock's holder alone (`drain`).
unsafe impl Send for Retired {}

fn retire(targets: Rc<Targets<Recording>>) {
    RETIRED.lock().unwrap().push(Retired::Targets(targets));
}

pub(in crate::native) fn retire_cmds(cmds: Vec<Cmd<Recording>>) {
    RETIRED.lock().unwrap().push(Retired::Cmds(cmds));
}

/// `Reset`: a fresh list, the old one left to the lock's next holder.
pub(in crate::native) fn reset(list: &mut List) {
    let old = Retired::List(Box::new(std::mem::take(list)));
    RETIRED.lock().unwrap().push(old);
}

/// By the lock's holder (`list_local::drain_retired`). A list dropped here may hold the last use of
/// a set, which comes back as another entry: until none is left.
pub(in crate::native) fn drain() {
    loop {
        let retired = std::mem::take(&mut *RETIRED.lock().unwrap());
        if retired.is_empty() {
            return;
        }
        drop(retired);
    }
}

/// One test at a time: they share [`RETIRED`], whatever the number of test threads.
pub(in crate::native) fn one() -> MutexGuard<'static, ()> {
    static ONE: Mutex<()> = Mutex::new(());
    ONE.lock().unwrap_or_else(|e| e.into_inner())
}

pub(in crate::native) struct Rng(pub(in crate::native) u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    pub(in crate::native) fn below(&mut self, n: usize) -> usize {
        (self.next() >> 20) as usize % n
    }

    pub(in crate::native) fn pick<'a, T>(&mut self, of: &'a [T]) -> &'a T {
        &of[self.below(of.len())]
    }
}

/// The title, and what its recording threads see of it without its lock.
pub(in crate::native) struct World {
    pub(in crate::native) title: Title<Recording>,
    pub(in crate::native) published: Arc<Published<Recording>>,
}

impl World {
    pub(in crate::native) fn new() -> World {
        let mut title = Title::new(Recording::default(), Arc::new(PoolTable::default()));
        let published = Arc::new(Published::default());
        title.published = Some(published.clone());
        World { title, published }
    }
}

#[derive(Clone, Copy, Debug)]
pub(in crate::native) enum Kind {
    /// A colour target with 3 levels and 4 layers.
    Color,
    /// A depth target with 2 layers.
    Depth,
    /// No attachment: its host texture may be given up or shared.
    Sampled,
}

const KINDS: [Kind; 3] = [Kind::Color, Kind::Depth, Kind::Sampled];

pub(in crate::native) fn info(kind: Kind) -> TextureInfo {
    // Every texture of these tests lies in it. No test submits, so nothing reads it.
    static MEMORY: OnceLock<Vec<u8>> = OnceLock::new();
    let (format, flags, layers, mips) = match kind {
        Kind::Color => (28, 1, 4, 3),
        Kind::Depth => (40, 2, 2, 1),
        Kind::Sampled => (28, 0, 4, 3),
    };
    let layout = Layout::new(&Desc {
        dimension: Dimension::Tex2d,
        width: 64,
        height: 64,
        depth: layers,
        mips,
        element_bytes: 4,
        block: 1,
        samples: 1,
        swizzle: Swizzle::LINEAR,
    })
    .unwrap();
    let memory = MEMORY.get_or_init(|| vec![0; 1 << 20]);
    assert!(layout.size as usize <= memory.len());
    TextureInfo {
        dimension: Dimension::Tex2d,
        format,
        width: 64,
        height: 64,
        depth_or_layers: layers,
        flags,
        memory: memory.as_ptr(),
        size: layout.size as usize,
        layout,
    }
}

/// The same in another part of that memory. Sampled textures in one place share a host texture.
pub(in crate::native) fn info_in(place: usize, kind: Kind) -> TextureInfo {
    let info = info(kind);
    assert!(place < 8 && info.size <= 1 << 17);
    TextureInfo {
        memory: info.memory.wrapping_add(place << 17),
        ..info
    }
}

pub(in crate::native) fn view(key: usize, desc: Option<[u32; 6]>, depth: bool) -> RtvRecord {
    let mut slot = [0u64; 14];
    let at = slot.as_mut_ptr() as u64;
    let desc = desc
        .as_ref()
        .map_or(std::ptr::null(), std::ptr::from_ref::<[u32; 6]>);
    if depth {
        create_dsv(std::ptr::null_mut(), key as This, desc, at);
        dsv_record(at).unwrap()
    } else {
        create_rtv(std::ptr::null_mut(), key as This, desc, at);
        rtv_record(at).unwrap()
    }
}

/// Render target views of a `Kind::Color` texture: the whole, levels, layers, the sRGB partner.
pub(in crate::native) const COLOR_VIEWS: [Option<[u32; 6]>; 7] = [
    None,
    Some([28, 4, 0, 0, 0, 0]),
    Some([28, 4, 1, 0, 0, 0]),
    Some([29, 4, 0, 0, 0, 0]),
    Some([28, 5, 0, 1, 1, 0]),
    Some([28, 5, 2, 3, 1, 0]),
    Some([28, 5, 0, 0, u32::MAX, 0]),
];
/// Depth views of a `Kind::Depth` texture.
pub(in crate::native) const DEPTH_VIEWS: [Option<[u32; 6]>; 3] =
    [None, Some([40, 3, 0, 0, 0, 0]), Some([40, 4, 0, 0, 1, 1])];

/// The views of one `OMSetRenderTargets`.
#[derive(Clone, Default)]
pub(in crate::native) struct Views {
    color: Vec<Option<RtvRecord>>,
    depth: Option<RtvRecord>,
}

impl Views {
    /// Up to four of `keys` as colours and maybe one as the depth, whatever they are.
    pub(in crate::native) fn random(rng: &mut Rng, keys: &[usize]) -> Views {
        let color = (0..rng.below(5))
            .map(|_| Some(view(*rng.pick(keys), *rng.pick(&COLOR_VIEWS), false)))
            .collect();
        let depth =
            (rng.below(2) == 0).then(|| view(*rng.pick(keys), *rng.pick(&DEPTH_VIEWS), true));
        Views { color, depth }
    }

    /// The whole of each of `keys` as a colour.
    pub(in crate::native) fn color(keys: &[usize]) -> Views {
        let color = keys.iter().map(|&key| Some(view(key, None, false)));
        Views {
            color: color.collect(),
            depth: None,
        }
    }

    pub(in crate::native) fn words(&self) -> Option<Vec<ViewWords>> {
        view_words(&self.color, self.depth.as_ref())
    }

    fn keys(&self) -> Vec<usize> {
        self.color
            .iter()
            .chain([&self.depth])
            .flatten()
            .map(|v| v.resource as usize)
            .collect()
    }
}

/// A list as `glue` and `list_local` keep one: what the lock recorded, and what was recorded
/// without it, each entry with the number of locked commands before it.
#[derive(Default)]
pub(in crate::native) struct List {
    pub(in crate::native) title: TitleList<Recording>,
    local: Vec<(usize, Local)>,
}

enum Local {
    Clear { set: u32, to: ClearTo },
    Draw { set: u32, vertices: u32 },
    Late(Arc<Late<Recording>>),
}

/// The value of one clear, by number.
pub(in crate::native) fn clear_to(depth: bool, n: u32) -> ClearTo {
    let rects = [ClearRect {
        left: 0,
        top: 0,
        right: n as i32,
        bottom: 1,
    }];
    match (depth, n % 3) {
        (true, 0) => ClearTo::Depth(Some(n as f32), None),
        (true, 1) => ClearTo::Depth(None, Some(n as u8)),
        (true, _) => ClearTo::Depth(Some(n as f32), Some(n as u8)),
        (false, 0) => ClearTo::color([n as f32; 4], &rects),
        (false, _) => ClearTo::color([n as f32; 4], &[]),
    }
}

impl List {
    /// `glue::targets` off the lock (`list_local::try_targets`).
    pub(in crate::native) fn try_bind(
        &mut self,
        published: &Published<Recording>,
        views: &Views,
    ) -> bool {
        let Some(words) = views.words() else {
            return false;
        };
        let set = published.get(&words);
        if set.is_none() && !words.is_empty() {
            return false;
        }
        bind(&mut self.title, set.as_deref());
        true
    }

    /// `glue::targets` under the lock.
    pub(in crate::native) fn bind(&mut self, t: &mut Title<Recording>, views: &Views) -> bool {
        bind_under_lock(t, &mut self.title, &views.color, views.depth, Some(retire))
    }

    /// `glue::clear_rtv` and `clear_dsv` off the lock (`list_local::try_clear`).
    pub(in crate::native) fn try_clear(
        &mut self,
        published: &Published<Recording>,
        view: &RtvRecord,
        to: ClearTo,
    ) -> bool {
        let Some(set) = published.get(&[view.words()]) else {
            return false;
        };
        let set = self.title.sets.keep(&set);
        let at = self.title.list.cmds_len();
        self.local.push((at, Local::Clear { set, to }));
        true
    }

    /// The same under the lock.
    pub(in crate::native) fn clear(
        &mut self,
        t: &mut Title<Recording>,
        view: &RtvRecord,
        to: ClearTo,
    ) -> bool {
        let list = &mut self.title.list;
        match to {
            ClearTo::Color(color, rects) => {
                color_to_clear(t, *view, retire).map(|texture| match rects {
                    None => list.clear_render_target(&texture, color),
                    Some(rects) => list.clear_render_target_rects(&texture, color, &rects),
                })
            }
            ClearTo::Depth(depth, stencil) => depth_to_clear(t, *view, retire)
                .map(|texture| list.clear_depth_stencil(&texture, depth, stencil)),
        }
        .is_some()
    }

    /// `list_local::push_late`.
    pub(in crate::native) fn push_late(&mut self, late: Arc<Late<Recording>>) {
        self.local
            .push((self.title.list.cmds_len(), Local::Late(late)));
    }

    /// A draw recorded off the lock (`list_local::try_draw_instanced`).
    pub(in crate::native) fn draw(&mut self, vertices: u32) {
        let set = self.title.sets.current();
        let at = self.title.list.cmds_len();
        self.local.push((at, Local::Draw { set, vertices }));
    }

    /// The same by a call that holds the lock with the list's own state in place
    /// (`glue::with_list`).
    pub(in crate::native) fn draw_under_lock(&mut self, t: &Title<Recording>, vertices: u32) {
        self.materialize(t);
        self.title.list.set_graphics_pipeline(
            &Rc::new(()),
            baremetal_backend::resources::Topology::Triangles,
        );
        self.title.list.draw_instanced(vertices, 1, 0, 0).unwrap();
        self.title.sets.follow(t, &self.title.list, retire);
    }

    /// `list_local::materialize`.
    fn materialize(&mut self, t: &Title<Recording>) {
        self.title.sets.catch_up(t, &mut self.title.list);
        let sets = &self.title.sets;
        let mut insert = Vec::new();
        for (at, cmd) in std::mem::take(&mut self.local) {
            match cmd {
                Local::Clear { set, to } => {
                    insert.extend(
                        sets.get(t, set)
                            .and_then(|set| to.cmd(set))
                            .map(|c| (at, c)),
                    );
                }
                Local::Draw { set, vertices } => {
                    let mut list = NativeList::default();
                    list.set_targets(sets.get(t, set).cloned());
                    list.set_graphics_pipeline(
                        &Rc::new(()),
                        baremetal_backend::resources::Topology::Triangles,
                    );
                    list.draw_instanced(vertices, 1, 0, 0).unwrap();
                    insert.extend(list.cmds.pop().map(|c| (at, c)));
                }
                Local::Late(late) => insert.extend(late.cmds(t).iter().map(|c| (at, c.clone()))),
            }
        }
        self.title.list.merge_cmds(insert);
    }

    /// The commands recorded so far, `name` naming the textures.
    pub(in crate::native) fn commands(
        &mut self,
        t: &Title<Recording>,
        name: impl Fn(&Rc<usize>) -> usize,
    ) -> Vec<Seen> {
        self.materialize(t);
        self.title.sets.follow(t, &self.title.list, retire);
        let seen = self.title.list.cmds.iter().map(|cmd| match cmd {
            Cmd::Clear {
                color,
                depth,
                rects,
            } => Seen::Clear {
                texture: color
                    .as_ref()
                    .map(|(t, _)| t)
                    .or(depth.as_ref().map(|d| &d.0))
                    .map(&name),
                color: color.as_ref().map(|c| c.1.map(f64::to_bits)),
                depth: depth.as_ref().map(|d| (d.1.map(f32::to_bits), d.2)),
                rects: rects.as_ref().map(|r| r.iter().map(|r| r.right).collect()),
            },
            Cmd::Draw { targets, call, .. } => Seen::Draw {
                color: targets.color.iter().map(&name).collect(),
                depth: targets.depth.as_ref().map(&name),
                vertices: match call {
                    baremetal_backend::resources::DrawCall::Arrays { vertex_count, .. } => {
                        *vertex_count
                    }
                    _ => unreachable!(),
                },
            },
            Cmd::CopyTexture {
                src,
                src_mip,
                src_slice,
                src_origin,
                size,
                dst,
                dst_mip,
                dst_slice,
                dst_origin,
            } => Seen::Copy {
                src: Ok((name(src), *src_mip, *src_slice, *src_origin)),
                dst: Ok((name(dst), *dst_mip, *dst_slice, *dst_origin)),
                size: *size,
            },
            Cmd::CopyBufferToTexture {
                src,
                len,
                row_pitch,
                slice_pitch,
                size,
                dst,
                dst_mip,
                dst_slice,
                dst_origin,
            } => Seen::Copy {
                src: Err((*src, *len, *row_pitch, *slice_pitch)),
                dst: Ok((name(dst), *dst_mip, *dst_slice, *dst_origin)),
                size: *size,
            },
            Cmd::CopyTextureToBuffer {
                src,
                src_mip,
                src_slice,
                src_origin,
                size,
                dst,
                len,
                row_pitch,
                slice_pitch,
            } => Seen::Copy {
                src: Ok((name(src), *src_mip, *src_slice, *src_origin)),
                dst: Err((*dst, *len, *row_pitch, *slice_pitch)),
                size: *size,
            },
            _ => unreachable!("not recorded by these tests"),
        });
        seen.collect()
    }
}

/// One end of a copy: a texture, its level, slice and first texel, or rows in memory.
type End = Result<(usize, usize, usize, [usize; 3]), (u64, usize, usize, usize)>;

#[derive(Debug, PartialEq)]
pub(in crate::native) enum Seen {
    Copy {
        src: End,
        dst: End,
        size: [usize; 3],
    },
    Clear {
        texture: Option<usize>,
        color: Option<[u64; 4]>,
        depth: Option<(Option<u32>, Option<u8>)>,
        rects: Option<Vec<i32>>,
    },
    Draw {
        color: Vec<usize>,
        depth: Option<usize>,
        vertices: u32,
    },
}

pub(in crate::native) fn keys(n: usize) -> Vec<usize> {
    (0..n).map(|i| 0x7a00_0000 + i * 0x100).collect()
}

/// Whatever happens to the textures, a set still published is the one the lock gives: released
/// ones, others made at the same address, textures made again with other levels.
#[test]
fn a_published_set_is_the_one_the_lock_would_give() {
    let _one = one();
    let mut w = World::new();
    let mut rng = Rng(0x9e37_79b9);
    let keys = keys(6);
    let mut alive = vec![None; keys.len()];
    let calls: Vec<Views> = (0..150).map(|_| Views::random(&mut rng, &keys)).collect();
    let mut list = List::default();
    let (mut checked, mut released) = (0, 0);
    for _ in 0..3000 {
        let k = rng.below(keys.len());
        match (rng.below(12), alive[k]) {
            (0 | 1, None) => {
                let kind = *rng.pick(&KINDS);
                w.title.texture_created(keys[k], info(kind));
                alive[k] = Some(kind);
            }
            (0, Some(_)) => {
                let views = calls
                    .iter()
                    .filter(|c| c.keys().contains(&keys[k]))
                    .filter_map(Views::words);
                released += views
                    .filter(|v| !v.is_empty() && w.published.get(v).is_some())
                    .count();
                w.title.texture_released(keys[k]);
                alive[k] = None;
            }
            // A copy names a level the host texture was made without: it is made again.
            (2, Some(Kind::Color)) => {
                w.title.realize(keys[k]);
                w.title.host.set_dropped_levels(keys[k], 1, 3);
                assert!(w.title.full_levels(keys[k]));
            }
            (3, Some(Kind::Color)) => {
                w.title.realize(keys[k]);
                let desc = info(Kind::Color).desc().unwrap();
                assert!(w.title.replace_levels(keys[k], 0, &desc, 0).is_some());
            }
            _ => {
                let call = rng.pick(&calls);
                let made = list.bind(&mut w.title, call);
                // What the lock resolved is found, unless a texture in it may be another one soon.
                let words = call.words().unwrap();
                let stays = call.keys().iter().all(|&k| w.title.attachment_stays(k));
                let found = w.published.get(&words).is_some();
                assert_eq!(found, made && stays && !words.is_empty());
            }
        }
        for call in &calls {
            let words = call.words().unwrap();
            let Some(set) = w.published.get(&words) else {
                continue;
            };
            let made = w.title.attachments(&call.color, call.depth);
            let (targets, formats) = made.expect("a published set can be made");
            assert!(set.targets.get(&w.title).same(&targets));
            assert_eq!((&set.formats, &set.keys), (&formats, &call.keys()));
            checked += 1;
        }
        reset(&mut list);
        drain();
    }
    assert!(checked > 10_000 && released > 100, "{checked} {released}");

    for (&key, alive) in keys.iter().zip(alive) {
        if alive.is_some() {
            w.title.texture_released(key);
        }
    }
    let sets = w.published.read();
    assert!(sets.by_views.is_empty() && sets.naming.is_empty());
}

/// The same with views the title places by address over the memory of its targets, which take
/// over a target's host texture when the object goes and hand it to the next object there.
#[test]
fn a_published_set_survives_views_placed_over_its_targets() {
    let _one = one();
    let mut rng = Rng(0x51de_0f7e);
    let keys = keys(8);
    let mut counts = [0usize; 4];
    for _ in 0..12 {
        let mut w = World::new();
        let mut alive = vec![None; keys.len()];
        let calls: Vec<Views> = (0..80).map(|_| Views::random(&mut rng, &keys)).collect();
        let mut list = List::default();
        for _ in 0..800 {
            let (k, place) = (rng.below(keys.len()), rng.below(3));
            // Two descriptions at each address: placing one takes the place of the other.
            let placed = 1 << 63 | place << 4 | rng.below(2);
            match (rng.below(14), alive[k]) {
                (0..=2, None) => {
                    let kind = *rng.pick(&[Kind::Color, Kind::Color, Kind::Depth, Kind::Sampled]);
                    w.title.texture_created(keys[k], info_in(place, kind));
                    alive[k] = Some(kind);
                }
                (0 | 1, Some(_)) => {
                    w.title.host.release_resource(keys[k]);
                    w.title.texture_released(keys[k]);
                    alive[k] = None;
                }
                (3..=5, _) => {
                    let info = info_in(place, Kind::Sampled);
                    let (at, placement) = (info.memory as u64, rng.below(3) != 0);
                    w.title.placed_view(at, placed, 1, info, placement);
                    counts[0] += usize::from(w.title.host.knows(placed));
                }
                (6, Some(_)) => w.title.gpu_written(keys[k]),
                (7, _) => w.title.gpu_written(placed),
                (8, _) if w.title.host.knows(placed) => {
                    counts[1] += usize::from(w.title.full_levels(placed));
                }
                _ => {
                    list.bind(&mut w.title, rng.pick(&calls));
                }
            }
            for call in &calls {
                let Some(set) = w.published.get(&call.words().unwrap()) else {
                    continue;
                };
                let (targets, formats) = w
                    .title
                    .attachments(&call.color, call.depth)
                    .expect("a published set can be made");
                assert!(set.targets.get(&w.title).same(&targets), "another texture");
                assert_eq!(set.formats, formats);
                counts[2] += 1;
            }
            let shared = |&&k: &&usize| w.title.owner_of(k) != k;
            counts[3] += keys.iter().filter(shared).count();
            reset(&mut list);
            drain();
        }
        for &key in &keys {
            w.title.texture_released(key);
        }
        let sets = w.published.read();
        assert!(sets.by_views.is_empty() && sets.naming.is_empty());
    }
    let [placed, remade, checked, shared] = counts;
    assert!(
        placed > 1000 && remade > 20 && checked > 5000 && shared > 100,
        "{counts:?}"
    );
}

/// More sets than are kept, each naming a resource in several slots: the count stays bounded, a
/// list keeps the sets it was recorded with when they are all let go, and no count is left behind.
#[test]
fn sets_past_the_limit_start_over_and_lists_keep_theirs() {
    let _one = one();
    let mut w = World::new();
    let (keys, mut rng) = (keys(6), Rng(0xbeef));
    for &key in &keys {
        w.title.texture_created(key, info(Kind::Color));
    }
    let names: Vec<usize> = keys
        .iter()
        .map(|&k| *w.title.texture_of(k).unwrap())
        .collect();
    let (mut list, mut want) = (List::default(), Vec::new());
    let mut most = 0;
    for n in 0..3 * MAX_SETS {
        let slots: Vec<usize> = (0..8).map(|_| rng.below(keys.len())).collect();
        let views = Views {
            color: slots
                .iter()
                .map(|&k| Some(view(keys[k], None, false)))
                .collect(),
            depth: None,
        };
        assert!(list.bind(&mut w.title, &views));
        assert!(w.published.get(&views.words().unwrap()).is_some());
        // Draws of a few of them, all through.
        if n % 64 == 0 {
            assert!(list.try_bind(&w.published, &views));
            list.draw(n as u32 + 1);
            want.push((slots, n as u32 + 1));
        }
        let sets = w.published.read();
        most = most.max(sets.by_views.len());
        for (&key, &count) in &sets.naming {
            let named = sets
                .by_views
                .values()
                .flat_map(|s| &s.keys)
                .filter(|&&k| k == key);
            assert!(n % 512 != 0 || named.count() == count as usize);
        }
    }
    assert_eq!(most, MAX_SETS);
    let base = |t: &Rc<usize>| w.title.host.backend.whole(**t);
    let seen = list.commands(&w.title, base);
    assert_eq!(seen.len(), want.len());
    for (seen, (slots, vertices)) in seen.iter().zip(want) {
        let color = slots.iter().map(|&k| names[k]).collect();
        let draw = Seen::Draw {
            color,
            depth: None,
            vertices,
        };
        assert_eq!(*seen, draw);
    }
    for &key in &keys {
        w.title.texture_released(key);
    }
    let sets = w.published.read();
    assert!(sets.by_views.is_empty() && sets.naming.is_empty());
}

/// The thread that lets go of a set last does not touch the counts of its textures: the lock's
/// next holder does.
#[test]
fn the_last_use_of_a_set_goes_to_the_lock() {
    let _one = one();
    drain();
    let mut w = World::new();
    let key = keys(1)[0];
    w.title.texture_created(key, info(Kind::Color));
    let texture = Rc::downgrade(&w.title.texture_of(key).unwrap());
    let views = Views {
        color: vec![Some(view(key, COLOR_VIEWS[0], false))],
        depth: None,
    };
    let mut lists: [List; 2] = Default::default();
    assert!(lists[0].bind(&mut w.title, &views));
    assert!(lists[1].try_bind(&w.published, &views));
    lists[0].title.list.set_targets(None);
    w.title.host.release_resource(key);
    w.title.texture_released(key);
    assert_eq!(texture.strong_count(), 1, "the lists' set");
    // Off the lock from here.
    for list in &mut lists {
        assert_eq!(texture.strong_count(), 1);
        drop(std::mem::take(&mut list.title.sets));
    }
    assert_eq!(texture.strong_count(), 1, "left to the lock's next holder");
    drain();
    assert_eq!(texture.strong_count(), 0);
}

/// The same calls into two lists, one with every call under the lock: the same commands in the
/// same order, and the same state for the calls that follow.
#[test]
fn a_list_recorded_off_the_lock_is_the_one_the_lock_records() {
    let _one = one();
    let mut w = World::new();
    let mut rng = Rng(77);
    let keys = keys(8);
    use Kind::*;
    let kinds = [Color, Depth, Color, Sampled, Color, Depth, Color, Color];
    for (&key, kind) in keys.iter().zip(kinds) {
        w.title.texture_created(key, info(kind));
    }
    let calls: Vec<Views> = (0..60)
        .map(|_| Views::random(&mut rng, &keys))
        .chain([Views::default(), Views::default()])
        .collect();
    let (mut off, mut total) = (0, 0);
    for _ in 0..300 {
        let (mut locked, mut mixed) = (List::default(), List::default());
        for n in 0..60u32 {
            let call = rng.pick(&calls);
            let first_try = rng.below(8) != 0;
            total += 1;
            match rng.below(4) {
                0 => {
                    let made = locked.bind(&mut w.title, call);
                    let published = first_try && mixed.try_bind(&w.published, call);
                    if !published {
                        assert_eq!(mixed.bind(&mut w.title, call), made);
                    }
                    off += usize::from(published);
                }
                1 => {
                    let one = call.color.first().copied().flatten().or(call.depth);
                    let Some(view) = one else { continue };
                    let depth = call.color.is_empty();
                    let made = locked.clear(&mut w.title, &view, clear_to(depth, n));
                    let published =
                        first_try && mixed.try_clear(&w.published, &view, clear_to(depth, n));
                    if !published {
                        assert_eq!(mixed.clear(&mut w.title, &view, clear_to(depth, n)), made);
                    }
                    off += usize::from(published);
                }
                _ => {
                    locked.draw_under_lock(&w.title, n);
                    match first_try {
                        true => mixed.draw(n),
                        false => mixed.draw_under_lock(&w.title, n),
                    }
                    off += usize::from(first_try);
                }
            }
            let state = |l: &List| {
                (
                    l.title.targets_ready,
                    l.title.targets.clone(),
                    l.title.target_keys.clone(),
                )
            };
            assert_eq!(state(&mixed), state(&locked));
        }
        let name = |t: &Rc<usize>| Rc::as_ptr(t) as usize;
        let (mixed, locked) = (
            mixed.commands(&w.title, name),
            locked.commands(&w.title, name),
        );
        assert_eq!(mixed, locked);
    }
    assert!(off * 2 > total, "{off} of {total} calls off the lock");
    drain();
}

/// The title behind its lock, as `glue` keeps it.
pub(in crate::native) struct Shared(pub(in crate::native) World);

// SAFETY: every use of the title's counts is under the mutex around it, or by moving a value
// into `RETIRED`: that is what these tests check.
unsafe impl Send for Shared {}

/// Five threads record and reset lists while a sixth releases the textures they name and makes
/// others at the same addresses. Each list, whenever it is submitted, holds its calls in order,
/// each with the texture its view named when the call was made. In the end every texture is freed
/// once.
///
/// The title's part of the contract is a lock a resource: it does not release what a thread is
/// naming in a call.
#[test]
fn lists_keep_order_and_textures_while_others_release_and_reset() {
    let _one = one();
    let w = World::new();
    let published = w.published.clone();
    let shared = Mutex::new(Shared(w));
    let keys = keys(12);
    let depths = 8..12;
    // The number of the host texture under each key, while there is one.
    let numbers: Vec<RwLock<Option<usize>>> = keys.iter().map(|_| RwLock::new(None)).collect();
    let made: Mutex<Vec<SendWeak>> = Mutex::default();
    let kind = |k: usize| match depths.contains(&k) {
        true => Kind::Depth,
        false => Kind::Color,
    };
    let make = |w: &mut World, k: usize| {
        w.title.texture_created(keys[k], info(kind(k)));
        let texture = w.title.texture_of(keys[k]).unwrap();
        made.lock().unwrap().push(SendWeak(Rc::downgrade(&texture)));
        *texture
    };
    for (k, number) in numbers.iter().enumerate() {
        *number.write().unwrap() = Some(make(&mut shared.lock().unwrap().0, k));
    }
    let recording = AtomicBool::new(true);
    let [off, under, old, gone] = [const { AtomicU64::new(0) }; 4];

    std::thread::scope(|s| {
        let recorders: Vec<_> = (0..5)
            .map(|n| {
                let (shared, published, numbers, keys, kind) =
                    (&shared, &published, &numbers, &keys, &kind);
                let (off, under, old) = (&off, &under, &old);
                s.spawn(move || {
                    let mut rng = Rng(0xfeed + n);
                    let mut lists: [List; 3] = Default::default();
                    let mut expected: [Vec<Seen>; 3] = Default::default();
                    for round in 0..5000 {
                        let at = round % lists.len();
                        let (list, log) = (&mut lists[at], &mut expected[at]);
                        reset(list);
                        log.clear();
                        // The targets bound last, as the draws after it name them.
                        let mut bound = (Vec::new(), None);
                        for call in 1..31u32 {
                            let pick = |rng: &mut Rng, depth: bool| match depth {
                                true => 8 + rng.below(4),
                                false => rng.below(8),
                            };
                            match rng.below(4) {
                                0 => {
                                    let mut named: Vec<usize> =
                                        (0..rng.below(4)).map(|_| pick(&mut rng, false)).collect();
                                    let colors = named.len();
                                    named.extend((rng.below(2) == 0).then(|| pick(&mut rng, true)));
                                    // The title's own guard: none of these goes meanwhile.
                                    let mut order: Vec<usize> = named.clone();
                                    order.sort_unstable();
                                    order.dedup();
                                    let held: Vec<_> = order
                                        .iter()
                                        .map(|&k| (k, numbers[k].read().unwrap()))
                                        .collect();
                                    let number = |k: &usize| {
                                        held.iter().find(|h| h.0 == *k).and_then(|h| *h.1)
                                    };
                                    let now: Option<Vec<usize>> =
                                        named.iter().map(number).collect();
                                    let Some(now) = now else { continue };
                                    let views = Views {
                                        color: named[..colors]
                                            .iter()
                                            .map(|&k| {
                                                Some(view(keys[k], *rng.pick(&COLOR_VIEWS), false))
                                            })
                                            .collect(),
                                        depth: named
                                            .get(colors)
                                            .map(|&k| view(keys[k], *rng.pick(&DEPTH_VIEWS), true)),
                                    };
                                    if list.try_bind(published, &views) {
                                        off.fetch_add(1, Ordering::Relaxed);
                                    } else {
                                        let mut w = shared.lock().unwrap();
                                        assert!(list.bind(&mut w.0.title, &views));
                                        under.fetch_add(1, Ordering::Relaxed);
                                    }
                                    bound = (now[..colors].to_vec(), now.get(colors).copied());
                                }
                                1 => {
                                    let depth = rng.below(3) == 0;
                                    let k = pick(&mut rng, depth);
                                    let held = numbers[k].read().unwrap();
                                    let Some(now) = *held else { continue };
                                    let to = || clear_to(depth, call);
                                    let named = match kind(k) {
                                        Kind::Depth => view(keys[k], *rng.pick(&DEPTH_VIEWS), true),
                                        _ => view(keys[k], *rng.pick(&COLOR_VIEWS), false),
                                    };
                                    if list.try_clear(published, &named, to()) {
                                        off.fetch_add(1, Ordering::Relaxed);
                                    } else {
                                        let mut w = shared.lock().unwrap();
                                        assert!(list.clear(&mut w.0.title, &named, to()));
                                        under.fetch_add(1, Ordering::Relaxed);
                                    }
                                    log.push(seen_clear(now, &to()));
                                }
                                _ => {
                                    if rng.below(40) == 0 {
                                        let w = shared.lock().unwrap();
                                        list.draw_under_lock(&w.0.title, call);
                                    } else {
                                        list.draw(call);
                                    }
                                    log.push(Seen::Draw {
                                        color: bound.0.clone(),
                                        depth: bound.1,
                                        vertices: call,
                                    });
                                }
                            }
                        }
                        // Submit one of the lists, maybe one recorded a while ago.
                        let at = rng.below(lists.len());
                        let w = shared.lock().unwrap();
                        drain();
                        let whole = |t: &Rc<usize>| w.0.title.host.backend.whole(**t);
                        let seen = lists[at].commands(&w.0.title, whole);
                        drop(w);
                        old.fetch_add(u64::from(at != round % lists.len()), Ordering::Relaxed);
                        assert_eq!(seen, expected[at], "recorder {n}, round {round}");
                    }
                    lists.iter_mut().for_each(reset);
                })
            })
            .collect();
        s.spawn(|| {
            let mut rng = Rng(0xabad_1dea);
            while recording.load(Ordering::Relaxed) {
                let k = rng.below(keys.len());
                // The title waits until no thread names it in a call.
                let mut number = numbers[k].write().unwrap();
                if number.take().is_some() {
                    let mut w = shared.lock().unwrap();
                    drain();
                    w.0.title.texture_released(keys[k]);
                    gone.fetch_add(1, Ordering::Relaxed);
                }
                if rng.below(4) == 0 {
                    drop(number);
                    std::thread::yield_now();
                    number = numbers[k].write().unwrap();
                }
                *number = Some(make(&mut shared.lock().unwrap().0, k));
                drop(number);
                std::thread::sleep(Duration::from_micros(rng.below(50) as u64));
            }
        });
        let ended: Vec<_> = recorders.into_iter().map(|r| r.join()).collect();
        recording.store(false, Ordering::Relaxed);
        for result in ended {
            result.unwrap_or_else(|e| std::panic::resume_unwind(e));
        }
    });

    let [off, under, old, gone] = [off, under, old, gone].map(AtomicU64::into_inner);
    let counts =
        format!("{off} off the lock, {under} under it, {old} older lists, {gone} releases");
    assert!(off > under && old > 500 && gone > 20, "{counts}");
    let mut w = shared.into_inner().unwrap().0;
    for &key in &keys {
        w.title.texture_released(key);
    }
    drain();
    let sets = published.read();
    assert!(sets.by_views.is_empty() && sets.naming.is_empty());
    drop(w);
    // Every count came down to nothing: none was changed by two threads at once.
    let made = made.into_inner().unwrap();
    let counted = made.iter().filter(|t| t.0.strong_count() != 0).count();
    assert!(
        made.len() > 32 && counted == 0,
        "{counted} of {}",
        made.len()
    );
}

pub(in crate::native) struct SendWeak(pub(in crate::native) Weak<usize>);

// SAFETY: made and dropped by the lock's holder, or when one thread is left.
unsafe impl Send for SendWeak {}

fn seen_clear(texture: usize, to: &ClearTo) -> Seen {
    let texture = Some(texture);
    match to {
        ClearTo::Color(color, rects) => Seen::Clear {
            texture,
            color: Some(color.map(|c| f64::from(c).to_bits())),
            depth: None,
            rects: rects.as_ref().map(|r| r.iter().map(|r| r.right).collect()),
        },
        ClearTo::Depth(depth, stencil) => Seen::Clear {
            texture,
            color: None,
            depth: Some((depth.map(f32::to_bits), *stencil)),
            rects: None,
        },
    }
}

/// Five recorders and a thread that holds the lock most of the time, as the submit thread does:
/// how long recording a list takes, and how much of it is waiting.
#[test]
#[ignore = "benchmark: run --release --ignored --nocapture"]
fn recorders_wait_benchmark() {
    fn spin(time: Duration) {
        let start = Instant::now();
        while start.elapsed() < time {
            std::hint::spin_loop();
        }
    }
    let _one = one();
    const LISTS: usize = 120;
    for (name, off_lock) in [("under the lock", false), ("off the lock", true)] {
        let mut w = World::new();
        let keys = keys(12);
        for (i, &key) in keys.iter().enumerate() {
            let kind = if i < 8 { Kind::Color } else { Kind::Depth };
            w.title.texture_created(key, info(kind));
        }
        let published = w.published.clone();
        let shared = Mutex::new(Shared(w));
        let recording = AtomicBool::new(true);
        let (waited, waits) = (AtomicU64::new(0), AtomicU64::new(0));
        let start = Instant::now();
        std::thread::scope(|s| {
            let recorders: Vec<_> = (0..5u64)
                .map(|n| {
                    let (shared, published, keys) = (&shared, &published, &keys);
                    let (waited, waits) = (&waited, &waits);
                    s.spawn(move || {
                        let mut rng = Rng(0x5eed + n);
                        let mut list = List::default();
                        let lock = || {
                            let start = Instant::now();
                            let guard = shared.lock().unwrap();
                            waited.fetch_add(start.elapsed().as_nanos() as u64, Ordering::Relaxed);
                            waits.fetch_add(1, Ordering::Relaxed);
                            guard
                        };
                        for _ in 0..LISTS {
                            reset(&mut list);
                            // A list of the world: a few passes, each cleared or not, and draws.
                            for pass in 0..4u32 {
                                let views = Views {
                                    color: vec![Some(view(keys[rng.below(8)], None, false))],
                                    depth: Some(view(keys[8 + rng.below(4)], None, true)),
                                };
                                if !(off_lock && list.try_bind(published, &views)) {
                                    list.bind(&mut lock().0.title, &views);
                                }
                                let depth = views.depth.unwrap();
                                if pass % 2 == 0
                                    && !(off_lock
                                        && list.try_clear(published, &depth, clear_to(true, 0)))
                                {
                                    list.clear(&mut lock().0.title, &depth, clear_to(true, 0));
                                }
                                for draw in 0..20 {
                                    list.draw(draw);
                                    spin(Duration::from_micros(5));
                                }
                            }
                        }
                        reset(&mut list);
                    })
                })
                .collect();
            s.spawn(|| {
                // The phone's submit thread: holds of milliseconds, short gaps.
                while recording.load(Ordering::Relaxed) {
                    let guard = shared.lock().unwrap();
                    drain();
                    spin(Duration::from_micros(3000));
                    drop(guard);
                    spin(Duration::from_micros(200));
                }
            });
            for r in recorders {
                r.join().unwrap();
            }
            recording.store(false, Ordering::Relaxed);
        });
        let lists = (5 * LISTS) as f64;
        println!(
            "{name}: {:.3} ms a list and thread, {:.2} waits a list, {:.3} ms of waiting a list",
            start.elapsed().as_secs_f64() * 1e3 / LISTS as f64,
            waits.load(Ordering::Relaxed) as f64 / lists,
            waited.load(Ordering::Relaxed) as f64 / 1e6 / lists,
        );
        let _w = shared.lock().unwrap();
        drain();
    }
}
