//! Draws and dispatches the host leaves out for the pipeline they would run.
//!
//! The reason is found once, when the title makes the pipeline ([`of`], from
//! `pipeline::hand_out`), and kept in it. A command then costs one look at its pipeline's flag, and
//! one left out costs no more: no list of hashes is searched, the title's lock is not taken, no
//! host pipeline is made, and nothing is recorded, so nothing is prepared, gated, ordered or
//! encoded for it. What was bound stays bound for the next command, and the title's own barriers
//! stay in the list.
//!
//! Before, `BAREMETAL_SKIP_PIPELINES` compared the shader hashes of every command's pipeline with
//! each listed one, and a listed pipeline's commands took the title's lock to be dropped there.
//!
//! # Groups
//!
//! `BAREMETAL_SKIP_GROUPS` names sets of programs that are left out together, for work whose
//! absence, or whose age, is to be judged in the picture: `clouds:1/5,<hash>,<hash>;wind:<hash>`. A
//! group with a turn (`1/5`) runs in the first of every five frames, and the frames between use
//! what it made then; one without is left out always; one marked `off` runs until it is asked for.
//! Which groups are out, and their turns, can be changed while the title runs ([`LIVE`]), which the
//! list of `BAREMETAL_SKIP_PIPELINES`, read once for each pipeline, cannot. A turn whose length
//! shares no factor with the title's own cycles (it draws some things in 2, 4 or 16 frames) reaches
//! every part of them; an even one may always miss the same part.
//!
//! A program belongs in a group only if nothing but the picture uses what it writes: not one that
//! writes the arguments or the counts of commands that stay, or what the CPU reads back.
//!
//! A group with the item `count` (`water:off,count,<hash>,<hash>`) is never left out, whatever its
//! turn or a tool says: its commands are counted, where the pipeline's flag is looked at anyway,
//! and every [`COUNT_EVERY`] pictures a line says how many there were, the fewest and the most in
//! one picture, and how many pictures had none ([`Window`]). Whether the title still draws
//! something (water, a kind of model) when it is missing in the picture is read from that: a count
//! that falls to none says the title stopped drawing it, one that stays that the host showed it
//! wrong. Written with `off` before it, a build that does not know `count` runs the group too.
//! A command is one call of the title's (a draw, a mesh dispatch, a dispatch, an indirect one
//! whatever its records), counted where list-local recording asks about it. Work a switch sends
//! through the locked path alone (`glue::FAST_RECORDING_OFF`: some traces) is not counted, and the
//! line says when there is such a switch.
//!
//! # Programs that shade ray hits
//!
//! The title traces its rays in one program, which notes for each ray the material it hit; other
//! programs count the rays of each material and write a dispatch's group counts from that; and then
//! one program for each material in the scene ([`shades_hits`]) is dispatched with its counts,
//! several times a frame. With the structure builder off (`BAREMETAL_BVH_BUILDER`) a translated
//! program's rays hit nothing, so every one of those counts is zero: of the 10,454 the logs of 479
//! runs show as the GPU read them, none was anything else. A phone's world frame has 390 to 610 of
//! these dispatches, three in five of all it encodes, each with its own pipeline, arguments and
//! gate. They are left out (`BAREMETAL_RAY_HIT_SKIP=0` runs them again), and their pipelines are not
//! made at launch ([`never_runs`]). Were a ray to hit after all, the light from the point it hit
//! would be missing from the picture.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use baremetal_core::switches::{self, Switch};

use crate::object::This;

/// Why commands of a pipeline are left out, a bit for each reason: these two, and below them one
/// for each group with one of its shaders.
pub(crate) type Reasons = u32;
/// `BAREMETAL_SKIP_PIPELINES` lists one of its shaders.
pub(crate) const LISTED: Reasons = 1 << 31;
/// It shades what rays hit, and no ray can hit: the GPU would read zero groups for its indirect
/// dispatches. Its others, if there are any, run.
pub(crate) const NO_HITS: Reasons = 1 << 30;
/// `BAREMETAL_OWN_LIGHT` is on: its plan is asked for each command (`own_light`, which this module
/// does not count).
pub(crate) const OWN: Reasons = 1 << 29;
/// The most groups there can be.
const GROUPS: usize = 24;

/// The kind of command that asks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// A draw or a mesh dispatch.
    Draw,
    /// A compute dispatch, its counts in the call.
    Dispatch,
    /// A compute dispatch whose counts the GPU reads.
    IndirectDispatch,
}

/// Programs `BAREMETAL_SKIP_GROUPS` leaves out together.
#[derive(Debug, PartialEq, Eq)]
struct Group {
    /// What the counts call one of its commands.
    what: String,
    hashes: Vec<String>,
    /// It runs in the first `turn.0` of every `turn.1` frames.
    turn: (u16, u16),
    /// Whether it is left out from the launch on.
    asked: bool,
    /// Its name, and whether it has the item `count`: its commands always run and are counted.
    name: String,
    counted: bool,
}

/// The groups `value` names: `<name>:<item>,<item>...;<name>:...`, an item being the hash of a
/// shader, a turn `<run>/<of>`, `off`, or `count`.
fn parse_groups(value: &str) -> Vec<Group> {
    let turn = |item: &str| {
        let (run, of) = item.split_once('/')?;
        let (run, of): (u16, u16) = (run.trim().parse().ok()?, of.trim().parse().ok()?);
        (run < of).then_some((run, of))
    };
    let mut groups: Vec<Group> = Vec::new();
    for text in value.split(';').map(str::trim).filter(|text| !text.is_empty()) {
        let (name, items) = text.split_once(':').unwrap_or((text, ""));
        let mut group = Group {
            what: format!("a command of group {} (BAREMETAL_SKIP_GROUPS)", name.trim()),
            hashes: Vec::new(),
            turn: (0, 1),
            asked: true,
            name: name.trim().to_owned(),
            counted: false,
        };
        for item in items.split(',').map(str::trim) {
            match turn(item) {
                Some(turn) => group.turn = turn,
                None if item == "off" => group.asked = false,
                None if item == "count" => group.counted = true,
                None => group.hashes.extend(crate::pipeline::parse_skip_hashes(item)),
            }
        }
        groups.push(group);
    }
    if groups.len() > GROUPS {
        tracing::warn!("BAREMETAL_SKIP_GROUPS: only the first {GROUPS} of {} groups count", groups.len());
        groups.truncate(GROUPS);
    }
    groups
}

/// What is left out: read from the switches once, before the first pipeline is made.
struct Rules {
    listed: Vec<String>,
    groups: Vec<Group>,
    /// Whether the dispatches of the programs that shade ray hits are left out.
    no_hits: bool,
}

impl Rules {
    /// The rules of a process whose switches have `value`s and whose rays can hit something or not.
    fn read(value: impl Fn(Switch) -> Option<String>, rays_hit: bool) -> Rules {
        let hashes = |switch| crate::pipeline::parse_skip_hashes(&value(switch).unwrap_or_default());
        let on = |switch: Switch| switch.on_for(value(switch).as_deref().map(std::ffi::OsStr::new));
        Rules {
            listed: hashes(switches::SKIP_PIPELINES),
            groups: parse_groups(&value(switches::SKIP_GROUPS).unwrap_or_default()),
            no_hits: !rays_hit && on(switches::RAY_HIT_SKIP),
        }
    }

    /// Why commands of a pipeline of shaders with these `hashes` are left out; `hits`: it shades
    /// ray hits.
    fn of<'a>(&self, hashes: impl Iterator<Item = &'a str>, hits: bool) -> Reasons {
        let mut why = if hits && self.no_hits { NO_HITS } else { 0 };
        for hash in hashes {
            let named = |list: &[String]| list.iter().any(|listed| listed == hash);
            if named(&self.listed) {
                why |= LISTED;
            }
            for (i, group) in self.groups.iter().enumerate() {
                why |= Reasons::from(named(&group.hashes)) << i;
            }
        }
        why
    }

    /// The first state of [`LIVE`].
    fn live(&self) -> [u32; 1 + GROUPS] {
        let mut words = [0; 1 + GROUPS];
        for (i, group) in self.groups.iter().enumerate() {
            words[0] |= u32::from(group.asked && !group.counted) << i;
            words[1 + i] = u32::from(group.turn.0) | u32::from(group.turn.1) << 16;
        }
        words
    }

    /// The groups that are counted, a bit each: [`COUNTED`].
    fn counted(&self) -> Reasons {
        self.groups.iter().enumerate().fold(0, |all, (i, group)| all | Reasons::from(group.counted) << i)
    }
}

fn rules() -> &'static Rules {
    static RULES: OnceLock<Rules> = OnceLock::new();
    RULES.get_or_init(|| {
        let rules = Rules::read(|switch| switch.var().ok(), rays_can_hit());
        if !rules.groups.is_empty() {
            for (word, value) in LIVE.iter().zip(rules.live()) {
                word.store(value, Relaxed);
            }
            COUNTED.store(rules.counted(), Relaxed);
            OUT.store(out_in(0, &LIVE) & !rules.counted(), Relaxed);
            let groups: Vec<String> = rules
                .groups
                .iter()
                .enumerate()
                .map(|(i, g)| {
                    let counted = if g.counted { ", counted and never left out" } else { "" };
                    format!("{i}: {}, {} programs, runs {}/{}, asked {}{counted}", g.what, g.hashes.len(), g.turn.0, g.turn.1, g.asked)
                })
                .collect();
            tracing::info!(live = format_args!("{:p}", &LIVE), "skip groups: {}", groups.join("; "));
        }
        rules
    })
}

/// What is asked of the groups, kept where a tool attached to the running title can change it (the
/// log has the address): first a bit for each group to leave out, then for each its turn,
/// `run | of << 16`. A change counts from the next frame.
pub(super) static LIVE: [AtomicU32; 1 + GROUPS] = [const { AtomicU32::new(0) }; 1 + GROUPS];
/// The groups left out in the frame the title records now.
static OUT: AtomicU32 = AtomicU32::new(0);
/// The groups with the item `count`, a bit each: never in [`OUT`], whatever [`LIVE`] says.
static COUNTED: AtomicU32 = AtomicU32::new(0);
/// Commands of each counted group in the picture the title records now.
static SEEN: [AtomicU64; GROUPS] = [const { AtomicU64::new(0) }; GROUPS];
/// What the pictures of each counted group had since its last line.
static WINDOWS: Mutex<Vec<Window>> = Mutex::new(Vec::new());
/// Pictures between two lines of a counted group.
const COUNT_EVERY: u64 = 64;

/// What the pictures since the last line had of one counted group's commands.
///
/// A picture is what the title recorded between two of its presents. It presents from a thread of
/// its own, beside those that record, so a picture's commands may fall on both sides of a present:
/// one picture with few or none beside one with twice as many is that, not a missing piece. Two
/// pictures with none in a row are not, so the longest run of them is said too, and it goes on over
/// the lines.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Window {
    pictures: u64,
    commands: u64,
    /// The fewest commands in one picture, and the frame presented then.
    fewest: Option<(u64, u64)>,
    most: u64,
    /// Pictures with none.
    none: u64,
    /// Pictures with none in a row now, and the frame the first of them was presented as.
    run: (u64, u64),
    /// The longest such run that ended in this window or goes on.
    longest: (u64, u64),
}

impl Window {
    /// The picture presented as frame `frame` had `n` commands of the group.
    fn picture(&mut self, n: u64, frame: u64) {
        self.pictures += 1;
        self.commands += n;
        self.most = self.most.max(n);
        if self.fewest.is_none_or(|(fewest, _)| n < fewest) {
            self.fewest = Some((n, frame));
        }
        if n == 0 {
            self.none += 1;
            self.run = if self.run.0 == 0 { (1, frame) } else { (self.run.0 + 1, self.run.1) };
            if self.run.0 > self.longest.0 {
                self.longest = self.run;
            }
        } else {
            self.run = (0, 0);
        }
    }

    /// The line of group `name` once `every` pictures are in, from which on they are counted anew;
    /// a run of pictures with none that has not ended goes on.
    fn line(&mut self, name: &str, every: u64) -> Option<String> {
        if self.pictures < every {
            return None;
        }
        let next = Window { run: self.run, longest: self.run, ..Window::default() };
        let was = std::mem::replace(self, next);
        let (fewest, at) = was.fewest.unwrap_or_default();
        let run = match was.longest {
            (0, _) => String::new(),
            (n, from) => format!(", the longest run of them {n} from picture {from}"),
        };
        Some(format!(
            "counted group {name}: {} commands in {} pictures, the fewest {fewest} in picture {at}, the most {}, {} pictures with none{run} (BAREMETAL_SKIP_GROUPS, count)",
            was.commands, was.pictures, was.most, was.none
        ))
    }
}

/// The title presented frame `frame`: each counted group's commands since the present before were
/// one picture's ([`Window`]), and its line is said when it is due.
fn count_pictures(groups: &[Group], counted: Reasons, frame: u64) {
    let mut windows = WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
    windows.resize(groups.len(), Window::default());
    for (i, group) in groups.iter().enumerate().filter(|(i, _)| counted >> i & 1 != 0) {
        windows[i].picture(SEEN[i].swap(0, Relaxed), frame);
        if let Some(line) = windows[i].line(&group.name, COUNT_EVERY) {
            // Pictures are numbered by the title's presents; other lines say the frames it began.
            let begun = crate::frame::current();
            let locked = if all_asked_first() { "" } else { "; a switch sends some work through the locked path, which is not counted" };
            tracing::info!(frame, begun, "skip groups: {line}{locked}");
        }
    }
}

/// Whether every kind of command takes the list-local path first, where it is counted.
fn all_asked_first() -> bool {
    #[cfg(target_vendor = "apple")]
    {
        use super::glue::{FAST_DISPATCH, FAST_DRAW, FAST_INDIRECT_DISPATCH, FAST_INDIRECT_DRAW, FAST_MESH, FAST_THREADS};
        super::glue::fast_recording_allowed(FAST_DISPATCH | FAST_THREADS | FAST_MESH | FAST_DRAW | FAST_INDIRECT_DISPATCH | FAST_INDIRECT_DRAW)
    }
    #[cfg(not(target_vendor = "apple"))]
    true
}

/// The groups `live` leaves out in frame `frame`.
fn out_in(frame: u64, live: &[AtomicU32; 1 + GROUPS]) -> Reasons {
    let asked = live[0].load(Relaxed);
    (0..GROUPS).filter(|i| asked >> i & 1 != 0).fold(0, |out, i| {
        let turn = live[1 + i].load(Relaxed);
        let (run, of) = (u64::from(turn & 0xffff), u64::from(turn >> 16));
        out | u32::from(frame % of.max(1) >= run) << i
    })
}

/// The title presented its frame `frame`: what it records from here on is the next one's, in which
/// each group has its turn or not. The turn is taken here, not for each command, so that a group's
/// programs run together or not at all.
#[cfg_attr(not(target_vendor = "apple"), allow(dead_code))]
pub(crate) fn presented(frame: u64) {
    let rules = rules();
    if !rules.groups.is_empty() {
        let counted = COUNTED.load(Relaxed);
        OUT.store(out_in(frame, &LIVE) & !counted, Relaxed);
        if counted != 0 {
            count_pictures(&rules.groups, counted, frame);
        }
    }
}

/// Whether a ray of a translated program can hit anything: the structures are built, or shadow
/// rays are answered with an occluder that is made up (`BAREMETAL_SHADER_SHADOW_OCCLUSION`).
fn rays_can_hit() -> bool {
    super::options::builder_runs() || switches::SHADER_SHADOW_OCCLUSION.on()
}

/// The reasons a new pipeline of `shaders` keeps.
pub(crate) fn of(shaders: &[std::sync::Arc<crate::pipeline::Shader>]) -> Reasons {
    let hits = matches!(shaders, [shader] if shader.hits);
    let own = if super::own_light::on() { OWN } else { 0 };
    own | rules().of(shaders.iter().map(|s| s.hash.as_str()), hits)
}

/// How the names of the title's programs for one material's ray hits start (the material's number
/// follows).
const HIT_PROGRAMS: [&[u8]; 2] = [b"CS_RaytracingResolve_", b"CS_DummyResolve_"];

/// Whether compute container `bytes` is a program that shades what rays hit at one material: its
/// entry point, which the strings of its `PSV0` part name, is one of [`HIT_PROGRAMS`]. A container
/// without that part (a console pipeline's, put together by the host) is not known to be one.
pub(crate) fn shades_hits(bytes: &[u8]) -> bool {
    use baremetal_shader::{Container, FourCC};
    let Ok(container) = Container::parse(bytes) else { return false };
    container.part(FourCC::PSV0).is_some_and(|part| {
        let mut strings = part.data.split(|&byte| byte == 0);
        strings.any(|text| HIT_PROGRAMS.iter().any(|name| text.starts_with(name)))
    })
}

/// Whether container `bytes` is a program whose dispatches are all left out in this process, so
/// that the launch need not make its pipeline ahead.
#[cfg(target_vendor = "apple")]
pub(crate) fn never_runs(bytes: &[u8]) -> bool {
    rules().no_hits && shades_hits(bytes)
}

/// Commands left out so far: by what the log calls them ([`what`]), then by group.
static COUNTS: [AtomicU64; WORDS.len() + GROUPS] = [const { AtomicU64::new(0) }; WORDS.len() + GROUPS];
const WORDS: [&str; 3] = [
    "a draw skipped by BAREMETAL_SKIP_PIPELINES",
    "a dispatch skipped by BAREMETAL_SKIP_PIPELINES",
    "a dispatch for ray hits, of which there are none (BAREMETAL_RAY_HIT_SKIP)",
];
/// Which of [`COUNTS`] is no work the picture lacks.
const NOTHING_LOST: usize = 2;

/// What the log calls the commands [`COUNTS`] has at `at`.
fn what(at: usize) -> &'static str {
    WORDS.get(at).copied().unwrap_or_else(|| rules().groups.get(at - WORDS.len()).map_or("", |group| &group.what))
}

/// Whether a command of title pipeline `pipeline` is left out: then it is counted, and the words
/// for it are returned (for the traces of the locked paths). The caller records nothing.
///
/// `first`: the command is asked about for the first time, by the list-local path, which every
/// command takes first; the locked path asks again about one that path could not record, and once
/// more for each round it needs. Only the first time counts for a counted group ([`SEEN`]).
#[inline]
pub(crate) fn left_out(pipeline: usize, kind: Kind, first: bool) -> Option<&'static str> {
    match crate::pipeline::skip(pipeline as This) {
        0 => None,
        why => leave_out(why, kind, first),
    }
}

/// Which of [`COUNTS`] a command of `kind` is, of a pipeline with the reasons `why`, in a frame
/// that leaves the groups `out` out; `None`: it runs.
fn counted_as(why: Reasons, kind: Kind, out: Reasons) -> Option<usize> {
    if why & LISTED != 0 {
        Some(usize::from(kind != Kind::Draw))
    } else if why & NO_HITS != 0 && kind == Kind::IndirectDispatch {
        Some(NOTHING_LOST)
    } else {
        let group = (why & out).trailing_zeros() as usize;
        (group < GROUPS).then_some(WORDS.len() + group)
    }
}

/// A command of a pipeline with the reasons `why` is recorded: it is one more of each group of
/// `counted` it is in ([`SEEN`], given as `seen`).
#[inline]
fn count_seen(why: Reasons, counted: Reasons, seen: &[AtomicU64; GROUPS]) {
    let mut groups = why & counted;
    while groups != 0 {
        seen[groups.trailing_zeros() as usize].fetch_add(1, Relaxed);
        groups &= groups - 1;
    }
}

#[inline(never)]
fn leave_out(why: Reasons, kind: Kind, first: bool) -> Option<&'static str> {
    let counted = COUNTED.load(Relaxed);
    if first {
        count_seen(why, counted, &SEEN);
    }
    let at = counted_as(why, kind, OUT.load(Relaxed) & !counted)?;
    let what = what(at);
    if COUNTS[at].fetch_add(1, Relaxed) == 0 {
        if at == NOTHING_LOST {
            tracing::info!("left out: {what} (first time; counted in \"dropped work by reason so far\")");
        } else {
            tracing::warn!("native host drops work: {what} (first time; counted in \"native draws so far\")");
        }
    }
    Some(what)
}

/// How many commands the skip lists left out: they count as dropped work (`no_pipeline`).
pub(crate) fn listed() -> u64 {
    COUNTS.iter().enumerate().filter(|(at, _)| *at != NOTHING_LOST).map(|(_, n)| n.load(Relaxed)).sum()
}

/// What was left out so far, `<count> <what>` for each kind there was, for the
/// "dropped work by reason so far" line.
pub(crate) fn totals() -> Vec<String> {
    let counts = COUNTS.iter().map(|n| n.load(Relaxed)).enumerate();
    let own = Some(baremetal_backend::own_light::CONTROL.left()).filter(|n| *n != 0);
    let own = own.map(|n| format!("{n} a command BAREMETAL_OWN_LIGHT leaves out"));
    counts.filter(|(_, n)| *n != 0).map(|(at, n)| format!("{n} {}", what(at))).chain(own).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use baremetal_shader::FourCC;

    fn rules_of(values: &'static [(Switch, &'static str)], rays_hit: bool) -> Rules {
        Rules::read(|s| values.iter().find(|(name, _)| *name == s).map(|(_, v)| (*v).to_owned()), rays_hit)
    }

    #[test]
    fn a_pipeline_is_left_out_when_any_of_its_shaders_is_listed() {
        let rules = rules_of(&[(switches::SKIP_PIPELINES, "0011223344556677, 8899AABBCCDDEEFF")], true);
        let of = |hashes: &[&'static str]| rules.of(hashes.iter().copied(), false);
        assert_eq!(of(&["0011223344556677"]), LISTED);
        assert_eq!(of(&["0000000000000000", "8899aabbccddeeff"]), LISTED, "its second stage");
        assert_eq!(of(&["0000000000000000"]), 0);
        assert_eq!(of(&[]), 0, "a pipeline without shaders");
        assert_eq!(rules_of(&[], true).of(["0011223344556677"].into_iter(), false), 0, "no list");
    }

    #[test]
    fn a_skip_group_has_its_programs_and_its_turn() {
        let groups = parse_groups(" clouds : 1/5, 0011223344556677,8899AABBCCDDEEFF ;; wind:off,0123456789abcdef; none; odd:5/5,off/2,1/x,0123");
        let group = |what: &str, hashes: &[&str], turn, asked| Group {
            what: format!("a command of group {what} (BAREMETAL_SKIP_GROUPS)"),
            hashes: hashes.iter().map(|&h| h.to_owned()).collect(),
            turn,
            asked,
            name: what.to_owned(),
            counted: false,
        };
        let expected = [
            group("clouds", &["0011223344556677", "8899aabbccddeeff"], (1, 5), true),
            group("wind", &["0123456789abcdef"], (0, 1), false),
            group("none", &[], (0, 1), true),
            group("odd", &[], (0, 1), true),
        ];
        assert_eq!(groups, expected, "a turn that is no part of a round, and a short hash, are nothing");
        assert_eq!(parse_groups(" ; ").len(), 0);
        assert_eq!(parse_groups(&"g:0123456789abcdef;".repeat(GROUPS + 3)).len(), GROUPS);
    }

    /// Two groups share a program, which is left out while either is; one runs every third frame,
    /// one only once a tool has switched it back on, and a list still has every command.
    #[test]
    fn groups_are_left_out_by_frame_and_can_be_changed_while_the_title_runs() {
        const VALUE: &str = "third:1/3,0011223344556677,8899aabbccddeeff;live:off,8899aabbccddeeff";
        let rules = rules_of(&[(switches::SKIP_GROUPS, VALUE), (switches::SKIP_PIPELINES, "0123456789abcdef")], true);
        let of = |hash: &'static str| rules.of([hash].into_iter(), false);
        let (one, both, listed) = (of("0011223344556677"), of("8899aabbccddeeff"), of("0123456789abcdef"));
        assert_eq!((one, both, listed, of("ffffffffffffffff")), (0b01, 0b11, LISTED, 0));
        let live = rules.live().map(AtomicU32::new);
        let out = |frame| out_in(frame, &live);
        assert_eq!([0, 1, 2, 3, 4].map(out), [0, 1, 1, 0, 1], "one frame of three runs the first");
        let third = WORDS.len();
        for kind in [Kind::Draw, Kind::Dispatch, Kind::IndirectDispatch] {
            assert_eq!([0, 1].map(|frame| counted_as(one, kind, out(frame))), [None, Some(third)]);
            assert!([0, 1].iter().all(|&frame| counted_as(listed, kind, out(frame)).unwrap() < third));
        }
        live[0].store(0b10, Relaxed);
        assert_eq!([0, 1, 2].map(out), [0b10; 3], "the first runs always, the second never");
        assert_eq!(counted_as(one, Kind::Draw, out(1)), None);
        assert_eq!(counted_as(both, Kind::Draw, out(1)), Some(third + 1));
        live[0].store(u32::MAX, Relaxed);
        live[1].store(2 | 4 << 16, Relaxed);
        assert_eq!([4, 5, 6, 7].map(|frame| out(frame) & 0b11), [0b10, 0b10, 0b11, 0b11], "another turn");
        assert_eq!(counted_as(NO_HITS | one, Kind::Dispatch, out(6)), Some(third), "its group has its dispatches");
        assert_eq!(out(6) >> GROUPS, 0, "no bit but the groups'");
        assert_eq!(rules_of(&[], true).live(), [0; 1 + GROUPS]);
    }

    /// `count`: the group's commands run in every frame, with or without `off`, with a turn, and
    /// when a tool asks for the group to be left out; each is counted for its group, and a command
    /// of another group or of none is not.
    #[test]
    fn a_counted_group_never_leaves_a_command_out_and_counts_each() {
        const VALUE: &str = "water:count,0011223344556677;jobs:off,count,1/4,8899aabbccddeeff;sky:1/3,0123456789abcdef,0011223344556677";
        let rules = rules_of(&[(switches::SKIP_GROUPS, VALUE)], true);
        assert_eq!(rules.groups.iter().map(|g| (g.name.as_str(), g.counted)).collect::<Vec<_>>(), [("water", true), ("jobs", true), ("sky", false)]);
        let counted = rules.counted();
        assert_eq!(counted, 0b011);
        assert_eq!(rules.live()[0], 0b100, "a counted group is not asked out, off or not");
        let of = |hash: &'static str| rules.of([hash].into_iter(), false);
        let (water_and_sky, jobs, sky) = (of("0011223344556677"), of("8899aabbccddeeff"), of("0123456789abcdef"));
        assert_eq!((water_and_sky, jobs, sky), (0b101, 0b010, 0b100));
        let live = rules.live().map(AtomicU32::new);
        // A tool asks for every group to be left out.
        live[0].store(u32::MAX, Relaxed);
        let seen = [const { AtomicU64::new(0) }; GROUPS];
        let third = WORDS.len();
        for frame in 0..12 {
            let out = out_in(frame, &live) & !counted;
            assert_eq!(out & counted, 0);
            for kind in [Kind::Draw, Kind::Dispatch, Kind::IndirectDispatch] {
                for why in [jobs, sky, 0] {
                    count_seen(why, counted, &seen);
                }
                assert_eq!(counted_as(jobs, kind, out), None, "frame {frame}: counted, so it runs");
                // The program two groups share goes by the one that is not counted.
                count_seen(water_and_sky, counted, &seen);
                let sky_out = frame % 3 >= 1;
                assert_eq!(counted_as(water_and_sky, kind, out), sky_out.then_some(third + 2), "frame {frame}");
                assert_eq!(counted_as(sky, kind, out), sky_out.then_some(third + 2));
            }
        }
        let seen = seen.map(|n| n.into_inner());
        assert_eq!(seen[..3], [36, 36, 0], "one a kind and frame for each counted group, none for the other");
        assert!(seen[3..].iter().all(|&n| n == 0));
        // Without the item nothing is counted and the turn decides, as before.
        let plain = rules_of(&[(switches::SKIP_GROUPS, "water:0011223344556677")], true);
        assert_eq!((plain.counted(), plain.live()[0]), (0, 1));
    }

    /// A command the list-local path could not record is asked about again by the locked path,
    /// and once more for each round that takes: it is one command, counted once.
    #[test]
    fn a_command_asked_about_twice_is_counted_once() {
        // The last group there can be, which no setting of a test run names; the process's own
        // state, as `leave_out` reads it.
        let (group, was) = (GROUPS - 1, COUNTED.fetch_or(1 << (GROUPS - 1), Relaxed));
        let before = SEEN[group].load(Relaxed);
        for kind in [Kind::Draw, Kind::Dispatch, Kind::IndirectDispatch] {
            assert_eq!(leave_out(1 << group, kind, true), None, "the list-local path asks");
            for _round in 0..3 {
                assert_eq!(leave_out(1 << group, kind, false), None, "the locked path asks again");
            }
        }
        assert_eq!(SEEN[group].load(Relaxed) - before, 3);
        COUNTED.store(was, Relaxed);
    }

    /// The pictures of a counted group: the sum, the fewest with its frame, the most, those with
    /// none and the longest run of them, which goes on over a line.
    #[test]
    fn a_counted_groups_line_has_the_fewest_and_the_pictures_with_none() {
        let mut window = Window::default();
        let pictures = [164, 165, 0, 328, 164, 12, 0, 0];
        for (i, n) in pictures.into_iter().enumerate() {
            assert_eq!(window.line("water", 8), None, "not before {} pictures", pictures.len());
            window.picture(n, 100 + i as u64);
        }
        assert_eq!((window.fewest, window.most, window.none, window.longest), (Some((0, 102)), 328, 3, (2, 106)));
        let line = window.line("water", 8).expect("eight pictures are in");
        assert_eq!(line, "counted group water: 833 commands in 8 pictures, the fewest 0 in picture 102, the most 328, 3 pictures with none, the longest run of them 2 from picture 106 (BAREMETAL_SKIP_GROUPS, count)");
        // The run of pictures with none goes on: the next line counts it from where it began.
        assert_eq!((window.pictures, window.commands, window.run, window.longest), (0, 0, (2, 106), (2, 106)));
        window.picture(0, 108);
        window.picture(7, 109);
        window.picture(9, 110);
        let line = window.line("water", 3).expect("three pictures");
        assert_eq!(line, "counted group water: 16 commands in 3 pictures, the fewest 0 in picture 108, the most 9, 1 pictures with none, the longest run of them 3 from picture 106 (BAREMETAL_SKIP_GROUPS, count)");
        for frame in 111..114 {
            window.picture(5, frame);
        }
        let line = window.line("water", 3).expect("three pictures");
        assert_eq!(line, "counted group water: 15 commands in 3 pictures, the fewest 5 in picture 111, the most 5, 0 pictures with none (BAREMETAL_SKIP_GROUPS, count)");
    }

    /// As many counted groups as there can be groups: each has its bit and its count, clear of the
    /// bits of the other reasons.
    #[test]
    fn every_group_there_can_be_may_be_counted() {
        let value: String = (0..GROUPS + 2).map(|i| format!("g{i}:off,count,{i:016x};")).collect();
        let groups = parse_groups(&value);
        assert_eq!(groups.len(), GROUPS);
        let rules = Rules { listed: Vec::new(), groups, no_hits: false };
        let counted = rules.counted();
        assert_eq!(counted, (1 << GROUPS) - 1);
        assert_eq!(counted & (LISTED | NO_HITS | OWN), 0);
        assert_eq!(rules.live()[0], 0);
        let seen = [const { AtomicU64::new(0) }; GROUPS];
        for i in 0..GROUPS {
            let why = rules.of([format!("{i:016x}")].iter().map(String::as_str), false);
            assert_eq!(why, 1 << i);
            count_seen(why | LISTED | NO_HITS | OWN, counted, &seen);
            assert_eq!(counted_as(why, Kind::Draw, 0), None);
        }
        assert!(seen.iter().all(|n| n.load(Relaxed) == 1));
        assert_eq!(SEEN.len(), GROUPS);
    }

    #[test]
    fn programs_for_ray_hits_are_left_out_only_while_no_ray_can_hit() {
        let hash = || ["0011223344556677"].into_iter();
        assert_eq!(rules_of(&[], false).of(hash(), true), NO_HITS);
        assert_eq!(rules_of(&[], false).of(hash(), false), 0, "another program");
        assert_eq!(rules_of(&[], true).of(hash(), true), 0, "the structures are built");
        assert_eq!(rules_of(&[(switches::RAY_HIT_SKIP, "0")], false).of(hash(), true), 0, "switched off");
        let listed = rules_of(&[(switches::SKIP_PIPELINES, "0011223344556677")], false).of(hash(), true);
        assert_eq!(counted_as(listed, Kind::Dispatch, 0), Some(1), "the list has every command of it");
    }

    #[test]
    fn a_program_for_ray_hits_is_known_by_its_entry_name() {
        let named = |part: FourCC, name: &str| {
            let strings = [&[1, 0, 0, 0, 2, 0][..], name.as_bytes(), &[0, 0, 7, 0]].concat();
            baremetal_shader::dxbc::build(&[(FourCC::SFI0, &[0; 8]), (part, &strings)])
        };
        assert!(shades_hits(&named(FourCC::PSV0, "CS_RaytracingResolve_0123abcd_Wrapped")));
        assert!(shades_hits(&named(FourCC::PSV0, "CS_DummyResolve_0123abcd_Wrapped")));
        assert!(!shades_hits(&named(FourCC::PSV0, "CS_RaytracingResolveArguments")), "no material's number");
        assert!(!shades_hits(&named(FourCC::PSV0, "Not_CS_DummyResolve_0123abcd")), "the name starts so");
        assert!(!shades_hits(&named(FourCC::HASH, "CS_DummyResolve_0123abcd")), "not in the part with the names");
        assert!(!shades_hits(b"no container"));
    }

    #[test]
    fn a_command_left_out_is_counted_under_its_kind() {
        let count = |i: usize| COUNTS[i].load(Relaxed);
        let (draws, dispatches, hits, all) = (count(0), count(1), count(2), listed());
        assert_eq!(leave_out(LISTED, Kind::Draw, true), Some("a draw skipped by BAREMETAL_SKIP_PIPELINES"));
        for kind in [Kind::Dispatch, Kind::IndirectDispatch] {
            assert_eq!(leave_out(LISTED, kind, false), Some("a dispatch skipped by BAREMETAL_SKIP_PIPELINES"));
        }
        assert!(leave_out(NO_HITS, Kind::IndirectDispatch, true).is_some());
        assert_eq!(leave_out(NO_HITS, Kind::Dispatch, true), None, "its counts are in the call: it runs");
        assert_eq!((count(0), count(1), count(2)), (draws + 1, dispatches + 2, hits + 1));
        assert_eq!(listed(), all + 3, "dispatches without groups are no dropped work");
        assert!(totals().iter().any(|t| t == &format!("{} a dispatch skipped by BAREMETAL_SKIP_PIPELINES", dispatches + 2)));
        assert_eq!(left_out(0, Kind::Draw, true), None, "no pipeline bound");
        assert_eq!(listed(), all + 3, "and nothing counted for it");
    }

    /// Over the shader containers in the folder `SHADER_CORPUS` names: how many are programs for ray
    /// hits, and that a container is one exactly when either name is anywhere in its bytes.
    #[test]
    #[ignore = "needs a folder of the user's own shader containers"]
    fn the_names_find_every_program_for_ray_hits_in_a_corpus() {
        let folder = std::env::var("SHADER_CORPUS").expect("SHADER_CORPUS names a folder");
        let (mut all, mut hits, mut taken) = (0, 0, std::time::Duration::ZERO);
        for file in std::fs::read_dir(folder).unwrap() {
            let bytes = std::fs::read(file.unwrap().path()).unwrap();
            let since = std::time::Instant::now();
            let found = shades_hits(&bytes);
            taken += since.elapsed();
            let holds = HIT_PROGRAMS.iter().any(|name| bytes.windows(name.len()).any(|w| w == *name));
            assert_eq!(found, holds);
            (all, hits) = (all + 1, hits + usize::from(found));
        }
        println!("{hits} of {all} containers shade ray hits; {} us each", taken.as_micros() / all);
    }
}
