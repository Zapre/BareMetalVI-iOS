//! A call that leaves its work to the lock's next holder has the effect of one that waits for the
//! lock: on the list it records into, and on the title.

use super::*;
use crate::native::copies::{Copied, Rows, Start, TextureCopy};
use crate::native::host::mirror_tests::Recording;
use crate::native::off_lock::tests::*;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{MutexGuard, RwLock, mpsc};
use std::time::{Duration, Instant};

/// The queue as `glue` keeps it. A mirror stands for a view of the texture at that address, which
/// makes its host texture.
type Queue = Later<usize, UnderLock<Recording>>;

/// What whoever takes the lock does first (`glue::lock`).
fn work_off(t: &mut Title<Recording>, queue: Queue) {
    drain();
    queue.in_order(|next| match next {
        Next::Mirrors(keys) => keys.iter().for_each(|&key| {
            t.realize(key);
        }),
        Next::Work(work) => work(t),
    });
}

/// A resource object. Its address names nothing else before it is freed.
struct Object {
    key: usize,
    free: Arc<Mutex<Vec<usize>>>,
}

impl Drop for Object {
    fn drop(&mut self) {
        self.free.lock().unwrap().push(self.key);
    }
}

/// `glue::buffer_released`'s work.
fn release_buffer(t: &mut Title<Recording>, object: Object) {
    t.host.release_resource(object.key);
    t.texture_released(object.key);
}

fn release_texture(t: &mut Title<Recording>, key: usize) {
    t.host.release_resource(key);
    t.texture_released(key);
}

#[test]
fn everything_comes_in_the_order_it_was_queued() {
    let mut rng = Rng(0x51_5ec0);
    for _ in 0..3000 {
        let mut later: Later<(usize, usize), usize> = Later::new();
        let mut queued = Vec::new();
        for n in 0..rng.below(24) {
            let first = later.mirrors().is_empty();
            match rng.below(3) {
                0 => later.work(n),
                1 => assert_eq!(later.mirror([(n, 0)]), first),
                _ => assert_eq!(later.mirror((0..5).map(|i| (n, i))), first),
            }
            match later.work.last() {
                Some(&(at, last)) if last == n && at == later.mirrors.len() => {
                    queued.push((n, None))
                }
                _ => {
                    let new = later.mirrors.iter().filter(|m| m.0 == n);
                    queued.extend(new.map(|m| (n, Some(m.1))));
                }
            }
        }
        assert_eq!(later.len(), queued.len());
        let (mut seen, mut last_was_run) = (Vec::new(), false);
        later.in_order(|next| match next {
            Next::Mirrors(run) => {
                assert!(!last_was_run && !run.is_empty(), "one run where two came");
                last_was_run = true;
                seen.extend(run.iter().map(|&(n, i)| (n, Some(i))));
            }
            Next::Work(n) => {
                last_was_run = false;
                seen.push((n, None));
            }
        });
        assert_eq!(seen, queued);
    }
}

/// One of two titles that are told the same.
struct Side {
    w: World,
    lists: [List; 3],
    drew: Mutex<Drew<Recording>>,
    submitted: Vec<List>,
    /// What became of each copy, in the order they were made.
    copied: Arc<Mutex<Vec<Copied>>>,
}

impl Side {
    fn new() -> Side {
        Side {
            w: World::new(),
            lists: Default::default(),
            drew: Mutex::default(),
            submitted: Vec::new(),
            copied: Arc::default(),
        }
    }

    /// `glue::submit_now`, from where it holds the lock to make marks.
    fn take_marks(&mut self) {
        let keys = self.drew.lock().unwrap().take(&self.w.title);
        keys.into_iter()
            .for_each(|key| self.w.title.gpu_written(key));
    }

    /// The title's state as calls that follow see it.
    fn state(&self, keys: &[usize], calls: &[Views]) -> impl PartialEq + std::fmt::Debug + use<> {
        let t = &self.w.title;
        let textures: Vec<_> = keys
            .iter()
            .map(|&k| {
                let host = t.host.texture_at(k).map(|texture| *texture);
                let (known, dropped) = (t.host.knows(k), t.host.dropped_count(k));
                (known, host, t.written_by_gpu(k), dropped, t.format_of(k))
            })
            .collect();
        let published: Vec<bool> = calls
            .iter()
            .map(|c| self.w.published.get(&c.words().unwrap()).is_some())
            .collect();
        (textures, published, self.copied.lock().unwrap().clone())
    }
}

/// The same calls to two titles: `now` does each at once, `later` queues what need not wait.
struct Twins {
    now: Side,
    later: Side,
    queue: Queue,
}

impl Twins {
    /// `glue::change`.
    fn change(&mut self, change: impl Fn(&mut Title<Recording>) + Clone + Send + 'static) {
        change(&mut self.now.w.title);
        self.queue.work(Box::new(change));
    }

    /// Somebody takes the lock.
    fn lock(&mut self) {
        work_off(&mut self.later.w.title, std::mem::take(&mut self.queue));
    }

    /// A call that waits for the lock.
    fn locked<R: PartialEq + std::fmt::Debug>(&mut self, call: impl Fn(&mut Side) -> R) -> R {
        self.lock();
        let (now, later) = (call(&mut self.now), call(&mut self.later));
        assert_eq!(later, now);
        now
    }

    /// `glue::record_copy`, each side's own way.
    fn copy_now(&mut self, list: usize, copy: &TextureCopy) {
        let side = &mut self.now;
        let done = copy.record(
            &mut side.w.title,
            &mut side.lists[list].title.list,
            |_, _| (),
        );
        side.copied.lock().unwrap().push(done);
        if let (Copied::Recorded, Some(key)) = (done, copy.writes()) {
            side.drew.lock().unwrap().insert(key);
        }
    }

    fn copy_later(&mut self, list: usize, copy: TextureCopy) {
        let copied = self.later.copied.clone();
        let place = record(
            |work| self.queue.work(work),
            &self.later.drew,
            retire_cmds,
            copy.writes(),
            move |t, list| {
                let done = copy.record(t, list, |_, _| ());
                copied.lock().unwrap().push(done);
                done == Copied::Recorded
            },
        );
        self.later.lists[list].push_late(place);
    }
}

/// The sizes of a `Kind::Color` texture's levels.
fn sizes() -> Vec<[usize; 3]> {
    vec![[64, 64, 1], [32, 32, 1], [16, 16, 1]]
}

/// A copy from or to one of `keys`, whatever they are, `n` in its origins.
fn copy(rng: &mut Rng, keys: &[usize], n: usize) -> impl Fn() -> TextureCopy + use<> {
    let (src, dst, kind) = (*rng.pick(keys), *rng.pick(keys), rng.below(6));
    let (from, to) = (rng.below(3), rng.below(3));
    let start = move |mip, x| Start {
        mip,
        slice: x % 4,
        origin: [x, n, 0],
    };
    let rows = Rows {
        address: 0x9_0000 + n as u64 * 0x100,
        len: 64,
        row_pitch: 16,
        slice_pitch: 64,
    };
    let size = [4, 4, 1];
    move || match kind {
        0 => TextureCopy::Whole {
            src,
            dst,
            sizes: sizes(),
            slices: 4,
            formats: |a, b| a == b,
        },
        1 => TextureCopy::FromRows {
            src: rows,
            dst: (dst, start(to, 2)),
            size,
        },
        2 => TextureCopy::ToRows {
            src: (src, start(from, 3)),
            dst: rows,
            size,
        },
        _ => TextureCopy::Region {
            src: (src, start(from, 0)),
            dst: (dst, start(to, 1)),
            size,
        },
    }
}

/// Random calls to twin titles, one of which queues what need not wait and has its lock taken at
/// random moments: the same host textures made in the same order, the same marks, the same
/// commands in the same places. Addresses are used again, for textures and for buffers.
#[test]
fn a_queued_call_does_what_a_waiting_one_does() {
    let _one = one();
    let keys = keys(12);
    let mut counts = [0usize; 6];
    for seed in 1..=40u64 {
        let mut rng = Rng(seed * 0x9e37_79b9_7f4a);
        let mut t = Twins {
            now: Side::new(),
            later: Side::new(),
            queue: Later::new(),
        };
        let free = Arc::new(Mutex::new(keys.clone()));
        let mut alive: Vec<(usize, Option<Kind>)> = Vec::new();
        let calls: Vec<Views> = (0..40).map(|_| Views::random(&mut rng, &keys)).collect();
        for n in 0..1500usize {
            let list = rng.below(3);
            match rng.below(24) {
                // A resource is made, and maybe a view of it or a barrier that gives it to the GPU.
                0..=3 => {
                    let Some(key) = free.lock().unwrap().pop() else {
                        continue;
                    };
                    let kinds = [Kind::Color, Kind::Color, Kind::Depth, Kind::Sampled];
                    let kind = (rng.below(4) != 0).then(|| *rng.pick(&kinds));
                    let place = rng.below(8);
                    match kind {
                        Some(kind) => {
                            t.change(move |t| t.texture_created(key, info_in(place, kind)))
                        }
                        None => t.change(move |t| t.host.register_buffer(key, 0x10_0000, 64)),
                    }
                    if kind.is_some() && rng.below(4) == 0 {
                        t.change(move |t| t.gpu_owned_by_barrier(key));
                    }
                    alive.push((key, kind));
                }
                // A view: its texture is made.
                4 | 5 => {
                    let key = *rng.pick(&keys);
                    t.now.w.title.realize(key);
                    t.queue.mirror([key]);
                }
                // The last reference to a resource goes: only a texture's waits for the lock.
                6 | 7 if !alive.is_empty() => {
                    let (key, kind) = alive.swap_remove(rng.below(alive.len()));
                    for side in [&t.now, &t.later] {
                        side.drew.lock().unwrap().remove(key);
                    }
                    if kind.is_some() {
                        t.locked(|side| release_texture(&mut side.w.title, key));
                        free.lock().unwrap().push(key);
                    } else {
                        release_buffer(
                            &mut t.now.w.title,
                            Object {
                                key,
                                free: Arc::default(),
                            },
                        );
                        let object = Object {
                            key,
                            free: free.clone(),
                        };
                        t.queue.work(Box::new(move |t| release_buffer(t, object)));
                        counts[0] += 1;
                    }
                }
                // The host makes a texture again without its top level.
                8 => {
                    let key = *rng.pick(&keys);
                    t.locked(|side| {
                        side.w.title.realize(key);
                        let desc = info(Kind::Color).host_desc_without(1).unwrap();
                        side.w.title.replace_levels(key, 1, &desc, 0)
                    });
                }
                9..=13 => {
                    let copy = copy(&mut rng, &keys, n);
                    t.copy_now(list, &copy());
                    t.copy_later(list, copy());
                }
                14 | 15 => {
                    let call = rng.pick(&calls);
                    let made = t.now.lists[list].bind(&mut t.now.w.title, call);
                    if t.later.lists[list].try_bind(&t.later.w.published, call) {
                        assert!(made);
                        counts[1] += usize::from(!t.queue.is_empty());
                    } else {
                        t.lock();
                        let bound = t.later.lists[list].bind(&mut t.later.w.title, call);
                        assert_eq!(bound, made);
                    }
                }
                16 => {
                    let (key, n) = (*rng.pick(&keys), n as u32);
                    let depth = rng.below(3) == 0;
                    let view = match depth {
                        true => view(key, *rng.pick(&DEPTH_VIEWS), true),
                        false => view(key, *rng.pick(&COLOR_VIEWS), false),
                    };
                    let to = || clear_to(depth, n);
                    let made = t.now.lists[list].clear(&mut t.now.w.title, &view, to());
                    if t.later.lists[list].try_clear(&t.later.w.published, &view, to()) {
                        assert!(made);
                    } else {
                        t.lock();
                        let cleared = t.later.lists[list].clear(&mut t.later.w.title, &view, to());
                        assert_eq!(cleared, made);
                    }
                    if made {
                        t.now.drew.lock().unwrap().insert(key);
                        t.later.drew.lock().unwrap().insert(key);
                    }
                }
                17 | 18 => {
                    t.now.lists[list].draw_under_lock(&t.now.w.title, n as u32);
                    t.later.lists[list].draw(n as u32);
                }
                // `ExecuteCommandLists`: the marks are taken at the call, the recording goes to
                // the submit thread.
                19 => {
                    let drew = std::mem::take(&mut *t.now.drew.lock().unwrap());
                    drew.apply(&mut t.now.w.title);
                    let drew = std::mem::take(&mut *t.later.drew.lock().unwrap());
                    if !drew.is_empty() {
                        t.queue.work(Box::new(move |t| drew.apply(t)));
                    }
                    for side in [&mut t.now, &mut t.later] {
                        let recorded = std::mem::take(&mut side.lists[list]);
                        side.submitted.push(recorded);
                    }
                }
                // The submit thread takes the lock, and while it holds it another copy is called,
                // which finds the lock taken: it comes after.
                20 | 21 => {
                    t.lock();
                    let copy = copy(&mut rng, &keys, n);
                    t.copy_later(list, copy());
                    t.later.take_marks();
                    t.now.take_marks();
                    let submitted =
                        [&mut t.now, &mut t.later].map(|s| std::mem::take(&mut s.submitted));
                    let [mut now, mut later] = submitted;
                    for (now, later) in now.iter_mut().zip(&mut later) {
                        let now = now.commands(&t.now.w.title, |t| **t);
                        assert_eq!(later.commands(&t.later.w.title, |t| **t), now);
                        counts[2] += now.len();
                    }
                    t.copy_now(list, &copy());
                }
                22 => {
                    let (key, unmapped) = (*rng.pick(&keys), rng.below(2) == 0);
                    t.locked(|side| side.w.title.cpu_wrote_texture(key, unmapped));
                }
                _ => {
                    reset(&mut t.now.lists[list]);
                    reset(&mut t.later.lists[list]);
                }
            }
            counts[3] = counts[3].max(t.queue.len());
            if rng.below(6) == 0 {
                t.lock();
                assert_eq!(
                    t.later.state(&keys, &calls),
                    t.now.state(&keys, &calls),
                    "seed {seed}, call {n}"
                );
            }
        }
        t.lock();
        drain();
        let copied = t.now.copied.lock().unwrap();
        counts[4] += copied.iter().filter(|c| **c == Copied::Recorded).count();
        counts[5] += copied.iter().filter(|c| **c == Copied::Skipped).count();
    }
    let [released, bound, commands, longest, recorded, skipped] = counts;
    assert!(
        released > 500 && bound > 200 && commands > 5000 && longest > 10,
        "{counts:?}"
    );
    assert!(recorded > 2000 && skipped > 50, "{counts:?}");
}

/// Random calls to twin titles, one of which queues what need not wait and has its lock taken at
/// random moments: the same host textures made in the same order, the same marks, the same
/// commands in the same places. Addresses are used again, for textures and for buffers.
#[test]
fn mr_gpu_a_queued_call_does_the_same_while_textures_are_filled_first() {
    let _one = one();
    let keys = keys(12);
    let mut counts = [0usize; 6];
    let mut done = [0usize; 4];
    for seed in 1..=40u64 {
        let mut rng = Rng(seed * 0x9e37_79b9_7f4a);
        let mut t = Twins {
            now: Side::new(),
            later: Side::new(),
            queue: Later::new(),
        };
        t.now.w.title.mr_fill_first();
        t.later.w.title.mr_fill_first();
        let free = Arc::new(Mutex::new(keys.clone()));
        let mut alive: Vec<(usize, Option<Kind>)> = Vec::new();
        let calls: Vec<Views> = (0..40).map(|_| Views::random(&mut rng, &keys)).collect();
        for n in 0..1500usize {
            let list = rng.below(3);
            match rng.below(30) {
                // A resource is made, and maybe a view of it or a barrier that gives it to the GPU.
                0..=3 => {
                    let Some(key) = free.lock().unwrap().pop() else {
                        continue;
                    };
                    let kinds = [Kind::Color, Kind::Color, Kind::Depth, Kind::Sampled];
                    let kind = (rng.below(4) != 0).then(|| *rng.pick(&kinds));
                    let place = rng.below(8);
                    match kind {
                        Some(kind) => {
                            t.change(move |t| t.texture_created(key, info_in(place, kind)))
                        }
                        None => t.change(move |t| t.host.register_buffer(key, 0x10_0000, 64)),
                    }
                    if kind.is_some() && rng.below(4) == 0 {
                        t.change(move |t| t.gpu_owned_by_barrier(key));
                    }
                    alive.push((key, kind));
                }
                // A view: its texture is made.
                4 | 5 => {
                    let key = *rng.pick(&keys);
                    t.now.w.title.realize(key);
                    t.queue.mirror([key]);
                }
                // The last reference to a resource goes: only a texture's waits for the lock.
                6 | 7 if !alive.is_empty() => {
                    let (key, kind) = alive.swap_remove(rng.below(alive.len()));
                    for side in [&t.now, &t.later] {
                        side.drew.lock().unwrap().remove(key);
                    }
                    if kind.is_some() {
                        t.locked(|side| release_texture(&mut side.w.title, key));
                        free.lock().unwrap().push(key);
                    } else {
                        release_buffer(
                            &mut t.now.w.title,
                            Object {
                                key,
                                free: Arc::default(),
                            },
                        );
                        let object = Object {
                            key,
                            free: free.clone(),
                        };
                        t.queue.work(Box::new(move |t| release_buffer(t, object)));
                        counts[0] += 1;
                    }
                }
                // The host makes a texture again without its top level.
                8 => {
                    let key = *rng.pick(&keys);
                    t.locked(|side| {
                        side.w.title.realize(key);
                        let desc = info(Kind::Color).host_desc_without(1).unwrap();
                        side.w.title.replace_levels(key, 1, &desc, 0)
                    });
                }
                9..=13 => {
                    let copy = copy(&mut rng, &keys, n);
                    t.copy_now(list, &copy());
                    t.copy_later(list, copy());
                }
                14 | 15 => {
                    let call = rng.pick(&calls);
                    let made = t.now.lists[list].bind(&mut t.now.w.title, call);
                    if t.later.lists[list].try_bind(&t.later.w.published, call) {
                        assert!(made);
                        counts[1] += usize::from(!t.queue.is_empty());
                    } else {
                        t.lock();
                        let bound = t.later.lists[list].bind(&mut t.later.w.title, call);
                        assert_eq!(bound, made);
                    }
                }
                16 => {
                    let (key, n) = (*rng.pick(&keys), n as u32);
                    let depth = rng.below(3) == 0;
                    let view = match depth {
                        true => view(key, *rng.pick(&DEPTH_VIEWS), true),
                        false => view(key, *rng.pick(&COLOR_VIEWS), false),
                    };
                    let to = || clear_to(depth, n);
                    let made = t.now.lists[list].clear(&mut t.now.w.title, &view, to());
                    if t.later.lists[list].try_clear(&t.later.w.published, &view, to()) {
                        assert!(made);
                    } else {
                        t.lock();
                        let cleared = t.later.lists[list].clear(&mut t.later.w.title, &view, to());
                        assert_eq!(cleared, made);
                    }
                    if made {
                        t.now.drew.lock().unwrap().insert(key);
                        t.later.drew.lock().unwrap().insert(key);
                    }
                }
                17 | 18 => {
                    t.now.lists[list].draw_under_lock(&t.now.w.title, n as u32);
                    t.later.lists[list].draw(n as u32);
                }
                // `ExecuteCommandLists`: the marks are taken at the call, the recording goes to
                // the submit thread.
                19 => {
                    let drew = std::mem::take(&mut *t.now.drew.lock().unwrap());
                    drew.apply(&mut t.now.w.title);
                    let drew = std::mem::take(&mut *t.later.drew.lock().unwrap());
                    if !drew.is_empty() {
                        t.queue.work(Box::new(move |t| drew.apply(t)));
                    }
                    for side in [&mut t.now, &mut t.later] {
                        let recorded = std::mem::take(&mut side.lists[list]);
                        side.submitted.push(recorded);
                    }
                }
                // The submit thread takes the lock, and while it holds it another copy is called,
                // which finds the lock taken: it comes after.
                20 | 21 => {
                    t.lock();
                    let copy = copy(&mut rng, &keys, n);
                    t.copy_later(list, copy());
                    t.later.take_marks();
                    t.now.take_marks();
                    let submitted =
                        [&mut t.now, &mut t.later].map(|s| std::mem::take(&mut s.submitted));
                    let [mut now, mut later] = submitted;
                    for (now, later) in now.iter_mut().zip(&mut later) {
                        let now = now.commands(&t.now.w.title, |t| **t);
                        assert_eq!(later.commands(&t.later.w.title, |t| **t), now);
                        counts[2] += now.len();
                    }
                    t.copy_now(list, &copy());
                }
                22 => {
                    let (key, unmapped) = (*rng.pick(&keys), rng.below(2) == 0);
                    t.locked(|side| side.w.title.cpu_wrote_texture(key, unmapped));
                }
                24..=28 => {
                    let (what, key) = ([0, 0, 1, 2, 3][rng.below(5)], *rng.pick(&keys));
                    let did = t.locked(|side| side.w.title.mr_do(what, key));
                    done[what] += usize::from(did != 0);
                }
                _ => {
                    reset(&mut t.now.lists[list]);
                    reset(&mut t.later.lists[list]);
                }
            }
            counts[3] = counts[3].max(t.queue.len());
            if rng.below(6) == 0 {
                t.lock();
                assert_eq!(
                    t.later.state(&keys, &calls),
                    t.now.state(&keys, &calls),
                    "seed {seed}, call {n}"
                );
            }
        }
        t.lock();
        drain();
        let copied = t.now.copied.lock().unwrap();
        counts[4] += copied.iter().filter(|c| **c == Copied::Recorded).count();
        counts[5] += copied.iter().filter(|c| **c == Copied::Skipped).count();
    }
    println!("{counts:?} {done:?} {:?}", Title::<Recording>::mr_done());
}

/// The title behind its lock and the queue in front of it, as `glue` keeps them.
struct Host {
    title: Mutex<Shared>,
    queue: Mutex<Queue>,
    drew: Mutex<Drew<Recording>>,
}

impl Host {
    fn lock(&self) -> MutexGuard<'_, Shared> {
        let mut title = self.title.lock().unwrap();
        let queue = std::mem::take(&mut *self.queue.lock().unwrap());
        work_off(&mut title.0.title, queue);
        title
    }

    fn later(&self, work: UnderLock<Recording>) {
        self.queue.lock().unwrap().work(work);
    }
}

/// A recording on its way to the submit thread, and what it must hold.
struct Sent {
    list: List,
    expected: Vec<Seen>,
    what: String,
}

// SAFETY: moved by value (`glue::Job`); the submit thread reads it under the lock.
unsafe impl Send for Sent {}

/// Four threads record copies, clears and draws into their own lists and hand them in or reset
/// them, a fifth makes and releases textures and buffers at the same addresses, a sixth submits.
/// None waits for the lock but for the release of a texture and the first use of a target. Each
/// list, when it is submitted, holds its calls in order, each with the texture its address named
/// when the call was made. In the end everything is freed once.
///
/// The title's part of the contract is a lock a resource: it does not release what a thread is
/// naming in a call. It may the moment the call has returned.
#[test]
fn lists_keep_order_and_textures_while_resources_come_and_go() {
    const ROUNDS: usize = 3000;
    let _one = one();
    let w = World::new();
    let published = w.published.clone();
    let host = Host {
        title: Mutex::new(Shared(w)),
        queue: Mutex::default(),
        drew: Mutex::default(),
    };
    let all = keys(20);
    let (textures, buffers) = all.split_at(12);
    // The number of the texture now at each address. Host textures get their own numbers.
    let numbers: Vec<RwLock<usize>> = textures.iter().map(|_| RwLock::new(0)).collect();
    let next = AtomicU64::new(1);
    let made: Arc<Mutex<HashMap<usize, usize>>> = Arc::default();
    let counted: Arc<Mutex<Vec<SendWeak>>> = Arc::default();
    let make = |k: usize| {
        let number = next.fetch_add(1, Ordering::Relaxed) as usize;
        let (key, made, counted) = (textures[k], made.clone(), counted.clone());
        host.later(Box::new(move |t| {
            t.texture_created(key, info(Kind::Color));
            let texture = t.texture_of(key).unwrap();
            made.lock().unwrap().insert(*texture, number);
            counted
                .lock()
                .unwrap()
                .push(SendWeak(Rc::downgrade(&texture)));
        }));
        number
    };
    for (k, number) in numbers.iter().enumerate() {
        *number.write().unwrap() = make(k);
    }
    let recording = AtomicBool::new(true);
    let [submitted, copies, gone] = [const { AtomicU64::new(0) }; 3];
    let began = Instant::now();
    let free = Arc::new(Mutex::new(buffers.to_vec()));

    std::thread::scope(|s| {
        let (to_submit, jobs) = mpsc::sync_channel::<Sent>(16);
        let recorders: Vec<_> = (0..4u64)
            .map(|who| {
                let (host, published, numbers, to_submit) =
                    (&host, &published, &numbers, to_submit.clone());
                let (copies, gone) = (&copies, &gone);
                s.spawn(move || {
                    let mut rng = Rng(0xc0_ffee + who);
                    let mut list = List::default();
                    let mut expected = Vec::new();
                    let mut bound = Vec::new();
                    for round in 0..ROUNDS {
                        // Textures go all along, however busy the machine is.
                        while gone.load(Ordering::Relaxed) < round as u64 / 5 {
                            assert!(began.elapsed() < Duration::from_secs(60), "no releases");
                            std::thread::yield_now();
                        }
                        for call in 1..=rng.below(40) {
                            let k = [rng.below(12), rng.below(12)];
                            // The title's own guard: neither goes during the call.
                            let mut order = k;
                            order.sort_unstable();
                            let first = numbers[order[0]].read().unwrap();
                            let second =
                                (order[0] != order[1]).then(|| numbers[order[1]].read().unwrap());
                            let number = |k: usize| match k == order[0] {
                                true => *first,
                                false => **second.as_ref().unwrap(),
                            };
                            let at = |mip, slice| Start {
                                mip,
                                slice,
                                origin: [call, round, 0],
                            };
                            match rng.below(5) {
                                0..=2 => {
                                    let (mips, size) = ([rng.below(3), rng.below(3)], [1, 2, 1]);
                                    let copy = TextureCopy::Region {
                                        src: (textures[k[0]], at(mips[0], 0)),
                                        dst: (textures[k[1]], at(mips[1], 1)),
                                        size,
                                    };
                                    let place = record(
                                        |work| host.later(work),
                                        &host.drew,
                                        retire_cmds,
                                        copy.writes(),
                                        move |t, list| {
                                            copy.record(t, list, |_, _| ()) == Copied::Recorded
                                        },
                                    );
                                    list.push_late(place);
                                    let origin = [call, round, 0];
                                    expected.push(Seen::Copy {
                                        src: Ok((number(k[0]), mips[0], 0, origin)),
                                        dst: Ok((number(k[1]), mips[1], 1, origin)),
                                        size,
                                    });
                                    copies.fetch_add(1, Ordering::Relaxed);
                                }
                                3 => {
                                    let views = Views::color(&[textures[k[0]]]);
                                    if !list.try_bind(published, &views) {
                                        let mut t = host.lock();
                                        assert!(list.bind(&mut t.0.title, &views));
                                    }
                                    bound = vec![number(k[0])];
                                }
                                _ => {
                                    list.draw(call as u32);
                                    expected.push(Seen::Draw {
                                        color: bound.clone(),
                                        depth: None,
                                        vertices: call as u32,
                                    });
                                }
                            }
                        }
                        bound.clear();
                        if rng.below(4) == 0 {
                            // Reset, its copies maybe still to be made.
                            reset(&mut list);
                            expected.clear();
                            continue;
                        }
                        let drew = std::mem::take(&mut *host.drew.lock().unwrap());
                        if !drew.is_empty() {
                            host.later(Box::new(move |t| drew.apply(t)));
                        }
                        let sent = Sent {
                            list: std::mem::take(&mut list),
                            expected: std::mem::take(&mut expected),
                            what: format!("recorder {who}, round {round}"),
                        };
                        to_submit.send(sent).unwrap();
                    }
                    reset(&mut list);
                })
            })
            .collect();
        drop(to_submit);
        let submit = s.spawn(|| {
            for Sent {
                mut list,
                expected,
                what,
            } in jobs
            {
                let mut t = host.lock();
                let t = &mut t.0.title;
                for key in host.drew.lock().unwrap().take(t) {
                    t.gpu_written(key);
                }
                let made = made.lock().unwrap();
                let name = |texture: &Rc<usize>| made[&t.host.backend.whole(**texture)];
                assert_eq!(list.commands(t, name), expected, "{what}");
                reset(&mut list);
                submitted.fetch_add(1, Ordering::Relaxed);
            }
        });
        s.spawn(|| {
            let mut rng = Rng(0xfeed_f00d);
            let mut alive = Vec::new();
            while recording.load(Ordering::Relaxed) {
                if rng.below(3) == 0 {
                    let k = rng.below(12);
                    // The title waits until no thread names it in a call.
                    let mut number = numbers[k].write().unwrap();
                    host.drew.lock().unwrap().remove(textures[k]);
                    release_texture(&mut host.lock().0.title, textures[k]);
                    *number = make(k);
                    gone.fetch_add(1, Ordering::Relaxed);
                } else if let Some(key) = free.lock().unwrap().pop() {
                    host.later(Box::new(move |t| {
                        assert!(!t.host.knows(key), "the buffer before it is still there");
                        t.host.register_buffer(key, 0x40_0000, 256);
                    }));
                    alive.push(key);
                }
                if rng.below(2) == 0 && !alive.is_empty() {
                    let key = alive.swap_remove(rng.below(alive.len()));
                    let object = Object {
                        key,
                        free: free.clone(),
                    };
                    host.later(Box::new(move |t| release_buffer(t, object)));
                }
                std::thread::yield_now();
            }
            for key in alive {
                let object = Object {
                    key,
                    free: free.clone(),
                };
                host.later(Box::new(move |t| release_buffer(t, object)));
            }
        });
        let ended: Vec<_> = recorders.into_iter().map(|r| r.join()).collect();
        let submit = submit.join();
        recording.store(false, Ordering::Relaxed);
        for result in ended.into_iter().chain([submit]) {
            result.unwrap_or_else(|e| std::panic::resume_unwind(e));
        }
    });

    let counts = [submitted, copies, gone].map(AtomicU64::into_inner);
    assert!(
        counts[0] > 4000 && counts[1] > 50_000 && counts[2] > 500,
        "{counts:?}"
    );
    {
        let mut t = host.lock();
        for &key in textures {
            release_texture(&mut t.0.title, key);
        }
        drop(std::mem::take(&mut *host.drew.lock().unwrap()));
        drain();
        assert!(buffers.iter().all(|&key| !t.0.title.host.knows(key)));
    }
    assert!(host.queue.lock().unwrap().is_empty());
    let mut free = free.lock().unwrap().clone();
    free.sort_unstable();
    assert_eq!(free, buffers, "every buffer object is freed once");
    drop(host);
    let counted = counted.lock().unwrap();
    let left = counted.iter().filter(|t| t.0.strong_count() != 0).count();
    assert!(
        counted.len() > 100 && left == 0,
        "{left} of {}",
        counted.len()
    );
}

/// A thread that lets go of a call last does not touch the counts of its textures: the lock's
/// next holder does.
#[test]
fn the_last_use_of_a_call_goes_to_the_lock() {
    let _one = one();
    drain();
    let mut w = World::new();
    let key = keys(1)[0];
    w.title.texture_created(key, info(Kind::Color));
    let texture = Rc::downgrade(&w.title.texture_of(key).unwrap());
    let before = texture.strong_count();
    let (mut queue, drew) = (Queue::new(), Mutex::default());
    let copy = copy_onto_itself(key);
    let place = record(
        |work| queue.work(work),
        &drew,
        retire_cmds,
        copy.writes(),
        move |t, list| copy.record(t, list, |_, _| ()) == Copied::Recorded,
    );
    work_off(&mut w.title, queue);
    assert_eq!(texture.strong_count(), before + 2, "its source and target");
    // Off the lock from here: the release of the texture forgets the mark, and the list goes.
    drew.lock().unwrap().remove(key);
    assert!(drew.lock().unwrap().is_empty());
    drop(place);
    assert_eq!(
        texture.strong_count(),
        before + 2,
        "left to the lock's next holder"
    );
    drain();
    assert_eq!(texture.strong_count(), before);
}

fn copy_onto_itself(key: usize) -> TextureCopy {
    let at = |slice| Start {
        mip: 0,
        slice,
        origin: [0; 3],
    };
    TextureCopy::Region {
        src: (key, at(0)),
        dst: (key, at(1)),
        size: [1; 3],
    }
}

/// The marks of what is drawn, by the submission that takes them.
#[test]
fn a_mark_is_taken_by_the_submission_after_its_call() {
    let _one = one();
    let mut w = World::new();
    let keys = keys(3);
    for &key in &keys {
        w.title.texture_created(key, info(Kind::Sampled));
        w.title.realize(key);
        w.title.gpu_owned_by_barrier(key);
        w.title.cpu_wrote_texture(key, true);
        assert!(!w.title.written_by_gpu(key));
    }
    let mut queue = Queue::new();
    let drew: Mutex<Drew<Recording>> = Mutex::default();
    let late = |queue: &mut Queue, key: usize, wrote: bool| {
        record(
            |work| {
                let marks = drew.lock().unwrap();
                assert!(!marks.late.iter().any(|m| m.0 == key), "marked too soon");
                queue.work(work);
            },
            &drew,
            retire_cmds,
            Some(key),
            move |_, _| wrote,
        )
    };

    // Drawn, submitted, drawn again, and then the CPU writes it: the second draw's mark is still
    // there for the next submission.
    let [a, b, c] = keys[..] else { unreachable!() };
    drew.lock().unwrap().insert(a);
    let first = std::mem::take(&mut *drew.lock().unwrap());
    queue.work(Box::new(move |t| {
        t.gpu_owned_by_barrier(a);
        first.apply(t);
        assert!(t.written_by_gpu(a));
    }));
    drew.lock().unwrap().insert(a);
    work_off(&mut w.title, std::mem::take(&mut queue));
    w.title.cpu_wrote_texture(a, true);
    assert!(!w.title.written_by_gpu(a));
    let marks = drew.lock().unwrap().take(&w.title);
    assert_eq!(marks.into_iter().collect::<Vec<_>>(), [a]);

    // The submit thread holds the lock when a copy into `b` is called: the mark waits for the
    // submission after it, with the copy.
    let place = late(&mut queue, b, true);
    assert!(drew.lock().unwrap().take(&w.title).is_empty());
    work_off(&mut w.title, std::mem::take(&mut queue));
    assert!(drew.lock().unwrap().take(&w.title).contains(&b));
    assert!(drew.lock().unwrap().is_empty());
    assert!(place.cmds(&w.title).is_empty());

    // A copy the host refuses writes nothing.
    let _place = late(&mut queue, c, false);
    work_off(&mut w.title, std::mem::take(&mut queue));
    assert!(drew.lock().unwrap().take(&w.title).is_empty());
    assert!(drew.lock().unwrap().is_empty());
}

/// The render thread's calls of a frame (copies, buffers made and released) while another thread
/// holds the lock most of the time, as the submit thread does.
#[test]
#[ignore = "benchmark: run --release --ignored --nocapture"]
fn render_thread_wait_benchmark() {
    fn spin(time: Duration) {
        let start = Instant::now();
        while start.elapsed() < time {
            std::hint::spin_loop();
        }
    }
    const FRAMES: usize = 100;
    let _one = one();
    for waits in [true, false] {
        let mut w = World::new();
        let keys = keys(80);
        for &key in &keys[..16] {
            w.title.texture_created(key, info(Kind::Color));
            w.title.realize(key);
        }
        let host = Host {
            title: Mutex::new(Shared(w)),
            queue: Mutex::default(),
            drew: Mutex::default(),
        };
        let done = AtomicBool::new(false);
        let (mut calls, mut worst) = (Duration::ZERO, Duration::ZERO);
        std::thread::scope(|s| {
            // Four held out of five milliseconds, a millisecond at a time.
            s.spawn(|| {
                while !done.load(Ordering::Relaxed) {
                    for _ in 0..4 {
                        let title = host.lock();
                        spin(Duration::from_millis(1));
                        drop(title);
                        spin(Duration::from_micros(20));
                    }
                    spin(Duration::from_millis(1));
                }
            });
            let free: Arc<Mutex<Vec<usize>>> = Arc::default();
            for frame in 0..FRAMES {
                let mut list = List::default();
                let started = Instant::now();
                for n in 0..12 {
                    let copy = TextureCopy::Region {
                        src: (keys[n], at_zero()),
                        dst: (keys[(n + 1 + frame % 3) % 16], at_zero()),
                        size: [8, 8, 1],
                    };
                    if waits {
                        let mut t = host.lock();
                        copy.record(&mut t.0.title, &mut list.title.list, |_, _| ());
                        continue;
                    }
                    let place = record(
                        |work| host.later(work),
                        &host.drew,
                        retire_cmds,
                        copy.writes(),
                        move |t, list| copy.record(t, list, |_, _| ()) == Copied::Recorded,
                    );
                    list.push_late(place);
                }
                for &key in &keys[16..36] {
                    let free = free.clone();
                    let object = Object { key, free };
                    if waits {
                        let t = host.lock();
                        t.0.title.host.register_buffer(key, 0x50_0000, 64);
                        drop(t);
                        release_buffer(&mut host.lock().0.title, object);
                        continue;
                    }
                    host.later(Box::new(move |t| {
                        t.host.register_buffer(key, 0x50_0000, 64);
                    }));
                    host.later(Box::new(move |t| release_buffer(t, object)));
                }
                let spent = started.elapsed();
                (calls, worst) = (calls + spent, worst.max(spent));
                reset(&mut list);
                spin(Duration::from_millis(2));
            }
            done.store(true, Ordering::Relaxed);
        });
        drop(host.lock());
        println!(
            "{}: {:.3} ms a frame of 12 copies and 40 other calls, the worst {:.3} ms",
            if waits {
                "under the lock"
            } else {
                "left to its next holder"
            },
            calls.as_secs_f64() * 1e3 / FRAMES as f64,
            worst.as_secs_f64() * 1e3
        );
        drop(std::mem::take(&mut *host.drew.lock().unwrap()));
        drain();
    }
}

/// What a backlog costs the thread that takes the lock next (in play the submit thread): the
/// longest queue a call leaves before it tries for the lock itself (4096), in a title with as many
/// textures as a world has, a mirror between every two of them.
#[test]
#[ignore = "benchmark: run --release --ignored --nocapture"]
fn what_a_backlog_costs_the_next_holder() {
    const LIVE: usize = 4000;
    let _one = one();
    let mut w = World::new();
    let keys = keys(LIVE + 4096);
    let (live, buffers) = keys.split_at(LIVE);
    for &key in live {
        w.title.texture_created(key, info(Kind::Color));
        w.title.realize(key);
    }
    for (what, each) in [("copies", 4096), ("buffers made and released", 2048)] {
        for mirrored in [false, true] {
            let (mut queue, drew) = (Queue::new(), Mutex::default());
            let mut list = List::default();
            let queued = Instant::now();
            for n in 0..each {
                if mirrored {
                    queue.mirror([live[n % LIVE]]);
                }
                if what == "copies" {
                    let copy = TextureCopy::Region {
                        src: (live[n % LIVE], at_zero()),
                        dst: (live[(n + 1) % LIVE], at_zero()),
                        size: [8, 8, 1],
                    };
                    list.push_late(record(
                        |work| queue.work(work),
                        &drew,
                        retire_cmds,
                        copy.writes(),
                        move |t, list| copy.record(t, list, |_, _| ()) == Copied::Recorded,
                    ));
                } else {
                    let key = buffers[n];
                    queue.work(Box::new(move |t| {
                        t.host.register_buffer(key, 0x50_0000, 64)
                    }));
                    let free = Arc::default();
                    let object = Object { key, free };
                    queue.work(Box::new(move |t| release_buffer(t, object)));
                }
            }
            let (queued, began) = (queued.elapsed(), Instant::now());
            work_off(&mut w.title, queue);
            let worked = began.elapsed();
            let began = Instant::now();
            drop(drew.lock().unwrap().take(&w.title));
            println!(
                "{each} {what}{}: queued in {:.3} ms, worked off in {:.3} ms, marks taken in {:.3} ms",
                if mirrored {
                    " with mirrors between"
                } else {
                    ""
                },
                queued.as_secs_f64() * 1e3,
                worked.as_secs_f64() * 1e3,
                began.elapsed().as_secs_f64() * 1e3,
            );
            reset(&mut list);
            drain();
        }
    }
}

/// A list is reset, or let go with its object, before anybody made the copies called into it, and
/// their textures go right after: the copies are made with textures that still exist and dropped
/// by the lock's holder, the marks go with the texture or are taken once, and the texture made at
/// the address next is not taken for the GPU's.
#[test]
fn a_list_that_goes_before_its_copies_are_made_leaves_nothing_behind() {
    let _one = one();
    let mut w = World::new();
    let all = keys(3);
    let mut rng = Rng(0x0dd_ba11);
    for round in 0..500 {
        let mut kept = Vec::new();
        for &key in &all {
            w.title.texture_created(key, info(Kind::Sampled));
            kept.push(Rc::downgrade(&w.title.texture_of(key).unwrap()));
        }
        let (mut queue, drew) = (Queue::new(), Mutex::default());
        let mut lists: [List; 2] = Default::default();
        for n in 0..1 + rng.below(6) {
            let copy = copy(&mut rng, &all, n)();
            let place = record(
                |work| queue.work(work),
                &drew,
                retire_cmds,
                copy.writes(),
                move |t, list| copy.record(t, list, |_, _| ()) == Copied::Recorded,
            );
            lists[n % 2].push_late(place);
        }
        reset(&mut lists[0]);
        // The marks of the first submission, which has neither list, or of none.
        if rng.below(2) == 0 {
            let marks = std::mem::take(&mut *drew.lock().unwrap());
            queue.work(Box::new(move |t| marks.apply(t)));
        }
        let first = rng.below(3);
        drew.lock().unwrap().remove(all[first]);
        work_off(&mut w.title, queue);
        release_texture(&mut w.title, all[first]);
        w.title.texture_created(all[first], info(Kind::Sampled));
        let marks = drew.lock().unwrap().take(&w.title);
        assert!(!marks.contains(&all[first]), "round {round}");
        assert!(drew.lock().unwrap().is_empty());
        marks.into_iter().for_each(|key| w.title.gpu_written(key));
        assert!(!w.title.written_by_gpu(all[first]), "round {round}");
        // The other list goes off the lock, its commands made.
        reset(&mut lists[1]);
        for &key in &all {
            release_texture(&mut w.title, key);
        }
        drain();
        assert!(kept.iter().all(|t| t.strong_count() == 0), "round {round}");
    }
}

fn at_zero() -> Start {
    Start {
        mip: 0,
        slice: 0,
        origin: [0; 3],
    }
}
