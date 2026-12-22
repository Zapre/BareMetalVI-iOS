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

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use crate::object::This;

/// Why the commands of a pipeline are left out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reason {
    /// `BAREMETAL_SKIP_PIPELINES` lists one of its shaders.
    Listed,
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
}

impl Rules {
    fn read(value: impl Fn(baremetal_core::switches::Switch) -> Option<String>) -> Rules {
        use baremetal_core::switches::SKIP_PIPELINES;
        let hashes = |switch| crate::pipeline::parse_skip_hashes(&value(switch).unwrap_or_default());
        Rules { listed: hashes(SKIP_PIPELINES) }
    }

    /// Why a pipeline of shaders with these hashes is left out.
    fn of<'a>(&self, mut hashes: impl Iterator<Item = &'a str>) -> Option<Reason> {
        hashes.any(|hash| self.listed.iter().any(|h| h == hash)).then_some(Reason::Listed)
    }
}

fn rules() -> &'static Rules {
    static RULES: OnceLock<Rules> = OnceLock::new();
    RULES.get_or_init(|| Rules::read(|switch| switch.var().ok()))
}

/// The reason a new pipeline of `shaders` keeps.
pub(crate) fn of(shaders: &[std::sync::Arc<crate::pipeline::Shader>]) -> Option<Reason> {
    rules().of(shaders.iter().map(|s| s.hash.as_str()))
}

/// Commands left out so far, by [`Reason`] and [`Kind`], with the words the log has for them.
static COUNTS: [(&str, AtomicU64); 2] = [
    ("a draw skipped by BAREMETAL_SKIP_PIPELINES", AtomicU64::new(0)),
    ("a dispatch skipped by BAREMETAL_SKIP_PIPELINES", AtomicU64::new(0)),
];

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
    };
    let (what, count) = &COUNTS[at];
    if count.fetch_add(1, Relaxed) == 0 {
        tracing::warn!("native host drops work: {what} (first time; counted in \"native draws so far\")");
    }
    Some(what)
}

/// How many commands the skip lists left out: they count as dropped work (`no_pipeline`).
pub(crate) fn listed() -> u64 {
    COUNTS.iter().map(|(_, n)| n.load(Relaxed)).sum()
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
    use baremetal_core::switches::{SKIP_PIPELINES, Switch};

    fn rules_of(values: &'static [(Switch, &'static str)]) -> Rules {
        Rules::read(|s| values.iter().find(|(name, _)| *name == s).map(|(_, v)| (*v).to_owned()))
    }

    #[test]
    fn a_pipeline_is_left_out_when_any_of_its_shaders_is_listed() {
        let rules = rules_of(&[(SKIP_PIPELINES, "0011223344556677, 8899AABBCCDDEEFF")]);
        let of = |hashes: &[&'static str]| rules.of(hashes.iter().copied());
        assert_eq!(of(&["0011223344556677"]), Some(Reason::Listed));
        assert_eq!(of(&["0000000000000000", "8899aabbccddeeff"]), Some(Reason::Listed), "its second stage");
        assert_eq!(of(&["0000000000000000"]), None);
        assert_eq!(of(&[]), None, "a pipeline without shaders");
        assert_eq!(rules_of(&[]).of(["0011223344556677"].into_iter()), None, "no list");
    }

    #[test]
    fn a_command_left_out_is_counted_under_its_kind() {
        let count = |i: usize| COUNTS[i].1.load(Relaxed);
        let (draws, dispatches, all) = (count(0), count(1), listed());
        assert_eq!(leave_out(Reason::Listed, Kind::Draw), Some("a draw skipped by BAREMETAL_SKIP_PIPELINES"));
        for kind in [Kind::Dispatch, Kind::IndirectDispatch] {
            assert_eq!(leave_out(Reason::Listed, kind), Some("a dispatch skipped by BAREMETAL_SKIP_PIPELINES"));
        }
        assert_eq!((count(0), count(1), listed()), (draws + 1, dispatches + 2, all + 3));
        assert!(totals().iter().any(|t| t == &format!("{} a dispatch skipped by BAREMETAL_SKIP_PIPELINES", dispatches + 2)));
        assert_eq!(left_out(0, Kind::Draw), None, "no pipeline bound");
        assert_eq!(listed(), all + 3, "and nothing counted for it");
    }
}
