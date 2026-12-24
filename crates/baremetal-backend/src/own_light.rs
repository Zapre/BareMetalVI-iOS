//! `BAREMETAL_OWN_LIGHT`: title passes left out, and passes of ours in their place, as a text file
//! says ([`Plan`]). This module has what needs no GPU: the file's language, and [`Control`], which
//! decides from frame to frame whether the title's work may be left out.
//!
//! The file is written up in `docs/switches/BAREMETAL_OWN_LIGHT.md`. A plan is read as a whole or
//! not at all: one line that cannot be used refuses the file, and the title draws as without it.
//!
//! # When the title's work goes
//!
//! Leaving the title's lighting out while ours cannot run gives a black picture. So a plan first
//! only watches ([`Phase::Watch`]): the commands it names are marked, the title runs all of them,
//! and at each anchor the pass of ours is put together and checked as if it were to run. Only when
//! every pass was found good in a frame is the listed work left out and ours run
//! ([`Phase::Run`]). When the anchors stay away (a menu, a film) or a pass fails, the title has its
//! own work back within a few frames.
//!
//! An anchor that comes without what its pass takes (a room without sun maps) is another matter: the
//! title's work of that frame is gone already. The title has it back from the next frame it records,
//! the host helps itself over those recorded meanwhile with what the pass took last, and ours comes
//! back only after more and more good frames in a row, so that an input that comes and goes does not
//! change the picture's light all the time.

use crate::resources::{Format, GraphicsBackend};
use std::rc::Rc;
use std::sync::atomic::Ordering::{Acquire, Relaxed, Release};
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU8, AtomicU32, AtomicU64};
use std::sync::{Arc, Mutex, PoisonError};

/// The file in the folder the switch names.
pub const PLAN_FILE: &str = "plan.txt";
/// The most passes a plan has: one bit each in [`Control`]'s word.
pub const MAX_PASSES: usize = 8;
/// The most constants of a pass: 4 KiB, what Metal takes inline.
pub const MAX_WORDS: usize = 1024;
/// Texture and buffer indices of a Metal function that may be used.
const MAX_INDEX: usize = 30;
/// The most threads one thread group may have.
const MAX_GROUP: usize = 1024;

/// Where a title command has something bound.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// `r<slot>.<entry>`: an entry of the descriptor table at a root slot.
    Table { slot: usize, entry: usize },
    /// `r<slot>`: the root slot itself, a buffer's address or constants.
    Root { slot: usize },
    /// `o<n>`: a colour target.
    Color(usize),
    /// `depth`: the depth target.
    Depth,
}

/// Something of the title's a pass takes, from the last command before it of any of `programs`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Input {
    pub programs: Vec<u64>,
    pub place: Place,
    pub kind: InputKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputKind {
    /// A texture to read.
    Read,
    /// A texture a kernel writes (it may read it too).
    Write,
    /// A texture drawn into.
    Target,
    /// `count` words of a constant buffer from byte `offset`, put at `at` of the pass's own.
    Words { at: usize, count: usize, offset: usize },
    /// A buffer to read from byte `offset`; `bytes`: how much, where the title's view does not say.
    Buffer { offset: usize, bytes: usize },
}

/// Where a texture of a pass comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    /// The title: an index into [`PassPlan::inputs`].
    Title(usize),
    /// Ours: an index into [`Plan::images`].
    Image(usize),
}

/// A texture of our own, kept from frame to frame.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Image {
    pub name: String,
    pub format: Format,
    pub size: [usize; 2],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextureArg {
    pub index: usize,
    pub write: bool,
    /// The title binds it only at times.
    pub when: Option<When>,
    pub from: Origin,
}

/// `if <word>` or `unless <word>`: the function uses a texture only while that word of its constants is not
/// 0, or is 0. Else it may be missing: nothing is bound then, and the pass runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct When {
    pub word: usize,
    pub set: bool,
}

impl When {
    /// Whether the function uses the texture with these constants.
    pub fn uses(&self, words: &[u32]) -> bool {
        words.get(self.word).is_some_and(|&word| word != 0) == self.set
    }
}

/// What a draw does with what a target held.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Load {
    Load,
    /// Every pixel is drawn, so nothing is read.
    Any,
    Clear,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TargetArg {
    pub index: usize,
    pub from: Origin,
    pub load: Load,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BufferArg {
    pub index: usize,
    /// An index into [`PassPlan::inputs`].
    pub input: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Blend {
    None,
    /// Colour is added to what is there.
    Add,
    /// Ours over what is there by our alpha.
    Over,
    /// What is there times our colour.
    Multiply,
}

/// How many threads a kernel runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Grid {
    /// One for each texel of the first texture it writes, that size divided by this.
    Written(usize),
    Fixed([usize; 3]),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Run {
    Kernel { name: String, group: [usize; 3], grid: Grid },
    /// One triangle over the whole target; no vertex function: the one that comes with us.
    Draw { vertex: Option<String>, fragment: String, blend: Blend },
}

/// Before or after the title's command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Before,
    After,
}

/// Where in the title's frame a pass runs: at the `nth` command (from 1) of `programs`, counted
/// together, or at each of them (0).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Anchor {
    pub programs: Vec<u64>,
    pub side: Side,
    pub nth: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PassPlan {
    pub name: String,
    pub run: Run,
    pub anchor: Anchor,
    pub inputs: Vec<Input>,
    pub textures: Vec<TextureArg>,
    pub targets: Vec<TargetArg>,
    pub buffers: Vec<BufferArg>,
    /// The constants, buffer 0 of the function: the file's numbers, 0 where the title's go.
    pub words: Vec<u32>,
    /// Where in them the frame's number goes.
    pub frame_at: Option<usize>,
}

/// A target a draw must have for it to be left out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Only {
    pub format: Format,
    pub size: Option<[usize; 2]>,
}

/// What the plan wants of one title program.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Program {
    pub id: u64,
    /// Whether its commands are left out: always (`None`) or when they draw into such a target.
    pub leave: Vec<Option<Only>>,
    /// The inputs it has bound, as (pass, input).
    pub reads: Vec<(usize, usize)>,
    /// The passes that run at its commands.
    pub before: Vec<usize>,
    pub after: Vec<usize>,
}

impl Anchor {
    /// Whether the pass runs at the `count`th of these commands in a frame.
    pub fn at(&self, count: u32) -> bool {
        self.nth == 0 || self.nth == count
    }
}

impl Program {
    /// Whether a command that draws into `target` (the first colour target, or the depth target when
    /// that is asked for) is left out; a dispatch has none.
    pub fn leaves(&self, target: impl Fn(bool) -> Option<(Format, Option<[usize; 2]>)>) -> bool {
        self.leave.iter().any(|into| match into {
            None => true,
            Some(into) => target(into.format.is_depth())
                .is_some_and(|(format, size)| format == into.format && (into.size.is_none() || size == into.size)),
        })
    }
}

/// A plan file, read.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Plan {
    /// Set by [`Control::offer`]: no two plans of a run have the same.
    pub serial: u64,
    /// `on 0`: the file does nothing.
    pub on: bool,
    /// The file with the Metal source, beside the plan.
    pub source: Option<String>,
    /// What that file holds.
    pub text: Arc<str>,
    pub images: Vec<Image>,
    pub passes: Vec<PassPlan>,
    /// By [`Program::id`].
    pub programs: Vec<Program>,
    /// A bit for the low byte of each program's id: most commands are none of ours.
    low: [u64; 4],
}

/// The formats the file can name, by the names the log has for them.
const FORMATS: [Format; 30] = [
    Format::Rgba8Unorm,
    Format::Rgba8UnormSrgb,
    Format::Bgra8Unorm,
    Format::Bgra8UnormSrgb,
    Format::Rgba16Float,
    Format::Rgba16Unorm,
    Format::Rgba16Snorm,
    Format::Rgba16Uint,
    Format::Rgba32Float,
    Format::Rgba32Uint,
    Format::Rgb10a2Unorm,
    Format::Rg11b10Float,
    Format::Rgb9e5Float,
    Format::Rg32Float,
    Format::Rg32Uint,
    Format::Rg16Float,
    Format::Rg16Unorm,
    Format::Rg16Snorm,
    Format::Rg16Uint,
    Format::Rg8Unorm,
    Format::Rg8Snorm,
    Format::R32Float,
    Format::R32Uint,
    Format::R16Float,
    Format::R16Unorm,
    Format::R16Uint,
    Format::R8Unorm,
    Format::R8Uint,
    Format::D32Float,
    Format::D32FloatS8,
];

fn format(word: &str) -> Result<Format, String> {
    let named = |f: &&Format| format!("{f:?}").eq_ignore_ascii_case(word);
    FORMATS.iter().find(named).copied().ok_or_else(|| format!("no format \"{word}\""))
}

/// `<width>x<height>`.
fn size(word: &str) -> Option<[usize; 2]> {
    let (w, h) = word.split_once('x')?;
    let one = |n: &str| n.parse().ok().filter(|n| (1..=16384).contains(n));
    Some([one(w)?, one(h)?])
}

fn whole(word: &str) -> Option<usize> {
    match word.strip_prefix("0x") {
        Some(hex) => usize::from_str_radix(hex, 16).ok(),
        None => word.parse().ok(),
    }
}

/// The 16 hexadecimal digits a program goes by in the log.
pub fn program_id(word: &str) -> Option<u64> {
    let digits = word.len() == 16 && word.bytes().all(|b| b.is_ascii_hexdigit());
    digits.then(|| u64::from_str_radix(word, 16).ok()).flatten().filter(|&id| id != 0)
}

fn hash(word: Option<&str>) -> Result<u64, String> {
    let word = word.ok_or("a program's hash is missing")?;
    program_id(word).ok_or_else(|| format!("\"{word}\" is no program's hash (16 hexadecimal digits)"))
}

/// `<hash>`, or several with `|` between them: a program and those that may stand in its place.
fn hashes(word: Option<&str>) -> Result<Vec<u64>, String> {
    let mut ids = word.unwrap_or_default().split('|').map(|w| hash(Some(w).filter(|w| !w.is_empty()))).collect::<Result<Vec<_>, _>>()?;
    ids.sort_unstable();
    ids.dedup();
    Ok(ids)
}

/// `r<slot>.<entry>`, `r<slot>`, `o<n>` or `depth`, and `+<bytes>` behind it.
fn place(word: Option<&str>) -> Result<(Place, usize), String> {
    let word = word.ok_or("the place is missing (r<slot>.<entry>, r<slot>, o<n> or depth)")?;
    let parse = || {
        let (at, offset) = match word.split_once('+') {
            Some((at, offset)) => (at, whole(offset)?),
            None => (word, 0),
        };
        let place = if at == "depth" {
            Place::Depth
        } else if let Some(n) = at.strip_prefix('o') {
            Place::Color(n.parse().ok().filter(|&n| n < 8)?)
        } else {
            let slot = |s: &str| s.parse().ok().filter(|&s: &usize| s < 64);
            let at = at.strip_prefix('r')?;
            match at.split_once('.') {
                Some((s, entry)) => Place::Table { slot: slot(s)?, entry: entry.parse().ok().filter(|&e: &usize| e < 1 << 20)? },
                None => Place::Root { slot: slot(at)? },
            }
        };
        Some((place, offset))
    };
    parse().ok_or_else(|| format!("\"{word}\" is no place (r<slot>.<entry>, r<slot>, o<n> or depth)"))
}

/// A pass while its lines are read.
#[derive(Default)]
struct Draft {
    line: usize,
    name: String,
    run: Option<Run>,
    group: Option<[usize; 3]>,
    grid: Option<Grid>,
    blend: Option<Blend>,
    anchor: Option<Anchor>,
    inputs: Vec<Input>,
    textures: Vec<TextureArg>,
    targets: Vec<TargetArg>,
    buffers: Vec<BufferArg>,
    words: Vec<u32>,
    frame_at: Option<usize>,
}

impl Draft {
    /// Room for constants `[at, at + count)`.
    fn room(&mut self, at: usize, count: usize) -> Result<(), String> {
        let end = at.checked_add(count).filter(|&end| end <= MAX_WORDS && count > 0);
        let end = end.ok_or_else(|| format!("constants go from 0 to {}", MAX_WORDS - 1))?;
        if self.words.len() < end {
            self.words.resize(end, 0);
        }
        Ok(())
    }

    fn input(&mut self, programs: Vec<u64>, place: Place, kind: InputKind) -> usize {
        self.inputs.push(Input { programs, place, kind });
        self.inputs.len() - 1
    }

    /// The texture two or three words name: `image <name>`, or `<hash> <place>`.
    fn from<'a>(&mut self, images: &[Image], words: &mut impl Iterator<Item = &'a str>, kind: InputKind) -> Result<Origin, String> {
        let first = words.next();
        if first == Some("image") {
            let name = words.next().ok_or("the image's name is missing")?;
            let at = images.iter().position(|i| i.name == name);
            return at.map(Origin::Image).ok_or_else(|| format!("no image \"{name}\" above this line"));
        }
        let programs = hashes(first)?;
        match place(words.next())? {
            (Place::Root { .. }, _) => Err("a root slot itself holds no texture: r<slot>.<entry>".into()),
            (_, 1..) => Err("a texture has no offset".into()),
            (place, 0) => Ok(Origin::Title(self.input(programs, place, kind))),
        }
    }

    fn line<'a>(&mut self, images: &[Image], key: &str, words: &mut impl Iterator<Item = &'a str>) -> Result<(), String> {
        let index = |word: Option<&str>| {
            let n = word.and_then(whole).filter(|&n| n <= MAX_INDEX);
            n.ok_or_else(|| format!("an index from 0 to {MAX_INDEX} is missing"))
        };
        let three = |words: &mut dyn Iterator<Item = &'a str>| {
            let mut out = [0; 3];
            for n in &mut out {
                *n = words.next().and_then(whole).filter(|&n| (1..=16384).contains(&n)).ok_or("three numbers from 1 on are missing")?;
            }
            Ok::<_, String>(out)
        };
        match key {
            "kernel" => {
                let name = words.next().ok_or("the kernel's name is missing")?;
                self.run = Some(Run::Kernel { name: name.into(), group: [8, 8, 1], grid: Grid::Written(1) });
            }
            "draw" => {
                let first = words.next().ok_or("the fragment function's name is missing")?.to_owned();
                let (vertex, fragment) = match words.next() {
                    Some(fragment) => (Some(first), fragment.to_owned()),
                    None => (None, first),
                };
                self.run = Some(Run::Draw { vertex, fragment, blend: Blend::None });
            }
            "group" => {
                let group = three(words)?;
                if group.iter().product::<usize>() > MAX_GROUP {
                    return Err(format!("a thread group has at most {MAX_GROUP} threads"));
                }
                self.group = Some(group);
            }
            "grid" => {
                let mut words = words.peekable();
                self.grid = Some(match words.peek().and_then(|w| w.strip_prefix("written")) {
                    Some("") => Grid::Written(1),
                    Some(by) => {
                        let by = by.strip_prefix('/').and_then(whole).filter(|n| (1..=64).contains(n));
                        Grid::Written(by.ok_or("written/<1 to 64>")?)
                    }
                    None => Grid::Fixed(three(&mut words)?),
                });
                if matches!(self.grid, Some(Grid::Written(_))) {
                    words.next();
                }
            }
            "blend" => {
                self.blend = Some(match words.next() {
                    Some("none") => Blend::None,
                    Some("add") => Blend::Add,
                    Some("over") => Blend::Over,
                    Some("multiply") => Blend::Multiply,
                    _ => return Err("none, add, over or multiply".into()),
                });
            }
            "before" | "after" => {
                if self.anchor.is_some() {
                    return Err("the pass has its place already".into());
                }
                let programs = hashes(words.next())?;
                let nth = match words.next() {
                    Some("each") => 0,
                    Some(n) => n.parse().ok().filter(|&n| n > 0).ok_or("which of its commands is counted from 1")?,
                    None => 1,
                };
                let side = if key == "before" { Side::Before } else { Side::After };
                self.anchor = Some(Anchor { programs, side, nth });
            }
            "texture" => {
                let index = index(words.next())?;
                if self.textures.iter().any(|t| t.index == index) {
                    return Err(format!("texture {index} twice"));
                }
                let write = match words.next() {
                    Some("read") => false,
                    Some("write") => true,
                    _ => return Err("read or write".into()),
                };
                let from = self.from(images, words, if write { InputKind::Write } else { InputKind::Read })?;
                let when = match (words.next(), from) {
                    (None, _) => None,
                    (Some(key @ ("if" | "unless")), Origin::Title(_)) => {
                        let word = words.next().and_then(whole).filter(|&word| word < MAX_WORDS);
                        Some(When { word: word.ok_or("which word of the constants?")?, set: key == "if" })
                    }
                    _ => return Err("if <word> or unless <word>, for a texture of the title's".into()),
                };
                self.textures.push(TextureArg { index, write, when, from });
            }
            "target" => {
                let index = index(words.next())?;
                if index > 7 || self.targets.iter().any(|t| t.index == index) {
                    return Err("each target from 0 to 7 once".into());
                }
                let from = self.from(images, words, InputKind::Target)?;
                if let Origin::Title(i) = from
                    && self.inputs[i].place == Place::Depth
                {
                    return Err("a depth target cannot be drawn into".into());
                }
                let load = match words.next() {
                    None | Some("load") => Load::Load,
                    Some("any") => Load::Any,
                    Some("clear") => Load::Clear,
                    Some(_) => return Err("load, any or clear".into()),
                };
                self.targets.push(TargetArg { index, from, load });
            }
            "buffer" => {
                let index = index(words.next())?;
                if index == 0 || self.buffers.iter().any(|b| b.index == index) {
                    return Err("buffer 0 is the constants', and each other is given once".into());
                }
                let programs = hashes(words.next())?;
                let (place, offset) = place(words.next())?;
                let bytes = words.next().map(|w| whole(w).ok_or("how many bytes")).transpose()?;
                let bytes = match place {
                    Place::Table { .. } => bytes.unwrap_or(0),
                    Place::Root { .. } => bytes.filter(|&n| n > 0).ok_or("a root slot's buffer needs its bytes: r<slot> <bytes>")?,
                    _ => return Err("a target is no buffer".into()),
                };
                let input = self.input(programs, place, InputKind::Buffer { offset, bytes });
                self.buffers.push(BufferArg { index, input });
            }
            "number" | "integer" => {
                let at = words.next().and_then(whole).ok_or("where in the constants?")?;
                let mut values = Vec::new();
                for word in words.by_ref() {
                    let value = if key == "number" {
                        word.parse::<f32>().ok().filter(|n| n.is_finite()).map(f32::to_bits)
                    } else {
                        whole(word).and_then(|n| u32::try_from(n).ok()).or_else(|| word.parse::<i32>().ok().map(|n| n as u32))
                    };
                    values.push(value.ok_or_else(|| format!("\"{word}\" is no {key}"))?);
                }
                self.room(at, values.len())?;
                self.words[at..at + values.len()].copy_from_slice(&values);
            }
            "frame" => {
                let at = words.next().and_then(whole).ok_or("where in the constants?")?;
                self.room(at, 1)?;
                self.frame_at = Some(at);
            }
            "words" => {
                let mut n = || words.next().and_then(whole).ok_or("where in the constants, and how many?");
                let (at, count) = (n()?, n()?);
                self.room(at, count)?;
                let programs = hashes(words.next())?;
                let (place, offset) = place(words.next())?;
                if matches!(place, Place::Color(_) | Place::Depth) {
                    return Err("a target has no constants".into());
                }
                if offset % 4 != 0 {
                    return Err("words start at a multiple of 4 bytes".into());
                }
                self.input(programs, place, InputKind::Words { at, count, offset });
            }
            _ => return Err(format!("\"{key}\" is nothing a plan has")),
        }
        Ok(())
    }

    fn finish(self) -> Result<PassPlan, String> {
        let name = self.name;
        let wrong = |what: &str| format!("pass {name}: {what}");
        let anchor = self.anchor.ok_or_else(|| wrong("no place in the frame (before or after)"))?;
        let mut run = self.run.ok_or_else(|| wrong("no function (kernel or draw)"))?;
        if self.textures.iter().any(|t| t.when.is_some_and(|w| w.word >= self.words.len())) {
            return Err(wrong("if and unless ask a word the constants do not have"));
        }
        match &mut run {
            Run::Kernel { group, grid, .. } => {
                if self.blend.is_some() || !self.targets.is_empty() {
                    return Err(wrong("blend and target are for draw"));
                }
                if !self.textures.iter().any(|t| t.write) {
                    return Err(wrong("a kernel that writes no texture"));
                }
                *group = self.group.unwrap_or(*group);
                *grid = self.grid.unwrap_or(*grid);
            }
            Run::Draw { blend, .. } => {
                if self.group.is_some() || self.grid.is_some() || self.textures.iter().any(|t| t.write) {
                    return Err(wrong("group, grid and textures to write are for a kernel"));
                }
                if self.targets.is_empty() {
                    return Err(wrong("a draw without a target"));
                }
                *blend = self.blend.unwrap_or(*blend);
            }
        }
        Ok(PassPlan {
            name,
            run,
            anchor,
            inputs: self.inputs,
            textures: self.textures,
            targets: self.targets,
            buffers: self.buffers,
            words: self.words,
            frame_at: self.frame_at,
        })
    }
}

impl Plan {
    /// Reads a plan file: the plan, or what is wrong with it, by line.
    pub fn parse(text: &str) -> Result<Plan, String> {
        let mut plan = Plan { on: true, ..Plan::default() };
        let mut leave: Vec<(u64, Option<Only>)> = Vec::new();
        let mut open: Option<Draft> = None;
        let close = |open: &mut Option<Draft>, passes: &mut Vec<PassPlan>| match open.take() {
            Some(draft) => {
                let line = draft.line;
                passes.push(draft.finish().map_err(|e| format!("line {line}: {e}"))?);
                Ok::<_, String>(())
            }
            None => Ok(()),
        };
        for (n, line) in text.lines().enumerate() {
            let line = line.split('#').next().unwrap_or("").trim_start_matches('\u{feff}');
            let mut words = line.split_whitespace();
            let Some(key) = words.next() else { continue };
            let read = (|| {
                match key {
                    "on" => {
                        plan.on = match words.next() {
                            Some("1") => true,
                            Some("0") => false,
                            _ => return Err("1 or 0".to_owned()),
                        }
                    }
                    "source" => {
                        let name = words.next().filter(|n| !n.contains(['/', '\\', ':']) && *n != "..");
                        plan.source = Some(name.ok_or("the name of a file beside this one")?.to_owned());
                    }
                    "image" => {
                        let name = words.next().ok_or("the image's name is missing")?.to_owned();
                        if plan.images.iter().any(|i| i.name == name) {
                            return Err(format!("image {name} twice"));
                        }
                        let format = format(words.next().unwrap_or(""))?;
                        if format.is_depth() {
                            return Err("an image has a colour format".into());
                        }
                        let size = words.next().and_then(size).ok_or("the image's size is missing (<width>x<height>)")?;
                        plan.images.push(Image { name, format, size });
                    }
                    "leave" => {
                        let (mut ids, mut into) = (Vec::new(), None);
                        while let Some(word) = words.next() {
                            if word == "into" {
                                let format = format(words.next().unwrap_or(""))?;
                                let size = words.next().map(|w| size(w).ok_or("a size is <width>x<height>")).transpose()?;
                                into = Some(Only { format, size });
                            } else {
                                ids.push(hash(Some(word))?);
                            }
                        }
                        if ids.is_empty() {
                            return Err("no program to leave out".into());
                        }
                        leave.extend(ids.into_iter().map(|id| (id, into)));
                    }
                    "pass" => {
                        close(&mut open, &mut plan.passes)?;
                        let name = words.next().ok_or("the pass's name is missing")?.to_owned();
                        if plan.passes.iter().any(|p| p.name == name) {
                            return Err(format!("pass {name} twice"));
                        }
                        if plan.passes.len() == MAX_PASSES {
                            return Err(format!("at most {MAX_PASSES} passes"));
                        }
                        open = Some(Draft { line: n + 1, name, ..Draft::default() });
                    }
                    _ => match &mut open {
                        Some(pass) => pass.line(&plan.images, key, &mut words)?,
                        None => return Err(format!("\"{key}\" is nothing a plan has outside a pass")),
                    },
                }
                match words.next() {
                    Some(more) => Err(format!("\"{more}\" is too much")),
                    None => Ok(()),
                }
            })();
            read.map_err(|e| if e.starts_with("line ") { e } else { format!("line {}: {e}", n + 1) })?;
        }
        close(&mut open, &mut plan.passes)?;
        if plan.source.is_none() && !plan.passes.is_empty() {
            return Err("a pass needs \"source <file>\"".into());
        }
        plan.index(leave);
        Ok(plan)
    }

    fn index(&mut self, leave: Vec<(u64, Option<Only>)>) {
        let mut programs = std::collections::BTreeMap::<u64, Program>::new();
        fn of(programs: &mut std::collections::BTreeMap<u64, Program>, id: u64) -> &mut Program {
            programs.entry(id).or_insert_with(|| Program { id, ..Program::default() })
        }
        for (id, only) in leave {
            of(&mut programs, id).leave.push(only);
        }
        for (p, pass) in self.passes.iter().enumerate() {
            for (i, input) in pass.inputs.iter().enumerate() {
                for &id in &input.programs {
                    of(&mut programs, id).reads.push((p, i));
                }
            }
            for &id in &pass.anchor.programs {
                let at = of(&mut programs, id);
                match pass.anchor.side {
                    Side::Before => at.before.push(p),
                    Side::After => at.after.push(p),
                }
            }
        }
        self.programs = programs.into_values().collect();
        for p in &self.programs {
            self.low[(p.id >> 6 & 3) as usize] |= 1 << (p.id & 63);
        }
    }

    /// What the plan wants of program `id`, as an index into [`Self::programs`].
    #[inline]
    pub fn find(&self, id: u64) -> Option<usize> {
        if self.low[(id >> 6 & 3) as usize] >> (id & 63) & 1 == 0 {
            return None;
        }
        self.programs.binary_search_by_key(&id, |p| p.id).ok()
    }

    /// Whether the passes take the same things at the same places as `other`'s: what was found for
    /// one then serves the other, which differs in numbers.
    pub fn same_inputs(&self, other: &Plan) -> bool {
        let shape = |p: &Plan| p.passes.iter().map(|p| (p.anchor.clone(), p.inputs.clone())).collect::<Vec<_>>();
        shape(self) == shape(other)
    }
}

/// A pass of ours with what it takes, ready to encode.
pub struct OwnPass<B: GraphicsBackend + ?Sized> {
    pub plan: &'static Plan,
    /// Which of its passes.
    pub pass: usize,
    /// By [`PassPlan::textures`] and [`PassPlan::targets`]: the title's, `None` for our own.
    pub textures: Vec<Option<Rc<B::Texture>>>,
    pub targets: Vec<Option<Rc<B::Texture>>>,
    /// By [`PassPlan::buffers`]: the pool buffer, and the address in it.
    pub buffers: Vec<(Rc<B::Buffer>, *const u8)>,
    pub words: Vec<u32>,
}

impl<B: GraphicsBackend + ?Sized> OwnPass<B> {
    pub fn what(&self) -> &'static PassPlan {
        &self.plan.passes[self.pass]
    }

    /// The constants for a function that reads `bytes` of them: the plan's, and zeros for the words it
    /// says nothing about. Its struct is often longer than what the plan fills (an unused row of lamps),
    /// and Metal wants all of it bound. `None`: more than the file can have.
    pub fn constants(&self, bytes: usize) -> Option<std::borrow::Cow<'_, [u32]>> {
        padded(&self.words, bytes)
    }
}

fn padded(words: &[u32], bytes: usize) -> Option<std::borrow::Cow<'_, [u32]>> {
    let need = bytes.div_ceil(4);
    if need > MAX_WORDS {
        return None;
    }
    if need <= words.len() {
        return Some(words.into());
    }
    let mut all = words.to_vec();
    all.resize(need, 0);
    Some(all.into())
}

/// How far a plan is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Phase {
    /// No plan, or one that failed and waits.
    Idle = 0,
    /// The title does all its work; passes are put together and checked, not run.
    Watch = 1,
    /// The listed work is left out, and ours runs.
    Run = 2,
}

/// Frames without every pass after which the title has its work back.
const PATIENCE: u32 = 4;
/// Frames of watching after which the log says what is missing.
const SAY_AFTER: u32 = 120;
/// The shortest and the longest wait after a failure, in frames, and how many are allowed.
const WAIT: (u32, u32) = (16, 2048);
const FAILURES: u32 = 8;
/// Good frames in a row before ours runs again after an input was missing: after the first time, and at
/// most. They double each time.
const SETTLE: (u32, u32) = (8, 512);
/// Frames in use without a missing input after which the times before are forgotten.
const FORGIVEN: u32 = 1024;

/// The part of [`Control`] only the thread that presents changes.
#[derive(Debug, Default)]
struct Steps {
    missed: u32,
    watched: u32,
    /// The log has that the plan is in use.
    said: bool,
    wait: u32,
    failures: u32,
    /// Times an input was missing while the title's work was left out.
    losses: u32,
    /// Good frames in a row: watching, those before ours may run; in use, those since it does.
    good: u32,
}

impl Steps {
    /// How many good frames in a row ours waits for.
    fn settle(&self) -> u32 {
        match self.losses {
            0 => 1,
            n => (SETTLE.0 << (n - 1).min(16)).min(SETTLE.1),
        }
    }
}

/// The plan in use, and whether the title's work may be left out. Read by the threads that record,
/// told by the thread that submits, stepped once a frame.
pub struct Control {
    plan: AtomicPtr<Plan>,
    phase: AtomicU8,
    frame: AtomicU64,
    /// A bit for each pass that was found good, or ran, since they were last all there.
    good: AtomicU32,
    failed: AtomicBool,
    /// A pass whose place came did not find what it takes.
    lost: AtomicBool,
    /// Commands left out so far.
    left: AtomicU64,
    news: AtomicBool,
    next: Mutex<Option<&'static Plan>>,
    steps: Mutex<Steps>,
    /// Why a pass could not be put together the last time.
    missing: Mutex<String>,
}

pub static CONTROL: Control = Control::new();

fn held<T>(lock: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Default for Control {
    fn default() -> Self {
        Self::new()
    }
}

impl Control {
    pub const fn new() -> Self {
        Control {
            plan: AtomicPtr::new(std::ptr::null_mut()),
            phase: AtomicU8::new(0),
            frame: AtomicU64::new(0),
            good: AtomicU32::new(0),
            failed: AtomicBool::new(false),
            lost: AtomicBool::new(false),
            left: AtomicU64::new(0),
            news: AtomicBool::new(false),
            next: Mutex::new(None),
            steps: Mutex::new(Steps { missed: 0, watched: 0, said: false, wait: 0, failures: 0, losses: 0, good: 0 }),
            missing: Mutex::new(String::new()),
        }
    }

    /// Takes `plan` from the next frame on (`None`: none). A plan is kept for the run, some
    /// kilobytes for each change of the file: recorded commands name it without counting.
    pub fn offer(&self, plan: Option<Plan>) {
        static SERIAL: AtomicU64 = AtomicU64::new(1);
        let plan = plan.map(|mut plan| {
            plan.serial = SERIAL.fetch_add(1, Relaxed);
            &*Box::leak(Box::new(plan))
        });
        *held(&self.next) = plan;
        self.news.store(true, Release);
    }

    pub fn phase(&self) -> Phase {
        match self.phase.load(Acquire) {
            0 => Phase::Idle,
            1 => Phase::Watch,
            _ => Phase::Run,
        }
    }

    /// The plan, while it watches or runs, and which of the two.
    #[inline]
    pub fn plan(&self) -> Option<(&'static Plan, Phase)> {
        let phase = self.phase();
        if phase == Phase::Idle {
            return None;
        }
        // SAFETY: null, or a plan that is never freed.
        unsafe { self.plan.load(Acquire).as_ref() }.map(|plan| (plan, phase))
    }

    /// The number of the frame the title records now.
    pub fn frame(&self) -> u64 {
        self.frame.load(Relaxed)
    }

    pub fn left_out(&self) {
        self.left.fetch_add(1, Relaxed);
    }

    pub fn left(&self) -> u64 {
        self.left.load(Relaxed)
    }

    /// Pass `pass` was found good, or was handed to the backend.
    pub fn good(&self, pass: usize) {
        self.good.fetch_or(1 << pass, Relaxed);
    }

    /// A pass whose place came could not be put together from this frame's things, or did not pass its
    /// check: `why`. The title has its work back from the next frame it records.
    pub fn missing(&self, why: String) {
        *held(&self.missing) = why;
        self.lost.store(true, Release);
    }

    /// A pass that was to run did not: `why`. The title has its work back from the next frame on.
    pub fn failed(&self, why: String) {
        *held(&self.missing) = why;
        self.failed.store(true, Release);
    }

    /// The title presented frame `frame`. What there is to say comes back for the log.
    pub fn presented(&self, frame: u64) -> Option<String> {
        self.frame.store(frame, Relaxed);
        let good = self.good.load(Relaxed);
        let failed = self.failed.swap(false, Acquire);
        let lost = self.lost.swap(false, Acquire);
        let mut steps = held(&self.steps);
        if self.news.swap(false, Acquire) {
            let plan = *held(&self.next);
            // SAFETY: as in `plan`.
            let old = unsafe { self.plan.load(Acquire).as_ref() };
            let usable = plan.filter(|p| p.on);
            // Other numbers for the same passes: ours go on without a frame of the title's.
            let running = self.phase() == Phase::Run
                && !failed
                && usable.zip(old).is_some_and(|(new, old)| new.same_inputs(old) && new.text == old.text && new.images == old.images);
            *steps = Steps::default();
            self.good.store(0, Relaxed);
            held(&self.missing).clear();
            self.plan.store(plan.map_or(std::ptr::null_mut(), |p| std::ptr::from_ref(p).cast_mut()), Release);
            let phase = match usable {
                None => Phase::Idle,
                Some(p) if p.passes.is_empty() || running => Phase::Run,
                Some(_) => Phase::Watch,
            };
            self.phase.store(phase as u8, Release);
            return Some(match plan {
                None => "no plan: the title draws as it does without one".into(),
                Some(p) if !p.on => "the plan says off".into(),
                Some(p) => format!(
                    "plan {}: {} programs left out, {} passes of ours, {}",
                    p.serial,
                    p.programs.iter().filter(|p| !p.leave.is_empty()).count(),
                    p.passes.len(),
                    if phase == Phase::Run { "in use" } else { "first looking for what the passes take" },
                ),
            });
        }
        // SAFETY: as in `plan`.
        let plan = unsafe { self.plan.load(Acquire).as_ref() }.filter(|p| p.on)?;
        let all = (1u32 << plan.passes.len()) - 1;
        // The passes of one frame are heard of over two when a present falls between them, so they
        // are gathered until all are there, and forgotten after a while.
        let complete = good & all == all;
        let forget = || self.good.store(0, Relaxed);
        if complete || failed {
            forget();
        }
        let enter = |phase: Phase| self.phase.store(phase as u8, Release);
        match self.phase() {
            Phase::Run if all == 0 => None,
            Phase::Run if failed => {
                steps.failures += 1;
                (steps.missed, steps.watched, steps.good) = (0, 0, 0);
                enter(Phase::Idle);
                let why = held(&self.missing).clone();
                if steps.failures > FAILURES {
                    return Some(format!("off until the file changes, after {FAILURES} failures: {why}"));
                }
                steps.wait = (WAIT.0 << (steps.failures - 1)).min(WAIT.1);
                Some(format!("the title has its work back for {} frames: {why}", steps.wait))
            }
            Phase::Run if lost => {
                steps.losses = steps.losses.saturating_add(1);
                (steps.missed, steps.watched, steps.good) = (0, 0, 0);
                forget();
                enter(Phase::Watch);
                let why = held(&self.missing).clone();
                Some(format!("the title has its work back until {} frames in a row are good: {why}", steps.settle()))
            }
            Phase::Run if complete => {
                steps.missed = 0;
                steps.good = steps.good.saturating_add(1);
                if steps.good >= FORGIVEN {
                    steps.losses = 0;
                }
                None
            }
            Phase::Run => {
                steps.missed += 1;
                if steps.missed < PATIENCE {
                    return None;
                }
                (steps.missed, steps.watched, steps.good) = (0, 0, 0);
                forget();
                enter(Phase::Watch);
                None
            }
            Phase::Watch if complete && !lost => {
                steps.missed = 0;
                steps.good += 1;
                if steps.good < steps.settle() {
                    return None;
                }
                steps.good = 0;
                enter(Phase::Run);
                (!std::mem::replace(&mut steps.said, true))
                    .then(|| format!("plan {}: every pass found what it takes; in use from frame {frame}", plan.serial))
            }
            Phase::Watch => {
                steps.watched = steps.watched.saturating_add(1);
                steps.missed += 1;
                if lost || steps.missed >= PATIENCE {
                    (steps.missed, steps.good) = (0, 0);
                    forget();
                }
                if steps.watched != SAY_AFTER {
                    return None;
                }
                let mut names = plan.passes.iter().enumerate().filter(|(i, _)| good >> i & 1 == 0).map(|(_, p)| &*p.name);
                let name = names.next().unwrap_or_default();
                let why = held(&self.missing).clone();
                let why = if why.is_empty() { "the command it waits for has not come".to_owned() } else { why };
                Some(format!("not in use, the title does its own work: pass {name}: {why}"))
            }
            Phase::Idle if steps.failures > FAILURES => None,
            Phase::Idle => {
                steps.wait = steps.wait.saturating_sub(1);
                if steps.wait == 0 {
                    enter(Phase::Watch);
                }
                None
            }
        }
    }
}

/// When a file was last written and how long it is; `None`: there is none.
type Stamp = Option<(std::time::SystemTime, u64)>;

/// The plan file and its source as they were last read.
#[derive(Debug, Default)]
pub struct Files {
    folder: std::path::PathBuf,
    source: Option<String>,
    /// Both at the last look, and when they were read.
    seen: Option<[Stamp; 2]>,
    read: Option<[Stamp; 2]>,
}

/// A plan, or what is wrong with it or its source; `None`: there is no plan file.
pub type News = Option<Result<Plan, String>>;

/// Neither file is ever longer.
const LONGEST: u64 = 4 << 20;

impl Files {
    pub fn new(folder: std::path::PathBuf) -> Self {
        Files { folder, ..Files::default() }
    }

    fn stamps(&self) -> [Stamp; 2] {
        let of = |name: &str| {
            let is = std::fs::metadata(self.folder.join(name)).ok()?;
            Some((is.modified().ok()?, is.len()))
        };
        [of(PLAN_FILE), self.source.as_deref().and_then(of)]
    }

    /// Two looks at the files' times. `Some` when they changed since they were read and stand as they
    /// did at the last look (half of a copy is not read), or at the first look of all.
    pub fn look(&mut self) -> Option<News> {
        let now = self.stamps();
        let still = self.seen.is_none_or(|seen| seen == now);
        self.seen = Some(now);
        if !still || self.read == Some(now) || (self.read.is_none() && now[0].is_none()) {
            return None;
        }
        let news = now[0].map(|_| self.load());
        // The source's name may be another now.
        let now = self.stamps();
        (self.seen, self.read) = (Some(now), Some(now));
        Some(news)
    }

    fn load(&mut self) -> Result<Plan, String> {
        let text = |name: &str| {
            let path = self.folder.join(name);
            let long = std::fs::metadata(&path).map_err(|e| format!("{name}: {e}"))?.len();
            if long > LONGEST {
                return Err(format!("{name}: longer than {LONGEST} bytes"));
            }
            std::fs::read_to_string(&path).map_err(|e| format!("{name}: {e}"))
        };
        let plan = Plan::parse(&text(PLAN_FILE)?).map_err(|e| format!("{PLAN_FILE}, {e}"));
        let named = plan.as_ref().ok().and_then(|p| p.source.clone());
        let source = named.as_deref().map(text).transpose();
        // A plan that cannot be read names no source: the one before is still looked at.
        self.source = named.or(self.source.take());
        Ok(Plan { text: source?.unwrap_or_default().into(), ..plan? })
    }
}

#[cfg(test)]
#[path = "own_light_tests.rs"]
mod tests;
