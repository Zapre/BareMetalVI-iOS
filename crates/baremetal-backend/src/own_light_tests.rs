use super::*;

const A: u64 = 0x0011_2233_4455_6677;
const B: u64 = 0x8899_aabb_ccdd_eeff;

/// A plan with one kernel and one draw that uses every kind of line.
const FULL: &str = "
# numbers first
source light.metal
image half rgba16float 640x360
leave 0011223344556677 0123456789abcdef
leave 8899aabbccddeeff into Rg11b10Float 1280x720
pass shade
  kernel shade_main
  group 16 8 1
  grid written/2
  before 8899aabbccddeeff 2
  texture 0 read 0011223344556677 r3.12
  texture 1 read 8899aabbccddeeff depth
  texture 2 write image half
  buffer 1 0011223344556677 r4.2
  buffer 2 0011223344556677 r5+0x20 256
  number 2 0.5 -1
  integer 4 7 0x10
  words 8 16 0011223344556677 r1+0x40
  frame 24
pass put
  draw put_main
  after 8899aabbccddeeff
  blend add
  texture 0 read image half
  target 0 8899aabbccddeeff o0
  target 1 8899aabbccddeeff o1 any
";

#[test]
fn a_plan_file_says_what_goes_and_what_comes() {
    let plan = Plan::parse(FULL).unwrap();
    assert!(plan.on);
    assert_eq!(plan.source.as_deref(), Some("light.metal"));
    let [shade, put] = &plan.passes[..] else { panic!("two passes") };
    assert_eq!(shade.run, Run::Kernel { name: "shade_main".into(), group: [16, 8, 1], grid: Grid::Written(2) });
    assert_eq!(shade.anchor, Anchor { programs: vec![B], side: Side::Before, nth: 2 });
    assert_eq!(shade.inputs[0], Input { programs: vec![A], place: Place::Table { slot: 3, entry: 12 }, kind: InputKind::Read });
    assert_eq!(shade.inputs[1].place, Place::Depth);
    assert_eq!(shade.textures[2], TextureArg { index: 2, write: true, when: None, from: Origin::Image(0) });
    assert_eq!(shade.inputs[shade.buffers[0].input].kind, InputKind::Buffer { offset: 0, bytes: 0 });
    assert_eq!(shade.inputs[shade.buffers[1].input].kind, InputKind::Buffer { offset: 0x20, bytes: 256 });
    assert_eq!(shade.words.len(), 25, "up to the frame's number");
    assert_eq!(shade.words[2..6], [0.5f32.to_bits(), (-1f32).to_bits(), 7, 16]);
    assert_eq!(shade.inputs[4].kind, InputKind::Words { at: 8, count: 16, offset: 0x40 });
    assert_eq!(shade.inputs[4].place, Place::Root { slot: 1 });
    assert_eq!(shade.frame_at, Some(24));
    assert_eq!(put.run, Run::Draw { vertex: None, fragment: "put_main".into(), blend: Blend::Add });
    assert_eq!(put.anchor, Anchor { programs: vec![B], side: Side::After, nth: 1 });
    assert_eq!(put.targets.iter().map(|t| t.load).collect::<Vec<_>>(), [Load::Load, Load::Any]);

    assert_eq!(plan.programs.len(), 3);
    let a = &plan.programs[plan.find(A).unwrap()];
    assert_eq!((a.reads.len(), a.before.len(), a.after.len()), (4, 0, 0));
    assert!(a.leaves(|_| None), "a dispatch, always");
    let b = &plan.programs[plan.find(B).unwrap()];
    assert_eq!((&b.before[..], &b.after[..]), (&[0][..], &[1][..]));
    let into = |format, size| b.leaves(|depth| (!depth).then_some((format, Some(size))));
    assert!(into(Format::Rg11b10Float, [1280, 720]));
    assert!(!into(Format::Rg11b10Float, [640, 360]) && !into(Format::Rgba8Unorm, [1280, 720]));
    assert!(!b.leaves(|_| None), "no target");
    assert_eq!(plan.find(A ^ 1), None);
}

#[test]
fn programs_can_stand_for_one_another() {
    let text = "source s\npass p\nkernel k\nbefore 8899aabbccddeeff|0011223344556677 3\ntexture 0 write 0011223344556677|8899aabbccddeeff o0";
    let plan = Plan::parse(text).unwrap();
    assert_eq!(plan.passes[0].anchor, Anchor { programs: vec![A, B], side: Side::Before, nth: 3 });
    for id in [A, B] {
        let program = &plan.programs[plan.find(id).unwrap()];
        assert_eq!((&program.before[..], &program.reads[..]), (&[0][..], &[(0, 0)][..]));
    }
    assert!(Plan::parse(&text.replace('|', "||")).is_err());
}

#[test]
fn a_line_that_cannot_be_used_refuses_the_file_and_says_where() {
    let wrong = |text: &str| Plan::parse(text).unwrap_err();
    assert_eq!(wrong("on 1\nleave 1234"), "line 2: \"1234\" is no program's hash (16 hexadecimal digits)");
    assert!(wrong("leave 0011223344556677 into nothing").contains("no format"));
    assert!(wrong("nonsense").starts_with("line 1:"));
    assert!(wrong("on 1 2").contains("too much"));
    assert!(wrong("source ../x").contains("beside"));
    let pass = |lines: &str| wrong(&format!("source s\npass p\n{lines}"));
    let good = "kernel k\nbefore 0011223344556677\ntexture 0 write 0011223344556677 r0.0\n";
    assert!(Plan::parse(&format!("source s\npass p\n{good}")).is_ok());
    assert!(wrong(&format!("pass p\n{good}")).contains("source"));
    assert_eq!(pass("kernel k\ntexture 0 write 0011223344556677 r0.0"), "line 2: pass p: no place in the frame (before or after)");
    assert!(pass("kernel k\nbefore 0011223344556677").contains("writes no texture"));
    assert!(pass("draw f\nbefore 0011223344556677").contains("without a target"));
    for (line, says) in [
        ("texture 0 read 0011223344556677 o1", "twice"),
        ("texture 31 read 0011223344556677 o1", "index"),
        ("texture 1 read 0011223344556677 r1", "root slot"),
        ("texture 1 read image none", "no image"),
        ("texture 1 read 0011223344556677 o1 perhaps", "if <word>"),
        ("texture 1 read 0011223344556677 o1 if", "which word"),
        ("texture 1 read 0011223344556677 x1", "no place"),
        ("number 1024 1", "0 to 1023"),
        ("number 1 one", "is no number"),
        ("number 1", "0 to 1023"),
        ("words 0 4 0011223344556677 r1+2", "multiple of 4"),
        ("words 0 4 0011223344556677 o1", "constants"),
        ("buffer 0 0011223344556677 r1.1", "constants'"),
        ("buffer 1 0011223344556677 r1", "needs its bytes"),
        ("group 64 64 1", "at most"),
        ("grid written/0", "written/"),
        ("target 0 0011223344556677 o0", "for draw"),
        ("after 0011223344556677", "already"),
        ("blend sideways", "none, add"),
    ] {
        let said = pass(&format!("{good}{line}"));
        assert!(said.contains(says), "{line}: {said}");
    }
}

fn control(text: &str) -> Control {
    let control = Control::new();
    control.offer(Some(Plan::parse(text).unwrap()));
    control
}

const TWO: &str = "source s\npass a\nkernel k\nbefore 0011223344556677\ntexture 0 write 0011223344556677 r0.0\nnumber 0 1
pass b\nkernel k\nbefore 0011223344556677\ntexture 0 write 0011223344556677 r0.0\nleave 8899aabbccddeeff";

/// The title keeps its work until every pass of ours was found good, and has it back when they stay
/// away or one fails.
#[test]
fn the_titles_work_goes_only_while_ours_runs() {
    let c = control(TWO);
    assert!(c.plan().is_none(), "before the first frame");
    assert!(c.presented(1).unwrap().contains("1 programs left out, 2 passes"));
    assert_eq!(c.plan().unwrap().1, Phase::Watch);
    c.good(0);
    assert_eq!((c.presented(2), c.phase()), (None, Phase::Watch), "one of two");
    c.good(1);
    assert!(c.presented(3).unwrap().contains("in use"));
    assert_eq!(c.phase(), Phase::Run);
    for frame in 4..20 {
        c.good(0);
        c.good(1);
        assert_eq!((c.presented(frame), c.phase()), (None, Phase::Run));
    }
    for frame in 20..23 {
        c.presented(frame);
        assert_eq!(c.phase(), Phase::Run, "a frame without them is no reason yet");
    }
    c.presented(23);
    assert_eq!(c.phase(), Phase::Watch, "a menu: the title draws all of its own");
    c.good(0);
    c.good(1);
    assert_eq!(c.presented(24), None, "said once");
    assert_eq!(c.phase(), Phase::Run);
    c.failed("no texture".into());
    assert!(c.presented(25).unwrap().contains("16 frames: no texture"));
    assert!(c.plan().is_none());
    for frame in 26..41 {
        assert_eq!(c.presented(frame), None);
        assert_eq!(c.phase(), Phase::Idle);
    }
    c.presented(41);
    assert_eq!(c.phase(), Phase::Watch, "tried again");
}

/// The place of a pass comes and what it takes does not (a room without sun maps): the title's work is
/// left out of no frame recorded after that is known, and ours waits for more good frames each time.
#[test]
fn a_lost_input_gives_the_title_its_work_back_at_once() {
    let c = control(TWO);
    let mut frame = 0;
    let mut step = |good: bool| {
        let phase = c.phase();
        c.good(0);
        if good {
            c.good(1);
        } else {
            c.missing("no sun maps".into());
        }
        frame += 1;
        (phase, c.presented(frame))
    };
    step(true);
    step(true);
    assert_eq!(step(true).0, Phase::Run);
    let (phase, said) = step(false);
    assert_eq!(phase, Phase::Run, "this one was recorded without the title's light");
    assert_eq!(said.unwrap(), "the title has its work back until 8 frames in a row are good: no sun maps");
    // It comes and goes: three frames there, six not.
    let ours = (0..180).filter(|n| step(n % 9 < 3).0 == Phase::Run).count();
    assert_eq!(ours, 0, "never long enough to take the light over again");
    // Longer stretches, but never quiet: fewer and fewer changes.
    let lost = (0..6000).filter(|n| step(n % 60 < 50) == (Phase::Run, None) && n % 60 >= 50).count();
    assert_eq!(lost, 0);
    let mut changes = 0;
    for n in 0..6000 {
        changes += usize::from(step(n % 60 < 50).1.is_some());
    }
    assert_eq!(changes, 0, "given up while it goes on like that");
    // Quiet again: ours comes back.
    let wait = (0..2000).take_while(|_| step(true).0 != Phase::Run).count();
    assert!((8..=512).contains(&wait), "{wait}");
    // And a long time without a loss makes the next one the first.
    (0..1100).for_each(|_| assert_eq!(step(true).1, None));
    assert!(step(false).1.unwrap().contains("until 8 frames"));
}

#[test]
fn a_pass_that_keeps_failing_is_given_up_until_the_file_changes() {
    let c = control(TWO);
    c.presented(0);
    let (mut frame, mut last) = (0, None);
    while last.as_ref().is_none_or(|s: &String| !s.contains("until the file changes")) {
        frame += 1;
        assert!(frame < 100_000, "never given up");
        match c.phase() {
            Phase::Watch => (0..2).for_each(|p| c.good(p)),
            Phase::Run => c.failed("again".into()),
            Phase::Idle => {}
        }
        last = c.presented(frame).or(last);
    }
    for frame in 0..5000 {
        assert_eq!(c.presented(frame), None);
    }
    assert!(c.plan().is_none());
    c.offer(Some(Plan::parse(TWO).unwrap()));
    c.presented(0);
    assert_eq!(c.phase(), Phase::Watch);
}

#[test]
fn numbers_change_without_a_frame_of_the_titles() {
    let c = control(TWO);
    let run = |c: &Control| {
        c.presented(0);
        (0..2).for_each(|p| c.good(p));
        c.presented(1);
        assert_eq!(c.phase(), Phase::Run);
    };
    run(&c);
    c.offer(Some(Plan::parse(&TWO.replace("number 0 1", "number 0 2")).unwrap()));
    c.presented(2);
    let (plan, phase) = c.plan().unwrap();
    assert_eq!((phase, plan.passes[0].words[0]), (Phase::Run, 2f32.to_bits()));
    c.offer(Some(Plan::parse(&TWO.replace("r0.0", "r0.1")).unwrap()));
    c.presented(3);
    assert_eq!(c.phase(), Phase::Watch, "another input: looked for first");
    run(&c);
    c.offer(Some(Plan { text: "other".into(), ..Plan::parse(TWO).unwrap() }));
    c.presented(4);
    assert_eq!(c.phase(), Phase::Watch, "another source: compiled first");
    c.offer(Some(Plan::parse(&format!("on 0\n{TWO}")).unwrap()));
    assert!(c.presented(5).unwrap().contains("off"));
    assert!(c.plan().is_none());
    c.offer(None);
    assert!(c.presented(6).unwrap().contains("no plan"));
    // Nothing to wait for: work only left out.
    c.offer(Some(Plan::parse("leave 0011223344556677").unwrap()));
    c.presented(7);
    assert_eq!(c.phase(), Phase::Run);
    (8..50).for_each(|f| assert_eq!(c.presented(f), None));
    assert_eq!(c.phase(), Phase::Run);
}

#[test]
fn what_is_missing_is_said_once() {
    let c = control(TWO);
    c.presented(0);
    let mut said = Vec::new();
    for frame in 1..1000 {
        c.good(0);
        c.missing("r0.0 shows no texture".into());
        said.extend(c.presented(frame));
    }
    assert_eq!(said, ["not in use, the title does its own work: pass b: r0.0 shows no texture"]);
}

#[test]
fn files_are_read_when_they_changed_and_stand_still() {
    let folder = std::env::temp_dir().join(format!("own-light-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let write = |name: &str, text: &str| std::fs::write(folder.join(name), text).unwrap();
    let mut files = Files::new(folder.clone());
    assert!(files.look().is_none(), "no plan yet");
    write("light.metal", "one");
    write(PLAN_FILE, "source light.metal\nleave 0011223344556677");
    assert!(files.look().is_none(), "just written");
    let read = files.look().unwrap().unwrap().unwrap();
    assert_eq!((&*read.text, read.programs.len()), ("one", 1));
    assert!(files.look().is_none(), "nothing new");
    write("light.metal", "another");
    assert!(files.look().is_none(), "it may still be written");
    assert_eq!(&*files.look().unwrap().unwrap().unwrap().text, "another");
    write(PLAN_FILE, "nonsense");
    assert!(files.look().is_none());
    assert!(files.look().unwrap().unwrap().is_err());
    assert!(files.look().is_none(), "said once");
    write(PLAN_FILE, "source missing.metal");
    files.look();
    assert!(files.look().unwrap().unwrap().unwrap_err().contains("missing.metal"));
    std::fs::remove_file(folder.join(PLAN_FILE)).unwrap();
    files.look();
    assert!(files.look().unwrap().is_none(), "taken away");
    assert!(files.look().is_none());
    // At launch both stand there: read at the first look.
    write(PLAN_FILE, "leave 0011223344556677");
    assert!(Files::new(folder.clone()).look().unwrap().unwrap().is_ok());
    std::fs::remove_dir_all(&folder).unwrap();
}

#[test]
fn the_example_in_the_repository_is_a_plan() {
    let folder = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/own-light");
    let plan = Files::new(folder).look().unwrap().unwrap().unwrap();
    assert_eq!((plan.passes.len(), plan.programs.len()), (2, 5));
    for pass in &plan.passes {
        let (Run::Kernel { name, .. } | Run::Draw { fragment: name, .. }) = &pass.run;
        assert!(plan.text.contains(&format!(" {name}(")), "{name}");
    }
}

/// A texture the title binds only at times is asked for by a word the constants have.
#[test]
fn a_texture_may_be_missing_by_a_word_of_the_constants() {
    let plan = |more: &str| {
        Plan::parse(&format!(
            "source s\npass p\nkernel k\nbefore 0011223344556677 each\ntexture 0 write 0011223344556677 r1.0 unless 3\n{more}"
        ))
    };
    assert!(plan("integer 2 1").unwrap_err().contains("do not have"));
    let pass = &plan("integer 3 0").unwrap().passes[0];
    assert_eq!(pass.anchor.nth, 0);
    let when = pass.textures[0].when.unwrap();
    assert_eq!(when, When { word: 3, set: false });
    assert!(when.uses(&[0, 0, 0, 0]) && !when.uses(&[0, 0, 0, 5]));
}

/// The upscale's plan gives its kernel every texture and buffer it has, each the way it uses it, and its
/// constants are the title's 48 words and four of its own.
#[test]
fn the_upscales_plan_and_its_kernel_fit() {
    let folder = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/own-upscale");
    let plan = Files::new(folder).look().unwrap().unwrap().unwrap();
    let [pass] = &plan.passes[..] else { panic!("one pass") };
    let Run::Kernel { name, .. } = &pass.run else { panic!("a kernel") };
    let kernel = plan.text.split_once(&format!("kernel void {name}(")).unwrap().1.split_once(") {").unwrap().0;
    let mut textures = Vec::new();
    let mut buffers = Vec::new();
    for taken in kernel.lines() {
        let index = |what: &str| Some(taken.split_once(&format!("[[{what}("))?.1.split_once(')')?.0.parse::<usize>().unwrap());
        textures.extend(index("texture").map(|i| (i, taken.contains("access::write"))));
        buffers.extend(index("buffer"));
    }
    assert_eq!(pass.textures.iter().map(|t| (t.index, t.write)).collect::<Vec<_>>(), textures);
    assert_eq!([0].into_iter().chain(pass.buffers.iter().map(|b| b.index)).collect::<Vec<_>>(), buffers);
    assert_eq!(pass.words.len(), 52);
    // What the title binds only in some of its ways, and nothing else, may be missing.
    let when: Vec<_> = pass.textures.iter().filter_map(|t| Some((t.index, t.when?.word * 4, t.when?.set))).collect();
    assert_eq!(when, [(1, 0x68, false), (2, 0x68, true), (10, 0x48, true), (11, 0x48, true)]);
    // The title's own is left out each time, so ours stands in for it each time.
    assert!(pass.anchor.at(1) && pass.anchor.at(2));
    // Both builds of the title's program are left out, and stand for each other everywhere.
    assert_eq!(plan.programs.len(), 2);
    for program in &plan.programs {
        assert_eq!((program.leave.len(), program.before.len(), program.reads.len()), (1, 1, pass.inputs.len()));
    }
}

/// A plan that fills only the front of a long struct is not refused, and the rest reads as zero.
#[test]
fn constants_are_as_long_as_the_function_reads_them() {
    let words = [1u32, 2, 3];
    assert_eq!(&*padded(&words, 20).unwrap(), [1, 2, 3, 0, 0]);
    assert_eq!(&*padded(&words, 4).unwrap(), words, "more than it reads does no harm");
    assert_eq!(padded(&words, MAX_WORDS * 4).unwrap().len(), MAX_WORDS);
    assert!(padded(&words, MAX_WORDS * 4 + 1).is_none());
}
