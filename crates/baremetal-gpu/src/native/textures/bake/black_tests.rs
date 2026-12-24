//! The trace of black surfaces (`black.rs`): each way a material's texture can only be black here has its
//! line, and a black surface with nothing wrong here is said to be the title's.

use super::super::cloth::tests::{Draw, MASK, NAME};
use super::super::words::tests::{MASK_AT, cover, draw, person};
use super::super::FastMode;
use super::*;
use crate::native::host::mirror_tests::Recording;
use baremetal_backend::resources::DrawCall;

fn spec_for(us: u64) -> Spec {
    Spec { budget: Duration::from_micros(us), names: Some("no-such-file.txt".to_owned()) }
}

/// The trace over a run of pictures 100 ms apart, each with one submission of the draws given.
struct Run {
    trace: Trace,
    start: Instant,
    picture: u64,
    spec: Spec,
}

impl Run {
    fn new() -> Self {
        // One thread may run many tests.
        pixels(|p| *p = Pixels::default());
        // A test's processor may stand still for a while: no budget to speak of.
        Self { trace: Trace::default(), start: Instant::now(), picture: 0, spec: spec_for(10_000_000) }
    }

    fn look(&mut self, d: &Draw, lists: &[Vec<Rc<NativeList<Recording>>>]) -> Vec<String> {
        self.picture += 1;
        let at = self.start + Duration::from_millis(100 * self.picture);
        d.s.t.black_lines(&self.spec, &mut self.trace, lists, (self.picture, at))
    }

    /// The lines of `n` pictures.
    fn pictures(&mut self, d: &Draw, n: u32) -> Vec<String> {
        let lists = material(d);
        (0..n).flat_map(|_| self.look(d, &lists)).collect()
    }
}

/// The draw as one of the title's main pass.
fn material(d: &Draw) -> Vec<Vec<Rc<NativeList<Recording>>>> {
    let mut lists = d.lists(NAME, DrawCall::Mesh { groups: [1, 1, 1] });
    let list = Rc::get_mut(&mut lists[0][0]).unwrap();
    let Cmd::Draw { targets, .. } = &mut list.cmds[0] else { panic!("a draw") };
    targets.color = vec![Rc::new(1); COLOURS];
    lists
}

fn with<'a>(lines: &'a [String], what: &str) -> Vec<&'a String> {
    lines.iter().filter(|l| l.contains(what)).collect()
}

#[test]
fn an_emptied_texture_has_a_line_and_one_when_it_is_back() {
    let ((mut d, mask), mut run) = (person(), Run::new());
    let lines = run.pictures(&d, 5);
    assert_eq!(lines.len(), 1, "it is on, and nothing is wrong: {lines:?}");
    super::super::words::HERE.set(Some(false));
    cover(&mut d, MASK, mask, MASK_AT);
    let lines = run.pictures(&d, 20);
    assert_eq!(lines.len(), 1, "{lines:?}");
    let line = &lines[0];
    assert!(line.starts_with("black: reason=emptied_as_covered entry=3 from=Word key="), "{line}");
    assert!(line.contains(&format!("address={:#x} 32x32 format=28 ", d.s.address(MASK_AT))), "{line}");
    assert!(line.contains(" covered=yes last_right=5 program=\"mesh 33298f350b29352f pixel ?\" surface=Unknown name=? since picture 6"), "{line}");
    super::super::words::HERE.set(Some(true));
    draw(&mut d, FastMode::On);
    super::super::words::HERE.set(None);
    let lines = run.pictures(&d, 5);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].starts_with("black: ended reason=emptied_as_covered after 20 pictures (6..26, 2.00 s): "), "{}", lines[0]);
    assert!(lines[0].contains("made again and filled"), "{}", lines[0]);
}

/// What each state is called.
#[test]
fn every_state_has_its_reason() {
    let reason = |change: &dyn Fn(&mut Draw, usize)| {
        let ((mut d, mask), mut run) = (person(), Run::new());
        run.pictures(&d, 2);
        change(&mut d, mask);
        run.trace.reads = 0;
        // Past the second for which a texture that nothing says changed is taken for as it was.
        run.picture += 20;
        run.pictures(&d, 1);
        run.trace.spots[&(d.s.heap.start, MASK)].now.why
    };
    assert_eq!(reason(&|_, _| {}), None);
    assert_eq!(reason(&|d, mask| d.s.t.host.evict_texture(mask)), Some(Why::GivenUp));
    assert_eq!(reason(&|d, mask| d.s.t.textures.get_mut(&mask).unwrap().uploads = 0), Some(Why::Unfilled));
    assert_eq!(reason(&|d, _| { d.s.heap.shows(MASK, Some(d.s.keys[0])); }), Some(Why::Other));
    assert_eq!(reason(&|d, _| { d.s.heap.shows(MASK, None); }), Some(Why::NotShown));
    // The host's texels are zeros while memory holds some: the picture was lost here.
    let zero = |d: &Draw| {
        let shown = d.s.shown(MASK);
        d.s.t.host.backend.texels.borrow_mut().values_mut().for_each(|t| if t[0] == 0x11 { t.fill(0) });
        assert_ne!(shown, 0);
    };
    assert_eq!(reason(&|d, _| zero(d)), Some(Why::Lost));
    // Zeros in memory too: it is the title's black now, and was not before.
    assert_eq!(reason(&|d, _| {
        zero(d);
        d.s.memory[MASK_AT..MASK_AT + 0x1000].fill(0);
    }), Some(Why::WentDark));
    assert_eq!(reason(&|d, mask| {
        d.s.t.textures.get_mut(&mask).unwrap().blank = true;
    }), Some(Why::Behind));
}

/// A mask of nothing is black in the title's memory as well: no line, but a number in the count.
#[test]
fn the_titles_own_zeros_are_counted_and_have_no_line() {
    let ((mut d, _), mut run) = (person(), Run::new());
    d.s.memory[MASK_AT..MASK_AT + 0x1000].fill(0);
    d.s.t.host.backend.texels.borrow_mut().values_mut().for_each(|t| t.fill(0));
    d.s.memory[0x3000..0x4000].fill(0);
    let lines = run.pictures(&d, 110);
    assert_eq!(lines.len(), 3, "{lines:?}");
    assert!(lines[1].contains("; wrong by this host (textures/pictures of them): none; as the title has it: zeros_as_the_title="), "{}", lines[1]);
    assert!(lines[2].starts_with("black: nothing was wrong with this host's textures in these 10 s (1 of 1 material draws and "), "{}", lines[2]);
}

/// The count every ten seconds names what was wrong, and does not say that nothing was.
#[test]
fn the_count_has_the_reasons() {
    let ((d, mask), mut run) = (person(), Run::new());
    run.pictures(&d, 5);
    d.s.t.host.cover_texture(mask);
    let lines = run.pictures(&d, 100);
    let count = with(&lines, "material draws and");
    assert_eq!(count.len(), 1, "{lines:?}");
    assert!(count[0].contains(" emptied_as_covered=1/"), "{}", count[0]);
    assert!(with(&lines, "nothing was wrong").is_empty(), "{lines:?}");
}

/// The owner's mark: what was held back before it, and the draws of near things three times after it.
#[test]
fn a_mark_tells_what_was_before_and_what_is_drawn() {
    let ((d, mask), mut run) = (person(), Run::new());
    run.pictures(&d, 5);
    // Wrong for one picture: no line of its own.
    d.s.heap.shows(MASK, None);
    run.pictures(&d, 1);
    d.s.heap.shows(MASK, Some(mask));
    assert!(run.pictures(&d, 5).is_empty());
    // As if near: the textures of the fixture are small.
    let list = material(&d);
    run.trace.numbers.clear();
    run.trace.names = Some(read_names("aa PS_PedSkin"));
    let Cmd::Draw { binding: Some(b), .. } = &list[0][0].cmds[0] else { panic!("a draw") };
    pixels(|p| p.made(Rc::as_ptr(b) as usize, Some("aa")));
    run.trace.marks = run.trace.marks.wrapping_sub(1);
    let lines: Vec<String> = (0..40).flat_map(|_| run.look(&d, &list)).collect();
    assert!(lines[0].starts_with("black: the owner's mark in picture 12: 0 textures wrong now, 1 events of the last 15 s"), "{}", lines[0]);
    assert_eq!(with(&lines, "(before the mark)").len(), 1, "{lines:?}");
    assert!(with(&lines, "(before the mark)")[0].contains("reason=entry_empty after 1 pictures"), "{lines:?}");
    assert_eq!(with(&lines, "of the draws of people and near things").len(), 3, "{lines:?}");
    let draws = with(&lines, "black: draw program=\"mesh 33298f350b29352f pixel aa\" surface=Person name=PS_PedSkin not_followed=0 | ");
    assert_eq!(draws.len(), 3);
    assert!(draws[0].contains(" | Word entry=3 right 32x32 f28 dropped=0 key="), "{}", draws[0]);
    assert!(draws[0].contains(" | constants:") && draws[0].contains(" root4=[0, 120]") && draws[0].contains(" table1+1=[3b800000, ff0907, "), "{}", draws[0]);
    // A mark with nothing wrong before it says so.
    run.trace.marks = run.trace.marks.wrapping_sub(1);
    let lines = run.pictures(&d, 1);
    assert!(lines[1].starts_with("black: nothing was wrong with this host's textures before the mark"), "{lines:?}");
}

/// With no time left the draws go unread, and the next picture goes on where this one stopped.
#[test]
fn the_time_of_a_picture_is_bounded_and_the_next_goes_on() {
    let ((d, _), mut run) = (person(), Run::new());
    let one = material(&d);
    run.look(&d, &one);
    let lists: Vec<Vec<_>> = (0..8).map(|_| one[0].clone()).collect();
    run.look(&d, &lists);
    assert_eq!((run.trace.counts.draws, run.trace.counts.looked), (8, 8));
    run.spec.budget = Duration::ZERO;
    run.look(&d, &lists);
    assert_eq!((run.trace.counts.draws, run.trace.counts.looked, run.trace.rounds[1].stopped), (16, 8, Some(0)));
    run.trace.rounds[1].stopped = Some(5);
    run.spec.budget = Duration::from_secs(10);
    run.look(&d, &lists);
    assert_eq!((run.trace.counts.looked, run.trace.rounds[1].start), (8 + 3, 5));
    run.look(&d, &lists);
    assert_eq!((run.trace.counts.looked, run.trace.rounds[1].start), (8 + 3 + 8, 0));
}

/// A program of people's is what `pixel` is called in the names; the draw is of it.
fn of_people(run: &mut Run, lists: &[Vec<Rc<NativeList<Recording>>>]) {
    run.trace.names = Some(read_names("aa PS_PedSkin"));
    for l in lists.iter().flatten() {
        let Cmd::Draw { binding: Some(b), .. } = &l.cmds[0] else { panic!("a draw") };
        pixels(|p| p.made(Rc::as_ptr(b) as usize, Some("aa")));
    }
}

/// Many draws of things never keep people's from being looked at: each has its own round.
#[test]
fn people_are_looked_at_whatever_else_there_is() {
    let ((d, _), mut run) = (person(), Run::new());
    let (things, people) = (material(&d), material(&d));
    run.look(&d, &things);
    of_people(&mut run, &people);
    // The things come first, and there is no time left for them.
    let lists: Vec<Vec<_>> = (0..8).map(|_| things[0].clone()).chain([people[0].clone()]).collect();
    run.look(&d, &lists);
    run.trace.counts = Counts::default();
    // The same picture again, in which the things have used all that is theirs.
    run.trace.rounds.iter_mut().for_each(|r| *r = Round::default());
    run.trace.first = run.spec.budget / 2;
    run.trace.rounds[1].spent = run.spec.budget / 2;
    run.picture -= 1;
    run.look(&d, &lists);
    assert_eq!((run.trace.counts.draws, run.trace.counts.looked, run.trace.counts.people), (9, 1, 1));
}

/// A road is multiplied by a colour its mesh program reads: with that one emptied everything its pixels
/// sample is right, and it is black.
#[test]
fn what_the_mesh_stage_reads_counts() {
    let ((mut d, mask), mut run) = (person(), Run::new());
    let ps = d.b.ps.take().unwrap();
    d.b.texture_words = ps.texture_words.clone();
    d.b.ps_heap_access = None;
    run.pictures(&d, 5);
    d.s.t.host.cover_texture(mask);
    let lines = run.pictures(&d, 5);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].contains("reason=emptied_as_covered entry=3 from=MeshWord "), "{}", lines[0]);
}

/// What the chip writes (skin is composed there) is told when it goes dark, and counted when it was never anything
/// else; a target bound in a table is not looked at.
#[test]
fn what_the_chip_wrote_black_is_no_nothing_wrong() {
    for lit in [true, false] {
        let ((mut d, mask), mut run) = (person(), Run::new());
        d.s.t.gpu_written(mask);
        let dark = |d: &Draw| d.s.t.host.backend.texels.borrow_mut().values_mut().for_each(|t| if t[0] == 0x11 { t.fill(0) });
        if !lit {
            dark(&d);
        }
        let lines = run.pictures(&d, 20);
        assert_eq!(lines.len(), 1, "{lines:?}");
        dark(&d);
        let lines = run.pictures(&d, 110);
        let told = with(&lines, "reason=chip_written_went_dark entry=3 from=Word ");
        assert_eq!(told.len(), usize::from(lit), "{lines:?}");
        let count = with(&lines, "written on the chip: chip_written_");
        assert!(!count.is_empty(), "{lines:?}");
        let nothing = with(&lines, "nothing was wrong");
        assert_eq!(nothing.len(), usize::from(!lit), "{lines:?}");
        assert!(lit || nothing[0].contains(" 1 black textures written on the chip"), "{lines:?}");
    }
    let ((mut d, mask), mut run) = (person(), Run::new());
    d.s.t.gpu_written(mask);
    let t = d.s.t.tracked(mask).unwrap();
    let mut why = |from| d.s.t.contents(&d.s.heap, MASK, from, mask, t, None, &mut run.trace, run.start);
    d.s.t.host.backend.texels.borrow_mut().values_mut().for_each(|t| t.fill(0));
    assert_eq!((why(From::Table(0, 3)), why(From::Index(0))), (None, Some(Why::ChipZeros)));
}

/// A page of the ground or a skin is composed once and kept: what its draw read wrong is told at once.
#[test]
fn a_composing_draw_has_its_line_at_once() {
    let ((d, mask), mut run) = (person(), Run::new());
    let mut lists = material(&d);
    let Cmd::Draw { targets, .. } = &mut Rc::get_mut(&mut lists[0][0]).unwrap().cmds[0] else { panic!("a draw") };
    targets.color.truncate(1);
    run.look(&d, &lists);
    d.s.t.host.cover_texture(mask);
    let lines = run.look(&d, &lists);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].starts_with("black: read by a composing draw: reason=emptied_as_covered entry=3 "), "{}", lines[0]);
    assert!(run.look(&d, &lists).is_empty(), "once");
}

/// Where a round takes several pictures, a state that lasts is told at the second look.
#[test]
fn two_looks_are_enough_when_they_are_far_apart() {
    let ((d, mask), mut run) = (person(), Run::new());
    let lists = material(&d);
    run.look(&d, &lists);
    d.s.t.host.cover_texture(mask);
    run.picture += 9;
    assert!(run.look(&d, &lists).is_empty());
    run.picture += 9;
    assert_eq!(run.look(&d, &lists).len(), 1);
}

#[test]
fn no_more_than_a_few_lines_a_second() {
    let (mut t, at, mut out) = (Trace::default(), Instant::now(), Vec::new());
    (0..50).for_each(|n| t.say(false, format!("{n}"), at, &mut out));
    assert_eq!((out.len(), t.counts.left_out, t.lately.len()), (LINES as usize, 50 - u64::from(LINES), 50));
    t.say(true, "somebody's".to_owned(), at, &mut out);
    assert_eq!(out.last().unwrap(), "somebody's", "people's lines have room of their own");
    t.lately.pop_back();
    (0..1000).for_each(|_| t.keep(at, false, "short".to_owned()));
    assert_eq!(t.lately.len(), LATELY);
    t.say(false, "later".to_owned(), at + Duration::from_secs(1), &mut out);
    assert_eq!(out.last().unwrap(), "later");
    t.say(false, "last".to_owned(), at + Duration::from_secs(20), &mut out);
    assert_eq!(t.lately.len(), 1, "what is older than the time before a mark is forgotten");
}

#[test]
fn the_switch_gives_the_time_and_the_names() {
    for off in [None, Some(""), Some("0"), Some("off"), Some("yes")] {
        assert_eq!(spec_of(off), None, "{off:?}");
    }
    let of = |v| spec_of(Some(v)).unwrap();
    assert_eq!(of("1"), Spec { budget: BUDGET, names: None });
    assert_eq!(of(" 250 , names.txt"), Spec { budget: Duration::from_micros(250), names: Some("names.txt".to_owned()) });
    assert_eq!(of("9999999").budget, Duration::from_millis(20));
    let names = read_names("0011223344556677 PS_PedSkin\n\nshort\n8899aabbccddeeff PS_Terrain_1\n");
    let kind = |h: &str| surface(names.get(h).map(|n| &**n));
    assert_eq!((names.len(), kind("0011223344556677"), kind("8899aabbccddeeff"), kind("1")), (2, Surface::Person, Surface::Ground, Surface::Unknown));
}

#[test]
fn black_is_told_from_dark_blocks_and_texels() {
    assert!(is_black(Format::Bc1, &[0, 0, 0, 0, 9, 9, 9, 9]) && !is_black(Format::Bc1, &[0, 8, 0, 0, 0, 0, 0, 0]));
    let mut bc3 = [0u8; 16];
    bc3[0] = 255;
    assert!(is_black(Format::Bc3, &bc3), "opaque black");
    bc3[9] = 1;
    assert!(!is_black(Format::Bc3, &bc3));
    assert!(is_black(Format::Rgba8Unorm, &[0, 0, 0, 255]) && !is_black(Format::Rgba8Unorm, &[0, 1, 0, 255]));
    let mode6 = |colours: u128| (0x40u128 | colours << 7 | 0x3fff << 49).to_le_bytes();
    assert!(is_black(Format::Bc7, &mode6(0)) && is_black(Format::Bc7, &[0; 16]) && !is_black(Format::Bc7, &mode6(1 << 41)));
    assert!(WHYS.iter().enumerate().all(|(n, (w, _))| *w as usize == n));
}

/// Alone the switch keeps the lists that ran; unset nothing is kept or looked at.
#[test]
fn the_trace_of_black_surfaces_runs_alone() {
    let pumped = |spec: Option<&'static Spec>| {
        HERE.set(spec);
        REACHED.set(0);
        let mut t = Title::new(Recording::default(), Default::default());
        t.host.backend.complete_on_submit.set(true);
        t.ensure_queue(1).unwrap();
        t.submit_synced(1, vec![(NativeList::default(), Vec::new())]);
        HERE.set(None);
        REACHED.get()
    };
    assert_eq!(pumped(Some(Box::leak(Box::new(spec_for(1))))), 1);
    if heap_draw_trace_spec().is_none() {
        assert_eq!(pumped(None), 0);
    }
}

/// Going through a town's draws takes longer than a small budget: what is left for looking does not depend on it.
/// A texture many draws share counts once a picture.
#[test]
fn many_draws_leave_the_time_for_looking() {
    let ((d, _), mut run) = (person(), Run::new());
    let one = material(&d);
    // As many draws of nothing to look at as take more than the whole budget.
    let mut none = material(&d);
    let Cmd::Draw { targets, .. } = &mut Rc::get_mut(&mut none[0][0]).unwrap().cmds[0] else { panic!("a draw") };
    targets.color.clear();
    let lists: Vec<Vec<_>> = std::iter::repeat_n(none[0].clone(), 200_000).chain(std::iter::repeat_n(one[0].clone(), 50)).collect();
    run.spec.budget = Duration::from_micros(200);
    // The first picture begins the counting.
    run.look(&d, &one);
    run.look(&d, &lists);
    assert!(run.trace.counts.spent > run.spec.budget, "the walk alone is longer: {:?}", run.trace.counts.spent);
    assert!(run.trace.counts.looked >= 2, "looked {}", run.trace.counts.looked);
    run.look(&d, &one);
    let before = run.trace.counts.textures;
    run.look(&d, &std::iter::repeat_n(one[0].clone(), 50).collect::<Vec<_>>());
    assert_eq!(run.trace.counts.textures - before, 1, "its texture once, not fifty times");
}

/// Another pipeline at the address of one that is gone, with the same mesh shader, is called by its own pixel
/// shader: skin is not taken for what lay there before.
#[test]
fn an_address_used_again_has_the_new_program() {
    let ((d, _), mut run) = (person(), Run::new());
    let lists = material(&d);
    let Cmd::Draw { binding: Some(b), .. } = &lists[0][0].cmds[0] else { panic!("a draw") };
    run.trace.names = Some(read_names("aa PS_Wall\nbb PS_PedSkin"));
    for (pixel, surface, name) in [(Some("aa"), Surface::Unknown, Some("PS_Wall")), (Some("bb"), Surface::Person, Some("PS_PedSkin")), (None, Surface::Unknown, None)] {
        pixels(|p| p.made(Rc::as_ptr(b) as usize, pixel));
        run.look(&d, &lists);
        let n = run.trace.program(b);
        let program = &run.trace.programs[n as usize];
        assert_eq!((program.pixel.as_deref(), program.called.as_deref()), (pixel, name));
        assert_eq!(program.surface == Surface::Person, surface == Surface::Person, "{pixel:?}");
    }
}
