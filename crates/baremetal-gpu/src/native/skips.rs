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

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use baremetal_core::switches::{self, Switch};

use crate::object::This;

/// Why the commands of a pipeline are left out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reason {
    /// `BAREMETAL_SKIP_PIPELINES` lists one of its shaders.
    Listed,
    /// It shades what rays hit, and no ray can hit: the GPU would read zero groups for its
    /// indirect dispatches. Its others, if there are any, run.
    NoHits,
}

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

/// What is left out: read from the switches once, before the first pipeline is made.
struct Rules {
    listed: Vec<String>,
    /// Whether the dispatches of the programs that shade ray hits are left out.
    no_hits: bool,
}

impl Rules {
    /// The rules of a process whose switches have `value`s and whose rays can hit something or not.
    fn read(value: impl Fn(Switch) -> Option<String>, rays_hit: bool) -> Rules {
        let hashes = |switch| crate::pipeline::parse_skip_hashes(&value(switch).unwrap_or_default());
        let on = |switch: Switch| switch.on_for(value(switch).as_deref().map(std::ffi::OsStr::new));
        Rules { listed: hashes(switches::SKIP_PIPELINES), no_hits: !rays_hit && on(switches::RAY_HIT_SKIP) }
    }

    /// Why a pipeline of shaders with these `hashes` is left out; `hits`: it shades ray hits.
    fn of<'a>(&self, mut hashes: impl Iterator<Item = &'a str>, hits: bool) -> Option<Reason> {
        if hashes.any(|hash| self.listed.iter().any(|h| h == hash)) {
            Some(Reason::Listed)
        } else {
            (hits && self.no_hits).then_some(Reason::NoHits)
        }
    }
}

fn rules() -> &'static Rules {
    static RULES: OnceLock<Rules> = OnceLock::new();
    RULES.get_or_init(|| Rules::read(|switch| switch.var().ok(), rays_can_hit()))
}

/// Whether a ray of a translated program can hit anything: the structures are built, or shadow
/// rays are answered with an occluder that is made up (`BAREMETAL_SHADER_SHADOW_OCCLUSION`).
fn rays_can_hit() -> bool {
    super::options::builder_runs() || switches::SHADER_SHADOW_OCCLUSION.on()
}

/// The reason a new pipeline of `shaders` keeps.
pub(crate) fn of(shaders: &[std::sync::Arc<crate::pipeline::Shader>]) -> Option<Reason> {
    let hits = matches!(shaders, [shader] if shader.hits);
    rules().of(shaders.iter().map(|s| s.hash.as_str()), hits)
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

/// Commands left out so far, by [`Reason`] and [`Kind`], with the words the log has for them.
static COUNTS: [(&str, AtomicU64); 3] = [
    ("a draw skipped by BAREMETAL_SKIP_PIPELINES", AtomicU64::new(0)),
    ("a dispatch skipped by BAREMETAL_SKIP_PIPELINES", AtomicU64::new(0)),
    ("a dispatch for ray hits, of which there are none (BAREMETAL_RAY_HIT_SKIP)", AtomicU64::new(0)),
];
/// How many of [`COUNTS`], from the first, are work the picture lacks.
const DROPPED: usize = 2;

/// Whether a command of title pipeline `pipeline` is left out: then it is counted, and the words
/// for it are returned (for the traces of the locked paths). The caller records nothing.
#[inline]
pub(crate) fn left_out(pipeline: usize, kind: Kind) -> Option<&'static str> {
    leave_out(crate::pipeline::skip(pipeline as This)?, kind)
}

#[inline(never)]
fn leave_out(reason: Reason, kind: Kind) -> Option<&'static str> {
    let at = match (reason, kind) {
        (Reason::Listed, Kind::Draw) => 0,
        (Reason::Listed, Kind::Dispatch | Kind::IndirectDispatch) => 1,
        (Reason::NoHits, Kind::IndirectDispatch) => 2,
        (Reason::NoHits, Kind::Draw | Kind::Dispatch) => return None,
    };
    let (what, count) = &COUNTS[at];
    if count.fetch_add(1, Relaxed) == 0 {
        if at < DROPPED {
            tracing::warn!("native host drops work: {what} (first time; counted in \"native draws so far\")");
        } else {
            tracing::info!("left out: {what} (first time; counted in \"dropped work by reason so far\")");
        }
    }
    Some(what)
}

/// How many commands the skip list left out: they count as dropped work (`no_pipeline`).
pub(crate) fn listed() -> u64 {
    COUNTS[..DROPPED].iter().map(|(_, n)| n.load(Relaxed)).sum()
}

/// What was left out so far, `<count> <what>` for each kind there was, for the
/// "dropped work by reason so far" line.
pub(crate) fn totals() -> Vec<String> {
    COUNTS
        .iter()
        .map(|(what, n)| (n.load(Relaxed), what))
        .filter(|(n, _)| *n != 0)
        .map(|(n, what)| format!("{n} {what}"))
        .collect()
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
        assert_eq!(of(&["0011223344556677"]), Some(Reason::Listed));
        assert_eq!(of(&["0000000000000000", "8899aabbccddeeff"]), Some(Reason::Listed), "its second stage");
        assert_eq!(of(&["0000000000000000"]), None);
        assert_eq!(of(&[]), None, "a pipeline without shaders");
        assert_eq!(rules_of(&[], true).of(["0011223344556677"].into_iter(), false), None, "no list");
    }

    #[test]
    fn programs_for_ray_hits_are_left_out_only_while_no_ray_can_hit() {
        let hash = || ["0011223344556677"].into_iter();
        assert_eq!(rules_of(&[], false).of(hash(), true), Some(Reason::NoHits));
        assert_eq!(rules_of(&[], false).of(hash(), false), None, "another program");
        assert_eq!(rules_of(&[], true).of(hash(), true), None, "the structures are built");
        assert_eq!(rules_of(&[(switches::RAY_HIT_SKIP, "0")], false).of(hash(), true), None, "switched off");
        let listed = rules_of(&[(switches::SKIP_PIPELINES, "0011223344556677")], false);
        assert_eq!(listed.of(hash(), true), Some(Reason::Listed), "the list has every command of it");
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
        let count = |i: usize| COUNTS[i].1.load(Relaxed);
        let (draws, dispatches, hits, all) = (count(0), count(1), count(2), listed());
        assert_eq!(leave_out(Reason::Listed, Kind::Draw), Some("a draw skipped by BAREMETAL_SKIP_PIPELINES"));
        for kind in [Kind::Dispatch, Kind::IndirectDispatch] {
            assert_eq!(leave_out(Reason::Listed, kind), Some("a dispatch skipped by BAREMETAL_SKIP_PIPELINES"));
        }
        assert!(leave_out(Reason::NoHits, Kind::IndirectDispatch).is_some());
        assert_eq!(leave_out(Reason::NoHits, Kind::Dispatch), None, "its counts are in the call: it runs");
        assert_eq!((count(0), count(1), count(2)), (draws + 1, dispatches + 2, hits + 1));
        assert_eq!(listed(), all + 3, "dispatches without groups are no dropped work");
        assert!(totals().iter().any(|t| t == &format!("{} a dispatch skipped by BAREMETAL_SKIP_PIPELINES", dispatches + 2)));
        assert_eq!(left_out(0, Kind::Draw), None, "no pipeline bound");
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
