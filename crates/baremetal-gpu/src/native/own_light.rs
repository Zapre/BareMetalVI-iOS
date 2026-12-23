//! `BAREMETAL_OWN_LIGHT` in the host: which of the title's commands a plan leaves out, where its
//! passes run and what they take ([`baremetal_backend::own_light`] has the file and the phases).
//!
//! # Recording
//!
//! With the switch on every pipeline has the reason [`super::skips::OWN`], and a command looks its
//! programs up in the plan before anything else is done for it. A command the plan leaves out costs
//! that look and no more. One a pass needs, for its place or for something it has bound, leaves a
//! mark in the list ([`Cmd::Own`]): what was bound, whether or not the command itself follows. The
//! first of a pipeline's programs the plan names is the one that counts.
//!
//! # Submission
//!
//! Marks are read in the order the queue runs them ([`Step`]), so a pass is counted, placed and fed
//! in the title's own order, whatever threads recorded the lists. A pass is an encoder of its own,
//! ordered behind all before it and before all after it, and what it takes is bound to it directly,
//! which also makes it resident. Marks where nothing runs do not end the pass around them.

use std::cell::RefCell;
use std::rc::Rc;

use baremetal_backend::backend::ComputeBackend;
use baremetal_backend::own_light::{Anchor, CONTROL, Input, InputKind, Origin, OwnPass, Phase, Place, Plan, Side};
use baremetal_backend::resources::{Format, GraphicsBackend};

use super::host::{DescriptorBackend, NativeHost};
use super::list::{Cmd, NativeHeap, Root, Targets};

/// A title command the plan names, as it was recorded.
pub struct Mark<B: GraphicsBackend> {
    pub(super) plan: &'static Plan,
    /// An index into its programs.
    pub(super) program: usize,
    /// The command itself is not in the list.
    pub(super) left: bool,
    /// The plan was in use: its passes here run; else they are only put together and checked.
    pub(super) run: bool,
    pub(super) root: Vec<Option<Root<B>>>,
    pub(super) targets: Targets<B>,
    /// The title textures the passes that run at it take, and whether they write them: set when it
    /// is read. A depth texture and its writable twin (`super::twin`) are brought in step for them.
    pub(super) taken: RefCell<Vec<(Rc<B::Texture>, bool)>>,
}

impl<B: GraphicsBackend> Mark<B> {
    /// The table entries passes of ours read through this: heap and index. Their textures are made
    /// before the submission, as those of the title's own commands are.
    pub(super) fn tables(&self) -> impl Iterator<Item = (&Rc<NativeHeap<B>>, usize)> {
        entries(self.plan, self.program).filter_map(|(slot, entry)| match self.root.get(slot) {
            Some(Some(Root::Table(heap, at))) => Some((heap, at + entry)),
            _ => None,
        })
    }
}

/// What a plan does with a command of `ids`' pipeline that draws into `target`: the program's
/// index, and whether the command is left out.
#[cfg_attr(not(any(test, target_vendor = "apple")), allow(dead_code))]
fn asked(
    plan: &Plan,
    phase: Phase,
    ids: &[u64],
    target: impl Fn(bool) -> Option<(Format, Option<[usize; 2]>)>,
) -> Option<(usize, bool)> {
    let at = ids.iter().find_map(|&id| plan.find(id))?;
    Some((at, phase == Phase::Run && plan.programs[at].leaves(target)))
}

/// A mark that has been read: the frame it was in, its number among all, and itself.
type Seen<B> = (u64, u64, Rc<Mark<B>>);

/// What a host keeps between submissions.
pub(super) struct State<B: GraphicsBackend> {
    /// Presents so far.
    frame: u64,
    plan: Option<&'static Plan>,
    /// By the plan's programs: how many commands this frame has had, and the last one.
    counts: Vec<u32>,
    seen: Vec<Option<Seen<B>>>,
    /// Marks read so far.
    read: u64,
}

impl<B: GraphicsBackend> Default for State<B> {
    fn default() -> Self {
        State { frame: 0, plan: None, counts: Vec::new(), seen: Vec::new(), read: 0 }
    }
}

impl<B: GraphicsBackend> State<B> {
    /// Takes `plan` if it is newer; what was seen of a program both name stays.
    fn take(&mut self, plan: &'static Plan) -> &'static Plan {
        let old = self.plan.filter(|old| old.serial >= plan.serial);
        if let Some(old) = old {
            return old;
        }
        let was = self.plan.replace(plan);
        let (counts, mut seen) = (std::mem::take(&mut self.counts), std::mem::take(&mut self.seen));
        for program in &plan.programs {
            let at = was.and_then(|was| was.find(program.id));
            self.counts.push(at.map_or(0, |at| counts[at]));
            self.seen.push(at.and_then(|at| seen[at].take()));
        }
        plan
    }

    /// The last command of `input`'s programs, of this frame or the one before.
    fn source(&self, plan: &Plan, input: &Input) -> Option<&Mark<B>> {
        let seen = input.programs.iter().filter_map(|&id| self.seen[plan.find(id)?].as_ref());
        seen.filter(|s| s.0 + 1 >= self.frame).max_by_key(|s| s.1).map(|s| &*s.2)
    }
}

/// A submission's marks, asked about its commands in their order.
pub(super) struct Step<'c, B: GraphicsBackend> {
    /// Passes that wait for the title's command after the mark, whether it has come.
    after: Option<(&'c Cmd<B>, Vec<OwnPass<B>>, bool)>,
    /// The program of the last mark, until its command comes: a command recorded again (it could
    /// not be without the title's lock) leaves its mark twice.
    open: Option<u64>,
}

impl<B: GraphicsBackend> Default for Step<'_, B> {
    fn default() -> Self {
        Step { after: None, open: None }
    }
}

impl<'c, B: DescriptorBackend> Step<'c, B> {
    /// Whether [`Self::before`] has anything to do.
    #[inline]
    pub(super) fn busy(&self) -> bool {
        self.open.is_some() || self.after.is_some()
    }

    /// The passes that run before `c`; `None`: the list ends.
    pub(super) fn before(&mut self, c: Option<&Cmd<B>>) -> Option<(&'c Cmd<B>, Vec<OwnPass<B>>)> {
        let again = matches!(c, Some(Cmd::Own(mark)) if self.open == Some(mark.plan.programs[mark.program].id));
        let come = self.after.as_ref().is_some_and(|a| a.2);
        if c.is_none() || come || (matches!(c, Some(Cmd::Own(_))) && !again) {
            self.open = None;
            return self.after.take().map(|a| (a.0, a.1));
        }
        if !matches!(c, Some(Cmd::Own(_) | Cmd::Barrier)) {
            self.open = None;
            if let Some(after) = &mut self.after {
                after.2 = true;
            }
        }
        None
    }

    /// Reads the mark `c` is: the passes that run here.
    pub(super) fn mark(&mut self, host: &NativeHost<B>, c: &'c Cmd<B>, mark: &Rc<Mark<B>>) -> Vec<OwnPass<B>> {
        let id = mark.plan.programs[mark.program].id;
        if self.open == Some(id) {
            return Vec::new();
        }
        self.open = (!mark.left).then_some(id);
        let mut state = host.own_light.borrow_mut();
        let plan = state.take(mark.plan);
        let Some(program) = plan.find(id) else { return Vec::new() };
        state.counts[program] += 1;
        state.read += 1;
        state.seen[program] = Some((state.frame, state.read, mark.clone()));
        let count = |anchor: &Anchor| anchor.programs.iter().filter_map(|&id| plan.find(id)).map(|at| state.counts[at]).sum::<u32>();
        let passes = |side: Side| {
            let named = &plan.programs[program];
            let of = if side == Side::Before { &named.before } else { &named.after };
            let here = of.iter().copied().filter(|&p| plan.passes[p].anchor.nth == count(&plan.passes[p].anchor));
            here.filter_map(|p| make(host, &state, plan, p, mark.run)).collect::<Vec<_>>()
        };
        let mut now = passes(Side::Before);
        let mut after = passes(Side::After);
        let taken = |pass: &OwnPass<B>| {
            let read = pass.what().textures.iter().zip(&pass.textures).filter_map(|(arg, t)| Some((t.clone()?, arg.write)));
            read.chain(pass.targets.iter().flatten().map(|t| (t.clone(), true))).collect::<Vec<_>>()
        };
        *mark.taken.borrow_mut() = now.iter().chain(&after).flat_map(taken).collect();
        if mark.left {
            now.append(&mut after);
        } else if !after.is_empty() {
            self.after = Some((c, after, false));
        }
        now
    }
}

/// Pass `p` of `plan` with what it takes, if it is to run now. One that is not (the plan only
/// watches), or for which something is missing, is told to [`CONTROL`].
fn make<B: DescriptorBackend>(host: &NativeHost<B>, state: &State<B>, plan: &'static Plan, p: usize, run: bool) -> Option<OwnPass<B>> {
    let made = put_together(host, state, plan, p, run).and_then(|pass| host.backend.check_own(&pass).map(|()| pass));
    match made {
        Ok(pass) => {
            // One that runs is good only once the backend has it.
            if !run {
                CONTROL.good(p);
            }
            run.then_some(pass)
        }
        Err(why) => {
            CONTROL.missing(why);
            None
        }
    }
}

/// `input`'s programs as the file has them.
fn names(input: &Input) -> String {
    let names: Vec<String> = input.programs.iter().map(|id| format!("{id:016x}")).collect();
    names.join("|")
}

fn put_together<B: DescriptorBackend>(
    host: &NativeHost<B>,
    state: &State<B>,
    plan: &'static Plan,
    p: usize,
    run: bool,
) -> Result<OwnPass<B>, String> {
    let pass = &plan.passes[p];
    let source = |i: usize| {
        let input = &pass.inputs[i];
        let mark = state.source(plan, input).ok_or_else(|| format!("no command of {} before it", names(input)))?;
        Ok::<_, String>((input, mark))
    };
    let nothing = |input: &Input, what: &str| format!("{:?} of {} is no {what}", input.place, names(input));
    let texture = |from: Origin| {
        let Origin::Title(i) = from else { return Ok(None) };
        let (input, mark) = source(i)?;
        let written = input.kind != InputKind::Read;
        let found = match input.place {
            Place::Table { slot, entry } => host.own_image(&mark.root, (slot, entry), written, run),
            Place::Color(n) => mark.targets.color.get(n).cloned(),
            Place::Depth => mark.targets.depth.clone(),
            Place::Root { .. } => None,
        };
        found.map(Some).ok_or_else(|| nothing(input, "texture"))
    };
    let textures = pass.textures.iter().map(|t| texture(t.from)).collect::<Result<_, _>>()?;
    let targets = pass.targets.iter().map(|t| texture(t.from)).collect::<Result<_, _>>()?;
    // A buffer's address and the bytes there are from it on; `None`: the title does not say.
    let memory = |input: &Input, mark: &Mark<B>, offset: usize| match input.place {
        Place::Table { slot, entry } => {
            let Some(Some(Root::Table(heap, start))) = mark.root.get(slot) else { return None };
            let (at, len) = host.entry_buffer(heap, start.checked_add(entry)?)?;
            Some((at + offset as u64, Some((len as usize).checked_sub(offset)?)))
        }
        Place::Root { slot } => match mark.root.get(slot) {
            Some(Some(Root::View(at))) if *at != 0 => Some((at + offset as u64, None)),
            _ => None,
        },
        _ => None,
    };
    let mut buffers = Vec::with_capacity(pass.buffers.len());
    for b in &pass.buffers {
        let (input, mark) = source(b.input)?;
        let InputKind::Buffer { offset, bytes } = input.kind else { continue };
        let (at, len) = memory(input, mark, offset).ok_or_else(|| nothing(input, "buffer"))?;
        let need = if bytes == 0 { len.unwrap_or(0) } else { bytes };
        if need == 0 || len.is_some_and(|len| len < need) {
            return Err(nothing(input, "buffer that long"));
        }
        buffers.push(host.resolve_or_alias(at, need as u64).map_err(|e| e.to_string())?);
    }
    let mut words = pass.words.clone();
    for (i, input) in pass.inputs.iter().enumerate() {
        let InputKind::Words { at, count, offset } = input.kind else { continue };
        let (_, mark) = source(i)?;
        if let Place::Root { slot } = input.place
            && let Some(Some(Root::Constants(set))) = mark.root.get(slot)
        {
            let of = set.get(offset / 4..offset / 4 + count).ok_or_else(|| nothing(input, "row of constants that long"))?;
            words[at..at + count].copy_from_slice(of);
            continue;
        }
        let (from, len) = memory(input, mark, offset).ok_or_else(|| nothing(input, "constant buffer"))?;
        let mut bytes = vec![0u8; count * 4];
        if len.is_some_and(|len| len < bytes.len()) || !super::safe_read(from as *const u8, &mut bytes) {
            return Err(nothing(input, "constant buffer that long"));
        }
        for (word, b) in words[at..].iter_mut().zip(bytes.as_chunks::<4>().0) {
            *word = u32::from_le_bytes(*b);
        }
    }
    if let Some(at) = pass.frame_at {
        words[at] = state.frame as u32;
    }
    Ok(OwnPass { plan, pass: p, textures, targets, buffers, words })
}

impl<B: DescriptorBackend> NativeHost<B> {
    /// The texture a table shows, for a pass of ours; one it writes counts as the GPU's from now on
    /// when it runs, as after a dispatch of the title's.
    fn own_image(&self, root: &[Option<Root<B>>], at: (usize, usize), written: bool, run: bool) -> Option<Rc<B::Texture>> {
        // A program that is left out may have written what ours reads, or read what ours writes.
        let found = self.bound_image(root, at, written).or_else(|| self.bound_image(root, at, !written))?;
        if written && run {
            self.note_own_write(found.1);
        }
        Some(found.0)
    }

    /// The title presented the frame whose work was submitted: the next one's is counted from the
    /// start, and the plan takes its step. What there is to say comes back for the log.
    pub(crate) fn own_presented(&self) -> Option<String> {
        let mut state = self.own_light.borrow_mut();
        state.frame += 1;
        state.counts.fill(0);
        let frame = state.frame;
        for seen in &mut state.seen {
            // What a mark holds (a heap, targets) is not kept longer than it may be used.
            if seen.as_ref().is_some_and(|s| s.0 + 1 < frame) {
                *seen = None;
            }
        }
        CONTROL.presented(frame)
    }
}

/// The places in tables of `program`'s that passes of `plan` take textures from: root slot, entry.
pub(super) fn entries(plan: &Plan, program: usize) -> impl Iterator<Item = (usize, usize)> + '_ {
    plan.programs[program].reads.iter().filter_map(|&(p, i)| match plan.passes[p].inputs[i] {
        Input { place: Place::Table { slot, entry }, kind: InputKind::Read | InputKind::Write | InputKind::Target, .. } => Some((slot, entry)),
        _ => None,
    })
}

/// Whether the switch is on; the first question starts the thread that reads the files, once a
/// second, so that neither the threads that record nor the one that submits ever does.
#[cfg_attr(not(any(test, target_vendor = "apple")), allow(dead_code))]
pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let Some(folder) = folder(baremetal_core::switches::OWN_LIGHT.var().ok()) else { return false };
        tracing::info!(folder = %folder.display(), "own light: looks for a plan");
        let watch = move || {
            let mut files = baremetal_backend::own_light::Files::new(folder);
            loop {
                match files.look() {
                    Some(Some(Err(why))) => {
                        tracing::warn!("own light: the plan is not used, the title draws as without it: {why}");
                        CONTROL.offer(None);
                    }
                    Some(news) => CONTROL.offer(news.and_then(Result::ok)),
                    None => {}
                }
                std::thread::sleep(std::time::Duration::from_secs(1));
            }
        };
        std::thread::Builder::new().name("own light files".into()).spawn(watch).is_ok()
    })
}

/// The folder the switch names: one that is no whole path is in the app's `Documents`.
fn folder(value: Option<String>) -> Option<std::path::PathBuf> {
    let value = value.filter(|v| !matches!(v.trim(), "" | "0" | "off"))?;
    let named = std::path::PathBuf::from(value.trim());
    Some(match baremetal_core::sandbox::documents() {
        Some(documents) if named.is_relative() => documents.join(named),
        _ => named,
    })
}

#[cfg(target_vendor = "apple")]
pub(super) use recording::{left_out, presented};

#[cfg(target_vendor = "apple")]
mod recording {
    use super::super::glue::{self, MetalList};
    use super::super::skips::{self, Kind};
    use super::*;
    use crate::object::This;

    /// Whether the command `l` is about to record is left out, by the plan or by the skip switches
    /// ([`skips::left_out`]): then it is counted, and the words for it are returned. `fast`: the title's
    /// lock is not held.
    #[inline]
    pub(in crate::native) fn left_out(l: &mut MetalList, kind: Kind, fast: bool) -> Option<&'static str> {
        match crate::pipeline::skip(l.pipeline as This) {
            0 => None,
            why if why & skips::OWN != 0 && record(l, kind, fast) => Some("a command BAREMETAL_OWN_LIGHT leaves out"),
            _ => skips::left_out(l.pipeline, kind),
        }
    }

    #[inline(never)]
    fn record(l: &mut MetalList, kind: Kind, fast: bool) -> bool {
        let Some((plan, phase)) = CONTROL.plan() else { return false };
        let target = |depth: bool| {
            let (format, key) = if depth {
                (l.targets.depth, l.target_keys.last())
            } else {
                (l.targets.color.first().copied(), l.target_keys.first())
            };
            let size = key.and_then(|&key| crate::resource::texture_info(key as This)).map(|i| [i.width as usize, i.height as usize]);
            Some((format?, size))
        };
        let ids = crate::pipeline::program_ids(l.pipeline as This);
        let Some((program, left)) = asked(plan, phase, ids, target) else { return false };
        let named = &plan.programs[program];
        let run = phase == Phase::Run;
        if !(named.reads.is_empty() && named.before.is_empty() && named.after.is_empty()) {
            let compute = kind != Kind::Draw;
            if fast {
                super::super::list_local::own_mark(l, compute, plan, program, left, run);
            } else {
                let root = if compute { l.list.compute_args() } else { l.list.graphics_args().0 }.to_vec();
                let targets = l.list.current_targets().clone();
                l.list.cmds.push(Cmd::Own(Rc::new(Mark { plan, program, left, run, root, targets, taken: RefCell::default() })));
            }
            let drawn = |&(p, i): &(usize, usize)| {
                let input = &plan.passes[p].inputs[i];
                input.kind == InputKind::Target && matches!(input.place, Place::Color(_))
            };
            if run && named.reads.iter().any(drawn) {
                glue::mark_targets_drawn(&l.target_keys);
            }
        }
        if left {
            CONTROL.left_out();
        }
        left
    }

    /// A present is behind the submissions of its frame.
    pub(in crate::native) fn presented(t: &glue::MetalTitle) {
        if on() && let Some(said) = t.host.own_presented() {
            tracing::info!(commands_left_out = CONTROL.left(), "own light: {said}");
        }
    }
}

/// The passes of ours a submission handed over ran.
pub(super) fn ran<'a, B: GraphicsBackend + ComputeBackend + 'a>(passes: impl Iterator<Item = &'a OwnPass<B>>) {
    passes.for_each(|p| CONTROL.good(p.pass));
}

#[cfg(test)]
#[path = "own_light_tests.rs"]
mod tests;
