use super::*;
use crate::native::list::{ComputePso, NativeList, Records};
use crate::native::memory::{PoolInfo, PoolObserver};
use crate::native::textures::bake::{FastMode, SCAN_FAST_HERE};
use crate::native::vertex_tests::Capture;
use baremetal_backend::resources::{HeapKind, TextureDesc, Topology};

const LIGHT: u64 = 0x0011_2233_4455_6677;
const PUT: u64 = 0x8899_aabb_ccdd_eeff;
const OTHER: u64 = 0x0123_4567_89ab_cdef;

/// The host's side of a title's frame, with [`CONTROL`] to itself (one test runs at a time).
struct Frame {
    host: NativeHost<Capture>,
    list: NativeList<Capture>,
    pso: Rc<ComputePso<Capture>>,
    /// Commands left out.
    left: usize,
}

impl Drop for Frame {
    fn drop(&mut self) {
        CONTROL.offer(None);
        CONTROL.presented(0);
    }
}

impl Frame {
    fn new(plan: &str) -> Frame {
        let host = NativeHost::new(Capture::default());
        CONTROL.offer(Some(Plan::parse(plan).unwrap()));
        host.own_presented();
        let pso = Rc::new(ComputePso { pso: (), threads: [8, 8, 1], binding: None });
        Frame { host, list: NativeList::default(), pso, left: 0 }
    }

    /// What `recording::record` leaves in a list with the title's lock held.
    fn mark(&mut self, id: u64, compute: bool) -> bool {
        self.mark_all(&[id], compute)
    }

    fn mark_all(&mut self, ids: &[u64], compute: bool) -> bool {
        let Some((plan, phase)) = CONTROL.plan() else { return false };
        let target = |_| self.list.current_targets().color.first().map(|t| (t.format, Some([t.width, t.height])));
        let (programs, left) = asked(plan, phase, ids, target);
        let root = if compute { self.list.compute_args() } else { self.list.graphics_args().0 }.to_vec();
        let targets = self.list.current_targets().clone();
        self.list.cmds.push(Cmd::Own(Rc::new(Mark { plan, programs, left, run: phase == Phase::Run, root, targets, taken: RefCell::default() })));
        self.left += usize::from(left);
        left
    }

    fn dispatch(&mut self, id: u64) {
        if !self.mark(id, true) {
            let pso = self.pso.clone();
            self.list.set_compute_pipeline(&pso);
            self.list.dispatch(1, 1, 1).unwrap();
        }
    }

    fn draw(&mut self, id: u64) {
        self.draw_all(&[id]);
    }

    /// A draw of a pipeline of these programs; whether it was left out.
    fn draw_all(&mut self, ids: &[u64]) -> bool {
        let left = self.mark_all(ids, false);
        if !left {
            self.list.set_graphics_pipeline(&Rc::new(0), Topology::Triangles);
            self.list.draw_instanced(3, 1, 0, 0).unwrap();
        }
        left
    }

    fn submit(&mut self) -> Vec<(&'static str, usize)> {
        self.host.backend.passes.borrow_mut().clear();
        self.host.execute(&(), &[&self.list], &[], &[]).unwrap();
        self.list.cmds.clear();
        self.host.backend.passes.borrow().clone()
    }

    fn present(&mut self) {
        self.host.own_presented();
    }
}

fn target(format: Format) -> Rc<TextureDesc> {
    Rc::new(TextureDesc::d2(format, 64, 32))
}

/// A pass that stands before the title's one, whose own work goes.
const INSTEAD: &str = "source s\nleave 0011223344556677\npass light\ndraw f\nbefore 0011223344556677
target 0 0011223344556677 o0\n";

#[test]
fn a_program_is_found_by_any_stage_and_left_out_only_while_the_plan_runs() {
    let plan = Plan::parse("leave 0011223344556677 into Rgba8Unorm 64x32\nleave 8899aabbccddeeff").unwrap();
    let into = |format| move |_| Some((format, Some([64, 32])));
    let light = |phase, format| asked(&plan, phase, &[OTHER, LIGHT], into(format));
    assert_eq!(light(Phase::Run, Format::Rgba8Unorm), (Named::default(), true), "its second stage");
    assert_eq!(light(Phase::Run, Format::R8Unorm), Default::default(), "another target");
    assert_eq!(light(Phase::Watch, Format::Rgba8Unorm), Default::default(), "ours has not been found good");
    assert_eq!(asked(&plan, Phase::Run, &[PUT], |_| None), (Named::default(), true));
    assert_eq!(asked(&plan, Phase::Run, &[OTHER], |_| None), Default::default());
    assert_eq!(asked(&plan, Phase::Run, &[], |_| None), Default::default());
}

/// The title's frame is whole until ours was put together once; then ours stands in its place, and a
/// frame without it brings the title's back.
#[test]
fn a_pass_takes_the_place_of_the_titles_once_it_was_found_good() {
    let mut f = Frame::new(INSTEAD);
    let lit = target(Format::Rg11b10Float);
    let frame = |f: &mut Frame| {
        f.list.set_render_targets(std::slice::from_ref(&lit), None);
        f.draw(OTHER);
        f.draw(LIGHT);
        f.draw(OTHER);
        let passes = f.submit();
        f.present();
        passes
    };
    assert_eq!(frame(&mut f), [("render", 3)], "watching: all of the title's, in the pass it was");
    assert_eq!(f.left, 0);
    assert_eq!(frame(&mut f), [("render", 1), ("own", 0), ("render", 1)]);
    assert_eq!(f.left, 1);
    assert_eq!(f.host.backend.own.borrow()[0], ("light".into(), vec![], vec![Some(Format::Rg11b10Float)]));

    // Its target is gone, for which nothing stands in: the title has its work back in the next frame.
    f.list.set_render_targets(&[], None);
    f.mark(LIGHT, false);
    assert_eq!(f.submit(), []);
    f.present();
    assert_eq!(CONTROL.phase(), Phase::Watch);
    for _ in 0..8 {
        assert_eq!(frame(&mut f), [("render", 3)]);
    }
    assert_eq!(frame(&mut f).len(), 3, "and ours comes again");
    f.host.backend.own_refused.set(true);
    assert_eq!(frame(&mut f), [("render", 2)], "a pass the backend cannot run is not given to it");
}

/// Counted in the order the queue runs them; a command whose mark was left twice counts once.
#[test]
fn a_pass_stands_before_or_after_the_nth_command() {
    let mut f = Frame::new(
        "source s\npass a\nkernel k\nafter 0011223344556677 2\ntexture 0 write 0011223344556677 o0
pass b\nkernel k\nbefore 0011223344556677 2\ntexture 0 write 0011223344556677 o0",
    );
    f.list.set_render_targets(&[target(Format::R32Float)], None);
    let frame = |f: &mut Frame| {
        for _ in 0..3 {
            f.dispatch(LIGHT);
        }
        f.dispatch(OTHER);
        let passes = f.submit();
        f.present();
        passes
    };
    assert_eq!(frame(&mut f), [("compute", 4)]);
    let expected = [("compute", 1), ("own", 1), ("compute", 1), ("own", 0), ("compute", 2)];
    assert_eq!(frame(&mut f), expected);
    f.mark(LIGHT, true);
    assert_eq!(frame(&mut f), expected, "the first was recorded again");
    // The anchor is the last command of its list; the next frame's list counts from the start.
    f.dispatch(LIGHT);
    f.dispatch(LIGHT);
    assert_eq!(f.submit(), [("compute", 1), ("own", 1), ("compute", 1), ("own", 0)]);
    f.present();
    // A barrier behind the anchor comes behind our pass too.
    f.dispatch(LIGHT);
    f.dispatch(LIGHT);
    f.list.barrier();
    f.dispatch(OTHER);
    assert_eq!(f.submit(), expected[..4].iter().copied().chain([("compute", 1)]).collect::<Vec<_>>());
}

/// Textures by table and by target, constants by address, by root constants and by table, and what a
/// pass writes counts as written by the GPU.
#[test]
fn a_pass_takes_what_the_title_has_bound() {
    let mut f = Frame::new(
        "source s\nleave 0011223344556677 8899aabbccddeeff\nimage mine R16Float 8x8\npass light\nkernel k
before 8899aabbccddeeff\ntexture 0 read 0011223344556677 r1.2\ntexture 1 write 8899aabbccddeeff r0.1\ntexture 2 read image mine
texture 3 read 0011223344556677 o0\nbuffer 1 0011223344556677 r3+0x10 32\nbuffer 2 0011223344556677 r1.0+4
number 0 0.5\nwords 1 2 0011223344556677 r2+4\nwords 3 1 8899aabbccddeeff r4+8\nwords 4 1 0011223344556677 r1.0+12\nframe 5",
    );
    // Title memory at its own address: what the host looks up in a pool, the CPU reads there.
    let mut mem = vec![0u32; 0x1000].into_boxed_slice();
    mem[..8].copy_from_slice(&[1, 2, 3, 4, 100, 101, 102, 103]);
    let base = mem.as_ptr() as usize;
    let pool = PoolInfo { id: 1, base, len: 0x4000, memory_entry: None };
    f.host.memory().mapped(base, pool.len, &pool, 0);
    let (constants, row) = (base as u64, base as u64 + 16);
    let mut slots = [[0u32; 8]; 4];
    let start = slots.as_mut_ptr() as u64;
    let heap = f.host.heap(HeapKind::Resource, start, 4).unwrap();
    let texture = |format| {
        let t = f.host.texture(&TextureDesc::d2(format, 64, 32)).unwrap();
        let key = Rc::as_ptr(&t) as usize;
        f.host.register_texture(key, &t);
        (key, t)
    };
    let (read, written) = (texture(Format::Rgba8Unorm), texture(Format::Rg11b10Float));
    let view = |dxgi: u32, uav: bool| {
        let mut d = [0u32; 10];
        d[..2].copy_from_slice(&[dxgi, 4]);
        if !uav {
            (d[2], d[4]) = (5768, 1);
        }
        d
    };
    crate::descriptor::create_srv(std::ptr::null_mut(), read.0 as _, &view(28, false), start + 2 * 32);
    crate::descriptor::create_uav(std::ptr::null_mut(), written.0 as _, std::ptr::null_mut(), &view(26, true), start + 3 * 32);
    let cbv = |at: u64, size: u32| {
        crate::descriptor::create_cbv(std::ptr::null_mut(), &[at as u32, (at >> 32) as u32, size, 0], start);
    };
    cbv(row, 12);

    let lit = target(Format::R8Unorm);
    let frame = |f: &mut Frame| {
        f.list.set_render_targets(std::slice::from_ref(&lit), None);
        f.list.set_compute_root_constants(0, &[0]);
        f.list.set_compute_root_table(1, &heap, 0);
        f.list.set_compute_root_view(2, constants);
        f.list.set_compute_root_view(3, base as u64 + 0x100);
        f.dispatch(LIGHT);
        f.list.set_compute_root_table(0, &heap, 2);
        f.list.set_compute_root_constants(4, &[7, 8, 9]);
        f.dispatch(PUT);
        let named = f.host.resources_named(std::iter::once(&f.list));
        assert!(named.contains(&read.0) && named.contains(&written.0), "made before the submission");
        for in_place in [false, true] {
            SCAN_FAST_HERE.set(in_place.then_some(FastMode::On));
            heap.records.set(if in_place { Records::Owned } else { Records::Title(None) });
            let ran = f.host.named_by_work(std::iter::once(&f.list));
            assert!(ran.contains(&read.0) && ran.contains(&written.0), "and given the epoch of the work that ran");
        }
        SCAN_FAST_HERE.set(None);
        heap.records.set(Records::Title(None));
        let passes = f.submit();
        f.present();
        passes
    };
    assert_eq!(frame(&mut f), [("compute", 2)]);
    assert_eq!(CONTROL.phase(), Phase::Watch, "the buffer view of r1.0 is too short for the word asked for");
    cbv(row, 16);
    f.host.take_gpu_written();
    assert_eq!(frame(&mut f), [("compute", 2)]);
    assert_eq!(CONTROL.phase(), Phase::Run);
    f.host.take_gpu_written();
    assert_eq!(frame(&mut f), [("own", 0)], "the title's two are gone");
    assert_eq!(f.host.take_gpu_written(), [written.0], "the title's memory is not put over it");
    let (_, words, formats) = f.host.backend.own.borrow()[0].clone();
    assert_eq!(words, [0.5f32.to_bits(), 2, 3, 9, 103, 3], "the last is the frame's number");
    let expected = [Some(Format::Rgba8Unorm), Some(Format::Rg11b10Float), None, Some(Format::R8Unorm)];
    assert_eq!(formats, expected, "one of ours is the backend's to make");
    crate::descriptor::forget(read.0);
    crate::descriptor::forget(written.0);
}

/// A texture the title binds only at times does not hold the pass up while its constants say that it is not
/// used. Where they say that it is, a pass without it would write nothing there and nobody would hear of it.
#[test]
fn a_texture_may_be_missing_only_while_the_constants_say_so() {
    let runs = |used: u32, word: &str| {
        let mut f = Frame::new(&format!(
            "source s\nleave 0011223344556677\npass p\nkernel k\nbefore 0011223344556677
texture 0 write 0011223344556677 o0\ntexture 1 write 0011223344556677 o1 {word}\ninteger 4 {used}"
        ));
        let [lit, more] = [Format::Rg11b10Float, Format::R8Unorm].map(target);
        let mut frame = |targets: &[Rc<TextureDesc>]| {
            f.list.set_render_targets(targets, None);
            f.dispatch(LIGHT);
            let passes = f.submit();
            f.present();
            passes == [("own", 0)]
        };
        let alone = std::slice::from_ref(&lit);
        let ran = [frame(alone), frame(alone), frame(&[lit.clone(), more])];
        let seen: Vec<_> = f.host.backend.own.borrow().iter().map(|o| o.2.clone()).collect();
        (ran, seen)
    };
    let (lit, more) = (Some(Format::Rg11b10Float), Some(Format::R8Unorm));
    let without = || ([false, true, true], vec![vec![lit, None], vec![lit, more]]);
    assert_eq!(runs(0, "if 4"), without());
    assert_eq!(runs(7, "unless 4"), without());
    for (used, word) in [(7, "if 4"), (0, "unless 4"), (0, "")] {
        assert_eq!(runs(used, word), ([false; 3], vec![]), "{used} {word}");
    }
}

/// Every command of a program that is left out needs ours in its place: a frame that has two of them, or two
/// frames with one present between them, would else show what the picture held before.
#[test]
fn a_pass_for_each_command_stands_in_for_every_one_left_out() {
    for (word, ours) in [("", 1), (" each", 2)] {
        let mut f = Frame::new(&INSTEAD.replace("before 0011223344556677", &format!("before 0011223344556677{word}")));
        let lit = target(Format::Rg11b10Float);
        let mut frame = || {
            f.list.set_render_targets(std::slice::from_ref(&lit), None);
            f.draw(LIGHT);
            f.draw(LIGHT);
            let passes = f.submit();
            f.present();
            passes
        };
        assert_eq!(frame(), [("render", 2)], "watching");
        assert_eq!(frame(), vec![("own", 0); ours]);
        assert_eq!(f.left, 2);
    }
}

/// The smoothing's planes are kept behind a dispatch that is left out, on the path that was asked.
#[test]
fn the_planes_follow_a_dispatch_that_is_left_out() {
    use crate::native::skips::Kind;
    for kind in [Kind::Dispatch, Kind::IndirectDispatch] {
        assert_eq!([true, false].map(|fast| behind(kind, fast)), [Behind::ListLocal, Behind::Locked]);
    }
    assert_eq!([true, false].map(|fast| behind(Kind::Draw, fast)), [Behind::Nothing; 2]);
}

/// The sun maps are gone while frames without the title's light are recorded already: ours goes on with
/// the last ones, as long as the title has that texture, and is a picture without light in none of them.
#[test]
fn what_a_pass_had_last_stands_in_until_the_title_has_its_work_back() {
    let mut f = Frame::new(
        "source s\nleave 0011223344556677\npass light\nkernel k\nbefore 0011223344556677
texture 0 write 0011223344556677 o0\ntexture 1 read 8899aabbccddeeff r0.0\nwords 0 1 8899aabbccddeeff r1",
    );
    let mut slots = [[0u32; 8]; 2];
    let start = slots.as_mut_ptr() as u64;
    let heap = f.host.heap(HeapKind::Resource, start, 2).unwrap();
    let [maps, other] = [Format::Rgba8Unorm, Format::R8Unorm].map(|format| {
        let t = f.host.texture(&TextureDesc::d2(format, 64, 32)).unwrap();
        let key = Rc::as_ptr(&t) as usize;
        f.host.register_texture(key, &t);
        (key, t)
    });
    for (n, (key, dxgi)) in [(maps.0, 28), (other.0, 61)].into_iter().enumerate() {
        let srv = [dxgi, 4, 5768, 0, 1, 0, 0, 0, 0, 0];
        crate::descriptor::create_srv(std::ptr::null_mut(), key as _, &srv, start + n as u64 * 32);
    }
    let lit = target(Format::Rg11b10Float);
    // What a frame shows the pass: the sun maps, another texture in their place, or nothing.
    let record = |f: &mut Frame, entry: Option<usize>| {
        f.list.set_render_targets(std::slice::from_ref(&lit), None);
        if let Some(entry) = entry {
            f.list.set_compute_root_table(0, &heap, entry);
            f.list.set_compute_root_constants(1, &[7]);
            f.dispatch(PUT);
        }
        f.dispatch(LIGHT);
        std::mem::take(&mut f.list)
    };
    let run = |f: &mut Frame, list| {
        f.list = list;
        let ours = f.submit().iter().any(|p| p.0 == "own");
        f.present();
        ours
    };
    let until_ours = |f: &mut Frame| {
        let frames = (0..600).take_while(|_| {
            let list = record(f, Some(0));
            !run(f, list)
        });
        frames.count()
    };
    assert_eq!(until_ours(&mut f), 1);
    // Four frames were recorded before the first of them is submitted; the maps were gone from one on.
    let ahead: Vec<_> = (0..4).map(|_| record(&mut f, None)).collect();
    f.host.backend.own.borrow_mut().clear();
    for list in ahead {
        assert!(run(&mut f, list), "no light at all");
    }
    let seen = f.host.backend.own.borrow().clone();
    assert!(seen.iter().all(|o| o.1 == [7] && o.2[1] == Some(Format::Rgba8Unorm)), "{seen:?}");
    assert_eq!(CONTROL.phase(), Phase::Watch);
    let (left, list) = (f.left, record(&mut f, None));
    assert_eq!(f.left, left, "the title's light is in what is recorded next");
    assert!(!run(&mut f, list));

    // Something the function cannot take is bound in their place.
    f.host.backend.own_refused_format.set(Some(Format::R8Unorm));
    assert_eq!(until_ours(&mut f), 8);
    let list = record(&mut f, Some(1));
    assert!(run(&mut f, list), "no light at all");
    assert_eq!(CONTROL.phase(), Phase::Watch);

    // Not for ever, and not a texture the title has given back.
    assert_eq!(until_ours(&mut f), 16);
    let ahead: Vec<_> = (0..12).map(|_| record(&mut f, None)).collect();
    let ours: Vec<_> = ahead.into_iter().map(|list| run(&mut f, list)).collect();
    assert_eq!(ours.iter().filter(|&&ours| ours).count(), 9, "{ours:?}");
    assert_eq!(until_ours(&mut f), 32);
    let [first, second, third] = [(); 3].map(|()| record(&mut f, None));
    assert!(run(&mut f, first) && run(&mut f, second));
    f.host.register_texture(maps.0, &other.1);
    assert!(!run(&mut f, third), "another texture lives at its key");
    crate::descriptor::forget(maps.0);
    crate::descriptor::forget(other.0);
}

/// Other numbers in the file count from the next frame, without one of the title's own between.
#[test]
fn numbers_change_while_the_pass_runs() {
    let with = |n: u32| format!("{INSTEAD}integer 0 {n}\n");
    let mut f = Frame::new(&with(1));
    let lit = target(Format::Rg11b10Float);
    let mut seen = Vec::new();
    for frame in 0..6 {
        if frame == 3 {
            CONTROL.offer(Some(Plan::parse(&with(2)).unwrap()));
        }
        f.list.set_render_targets(std::slice::from_ref(&lit), None);
        f.draw(LIGHT);
        seen.push(f.submit());
        f.present();
    }
    assert_eq!(seen[1..], vec![vec![("own", 0)]; 5]);
    let words: Vec<u32> = f.host.backend.own.borrow().iter().map(|o| o.1[0]).collect();
    assert_eq!(words, [1, 1, 1, 2, 2]);
}

/// Programs that stand for one another are counted together, and the last one's bindings are taken.
#[test]
fn whichever_of_several_programs_runs_is_taken() {
    let mut f = Frame::new(
        "source s\npass p\nkernel k\nafter 0011223344556677|8899aabbccddeeff 2
texture 0 write 0011223344556677|8899aabbccddeeff o0",
    );
    let targets = [Format::R32Float, Format::R8Unorm].map(target);
    let mut frame = |order: [u64; 3]| {
        for (id, lit) in order.into_iter().zip([0, 1, 0]) {
            f.list.set_render_targets(std::slice::from_ref(&targets[lit]), None);
            f.dispatch(id);
        }
        let passes = f.submit();
        f.present();
        passes
    };
    frame([LIGHT, LIGHT, OTHER]);
    let expected = [("compute", 2), ("own", 0), ("compute", 1)];
    assert_eq!(frame([PUT, LIGHT, PUT]), expected);
    assert_eq!(frame([LIGHT, PUT, OTHER]), expected);
    let taken: Vec<_> = f.host.backend.own.borrow().iter().map(|o| o.2[0]).collect();
    assert_eq!(taken, [Some(Format::R8Unorm); 2]);
}

/// A depth texture whose newer contents are in its writable twin is brought up to date before a pass
/// of ours reads it, as before a command of the title's.
#[test]
fn a_depth_texture_is_brought_in_step_for_a_pass() {
    let mut f = Frame::new("source s\npass p\nkernel k\nbefore 0011223344556677\ntexture 0 read 0011223344556677 depth
texture 1 write 0011223344556677 o0");
    let lit = target(Format::R32Float);
    let desc = TextureDesc::d2(Format::D32Float, 64, 32);
    let depth = f.host.texture(&desc).unwrap();
    f.host.register_texture(0x123400, &depth);
    f.host.register_depth(0x123400, &depth, &desc);
    f.host.written_twin_for_test(0x123400, &depth);
    let mut frame = || {
        f.list.set_render_targets(std::slice::from_ref(&lit), Some(&depth));
        f.dispatch(LIGHT);
        let passes = f.submit();
        f.present();
        passes
    };
    assert_eq!(frame(), [("compute", 1)], "watching");
    assert_eq!(frame(), [("blit", 1), ("own", 0), ("compute", 1)]);
    assert_eq!(frame(), [("own", 0), ("compute", 1)], "both sides are the same now");
}

/// A plan may leave a pipeline out by its vertex program and stand at its pixel program, or name both
/// at one place: the command counts for each, and once for a pass.
#[test]
fn every_program_of_a_pipeline_counts() {
    let mut f = Frame::new(
        "source s\nleave 0011223344556677\npass p\nkernel k\nbefore 8899aabbccddeeff
texture 0 write 8899aabbccddeeff o0\npass q\nkernel k\nbefore 0011223344556677|8899aabbccddeeff 2
texture 0 write 0011223344556677 o0",
    );
    f.list.set_render_targets(&[target(Format::R32Float)], None);
    let mut frame = || {
        let left: Vec<bool> = (0..2).map(|_| f.draw_all(&[LIGHT, PUT])).collect();
        let passes = f.submit();
        f.present();
        (left, passes)
    };
    assert_eq!(frame().0, [false; 2]);
    assert_eq!(frame(), (vec![true; 2], vec![("own", 0), ("own", 1)]));
}

/// A target a kernel of ours writes is the GPU's from then on, like one a draw of ours goes into.
#[test]
fn a_kernel_that_writes_a_target_counts_as_a_draw_into_it() {
    let writes = |line: &str| {
        let text = format!("source s\npass p\nkernel k\nbefore 0011223344556677\n{line}\ntexture 1 write 8899aabbccddeeff r0.0");
        let plan = Plan::parse(&text).unwrap();
        writes_targets(&plan, Named::of(plan.find(LIGHT).into_iter()))
    };
    assert!(writes("texture 0 write 0011223344556677 o0"));
    assert!(!writes("texture 0 read 0011223344556677 o0"));
    assert!(!writes("texture 0 write 0011223344556677 r0.1"));
}
