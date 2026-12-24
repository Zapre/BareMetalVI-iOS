//! `BAREMETAL_TRACE_BLACK=1` or `=<microseconds>[,<names file>]` (diagnostics, off by default): which
//! textures of the picture's materials can only give black or a wrong colour because of what this host
//! did with them, for any surface.
//!
//! Skin, clothes and things around the player turn black for a while and come back, and a picture does not
//! say why. This looks, after the title's work of a picture was encoded, at the draws of the main scene's
//! materials and at those that compose a texture for them ([`part_of`]), and at each texture both their
//! stages sample: those of its bound tables, those at indices in the draw's buffers ([`StageTextureIndex`],
//! also the `wide` ones), and those further away ([`TextureWords`]). The mesh stage counts: a road is
//! multiplied by a colour its mesh program reads. For each it asks what the heap entry shows ([`Why`]).
//!
//! A line is written when a texture has been in such a state for [`TOLD_AFTER`] pictures, and one when that
//! ended, with what ended it: at most [`LINES`] a second for people's draws and as many for the others. A draw
//! that composes a texture runs once, and what it read stays in the result: its line is written at once.
//! Every [`SUMMARY`] a line counts them by reason, says how much was looked at, how many sampled indices nobody
//! can follow, and what the trace cost; and when nothing was wrong, it says that, and what it could not see:
//! what compute programs read is not looked at.
//!
//! What the chip writes (skin and clothes are composed there) has no memory to be compared with. Its smallest
//! level is read: black after it had a colour is told, black from the start is counted, as a mask may be.
//!
//! At the owner's mark ([`baremetal_core::owner_mark`]: both sticks held in for a second) it writes what was
//! wrong in the [`BEFORE`] before, told or not, and then for [`WINDOW`] every texture of the people's and the near draws,
//! three times.
//!
//! Its cost while on: going through the draws (0.5-0.7 ms for 10,000 on the PC), and at most [`BUDGET`] a picture ([`WHOLE`] for the three pictures a mark tells of), then it goes on
//! with the next draw in the next picture, people's draws and the others each in a round of their own ([`Round`]). It reads title memory and the shared host textures with the
//! processor, and waits for nothing. Unset, the lists that ran are not kept and nothing here runs.

use super::*;
use crate::native::list::{Root, Targets, TextureWords};
use baremetal_backend::resources::Format;
use std::collections::VecDeque;
use std::fmt::Write;
use std::time::{Duration, Instant};

/// What the trace may take of a picture.
const BUDGET: Duration = Duration::from_micros(400);
/// The same for the three pictures of a mark whose draws are told, all of them.
const WHOLE: Duration = Duration::from_millis(20);
const LINES: u32 = 4;
const SUMMARY: Duration = Duration::from_secs(10);
/// Pictures a state lasts before it has a line of its own: a texture made in the last picture is often
/// filled for the next one.
const TOLD_AFTER: u32 = 3;
/// Draws whose textures are taken for known at a time.
const KNOWN_DRAWS: usize = 1 << 16;
/// Before the owner's mark: the time it takes to see a thing, and to hold the sticks.
const BEFORE: Duration = Duration::from_secs(15);
const WINDOW: Duration = Duration::from_secs(3);
/// Lines of one of the three tellings of a mark, and of what was before it.
const MARK_LINES: usize = 40;
/// Draws among which those lines are chosen.
const MARK_DRAWS: usize = 4096;
/// What is kept of the time before a mark.
const LATELY: usize = 256;
/// Pictures for which the textures a draw with the same arguments names are taken for known.
const KNOWN: u64 = 16;
/// A texture is looked at whole again after this long when nothing says it changed.
const LOOK: Duration = Duration::from_secs(1);
/// Host textures read a picture.
const READS: u32 = 32;
/// Pictures without a draw of it after which a texture is forgotten.
const GONE: u64 = 300;
/// The title's main pass writes at least this many targets a draw.
const COLOURS: usize = 4;
/// A texture with a level this wide on the host belongs to a thing near the camera (guess: the title
/// loads its fine levels by nearness).
const NEAR: u32 = 512;

/// Why a sampled texture can only give black, or a colour that is not its own.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
enum Why {
    /// Another placement covers its memory: its entries were emptied and stay so until the title
    /// places or copies it again, or the scan before a submission finds that a draw names it.
    Emptied,
    /// Given up for room; it is made again once somebody asks for it.
    GivenUp,
    /// Its address belongs to another description now, and the host has none for this one.
    Taken,
    /// Its memory is not mapped: the title took it away (its loading does with what it holds in reserve).
    Unmapped,
    /// Never made: nobody asked for it.
    NotMade,
    /// The host has it, and the entry does not show it.
    NotShown,
    /// The entry shows another texture than the title's record names.
    Other,
    /// The entry shows the host texture that was here before.
    Old,
    /// Made, and not filled from memory yet.
    Unfilled,
    /// Filled with zeros, while its memory holds something now.
    Behind,
    /// Its smallest level is black on the host, while its memory holds something.
    Lost,
    /// The finest level its view shows was left at zero, while memory has it.
    FineBehind,
    /// Black on the host and zeros in the title's memory, but not black when it was looked at before.
    WentDark,
    /// Black on the host and zeros in memory: as the title has it (a mask of nothing, mostly).
    TitleZeros,
    /// Written on the chip, and black now, which it was not when it was looked at before.
    ChipDark,
    /// Written on the chip and black as long as it is known: a mask of nothing, or composed from nothing.
    ChipZeros,
}

/// Who a [`Why`] is put down to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Whose {
    Host,
    Title,
    Chip,
}

const WHYS: [(Why, &str); 16] = [
    (Why::Emptied, "emptied_as_covered"),
    (Why::GivenUp, "given_up"),
    (Why::Taken, "address_taken"),
    (Why::Unmapped, "memory_unmapped"),
    (Why::NotMade, "never_made"),
    (Why::NotShown, "entry_empty"),
    (Why::Other, "other_texture"),
    (Why::Old, "old_texture"),
    (Why::Unfilled, "unfilled"),
    (Why::Behind, "zeros_memory_has_more"),
    (Why::Lost, "black_memory_has_more"),
    (Why::FineBehind, "fine_level_behind"),
    (Why::WentDark, "went_dark"),
    (Why::TitleZeros, "zeros_as_the_title"),
    (Why::ChipDark, "chip_written_went_dark"),
    (Why::ChipZeros, "chip_written_black"),
];

impl Why {
    fn text(self) -> &'static str {
        WHYS[self as usize].1
    }

    /// This host's bookkeeping, the title's own memory, or what the chip wrote.
    fn whose(self) -> Whose {
        match self {
            Why::Unmapped | Why::WentDark | Why::TitleZeros => Whose::Title,
            Why::ChipDark | Why::ChipZeros => Whose::Chip,
            _ => Whose::Host,
        }
    }

    fn ours(self) -> bool {
        self.whose() == Whose::Host
    }

    /// Whether it is no more than a number in the count: a mask of nothing is so all the time.
    fn quiet(self) -> bool {
        matches!(self, Why::TitleZeros | Why::ChipZeros)
    }
}

/// How a texture stands that an entry's record names.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Stand {
    key: usize,
    record: [u8; 12],
    why: Option<Why>,
    /// What tells one filling of it from another.
    serial: u64,
    uploads: u64,
    /// Its address in title memory.
    address: u64,
    size: (u32, u32),
    format: u32,
    dropped: usize,
    /// Whether another placement covers it.
    covered: bool,
}

impl Stand {
    fn text(&self) -> String {
        format!(
            "key={:#x} address={:#x} {}x{} format={} dropped={} uploads={} covered={}",
            self.key, self.address, self.size.0, self.size.1, self.format, self.dropped, self.uploads, if self.covered { "yes" } else { "no" },
        )
    }

    /// What ended the state `before` had, `self` being how it stands now.
    fn ended(&self, before: &Stand) -> &'static str {
        if self.record != before.record {
            return if self.key == before.key { "the title wrote its record again" } else { "the title wrote another texture's record" };
        }
        match self.why {
            Some(_) => "it went on as another reason",
            None if self.serial != before.serial => "made again and filled",
            None if self.uploads != before.uploads => "filled from memory",
            None => "its entry shows it again",
        }
    }
}

/// What a program draws, by its name in the names file.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Surface {
    Person,
    Vehicle,
    Plant,
    Ground,
    Thing,
    /// Its hash is not in the file, or there is none.
    Unknown,
}

fn surface(name: Option<&str>) -> Surface {
    let Some(name) = name else { return Surface::Unknown };
    let has = |words: &[&str]| words.iter().any(|w| name.contains(w));
    if has(&["Ped", "Skin", "SKIN", "Hair", "HAIR", "Cloth", "Eye"]) {
        Surface::Person
    } else if has(&["Vehicle"]) {
        Surface::Vehicle
    } else if has(&["Foliage", "Grass", "Tree"]) {
        Surface::Plant
    } else if has(&["Terrain", "Ground"]) {
        Surface::Ground
    } else {
        Surface::Thing
    }
}

/// Where a draw takes a texture from: its pixel stage, or its mesh or vertex stage.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum From {
    Table(u8, u32),
    /// An index in a buffer, at this offset of the material's block.
    Index(u32),
    /// One further away ([`TextureWords`]).
    Word,
    MeshTable(u8, u32),
    MeshIndex(u32),
    MeshWord,
}

impl From {
    /// Whether it is bound in a table: there are the title's shadow maps and other targets too.
    fn bound(self) -> bool {
        matches!(self, From::Table(..) | From::MeshTable(..))
    }
}

struct Program {
    /// Its name as the host has it: the mesh shader's hash.
    name: Box<str>,
    pixel: Option<Box<str>>,
    /// Its pixel shader's name.
    called: Option<Box<str>>,
    surface: Surface,
    /// Samples whose index nobody follows.
    lost: u32,
}

impl Program {
    fn text(&self) -> String {
        let pixel = self.pixel.as_deref().unwrap_or("?");
        format!("program=\"{} pixel {pixel}\" surface={:?} name={}", self.name, self.surface, self.called.as_deref().unwrap_or("?"))
    }
}

/// A texture the materials drew, by its heap entry.
struct Spot {
    now: Stand,
    /// How it stood when it was last right, and the picture.
    good: Option<u64>,
    /// Since when it stands as `now.why` says, and the pictures it was drawn so.
    since: (u64, Instant),
    pictures: u32,
    seen: u64,
    /// The summary it was last counted for.
    summary: u64,
    /// Its line was written, or there was no room for it.
    told: bool,
    /// Its smallest level had a colour once.
    lit: bool,
    look: Option<(u64, u64, Instant, Option<Why>)>,
    /// The work that last sampled it.
    work: Option<u64>,
    program: u32,
    from: From,
}

/// The textures of draws with the same pipeline and arguments.
struct Known {
    until: u64,
    /// The last picture its textures were looked at in.
    seen: u64,
    named: Box<[(u32, From)]>,
}

/// What was counted since the last summary.
#[derive(Default)]
struct Counts {
    pictures: u32,
    draws: u64,
    looked: u64,
    people: u64,
    textures: u64,
    lost: u64,
    reads: u64,
    under_work: u64,
    /// Entries whose record the title wrote again before they were looked at.
    rewritten: u64,
    /// By reason: textures and the pictures they were drawn so.
    why: [(u64, u64); WHYS.len()],
    spent: Duration,
    longest: Duration,
    left_out: u64,
    /// Indices a draw names whose entry holds no texture.
    nothing: u64,
    /// Draws that compose a texture.
    composing: u64,
}

/// Draws looked at in turn: as many as there is time for, the next picture goes on after them.
#[derive(Default)]
struct Round {
    /// The draws of this picture so far, the one it begins to look at, and the one it stopped at.
    ordinal: u64,
    start: u64,
    stopped: Option<u64>,
    spent: Duration,
}

impl Round {
    /// Whether it is this draw's turn, and there is time `left` for it.
    fn takes(&mut self, left: impl FnOnce() -> bool) -> bool {
        self.ordinal += 1;
        if self.ordinal <= self.start || self.stopped.is_some() {
            return false;
        }
        let left = left();
        if !left {
            self.stopped = Some(self.ordinal - 1);
        }
        left
    }

    fn turn(&mut self) {
        let start = self.stopped.take().filter(|&s| s < self.ordinal).unwrap_or(0);
        *self = Self { start, ..Self::default() };
    }
}

/// A draw to be told of at a mark.
struct Telling<'a, B: GraphicsBackend> {
    /// Whether something of it is wrong, whether it is a person's, and its largest texture's size.
    rank: (bool, bool, u32),
    program: u32,
    named: Box<[(u32, From)]>,
    heap: &'a Rc<NativeHeap<B>>,
    binding: &'a Binding,
    root: &'a [Option<Root<B>>],
}

/// All the trace keeps between pumps.
#[derive(Default)]
struct Trace {
    names: Option<HashMap<Box<str>, Box<str>>>,
    programs: Vec<Program>,
    numbers: HashMap<usize, (u32, u64)>,
    known: HashMap<u64, Known>,
    spots: HashMap<(u64, usize), Spot>,
    /// By heap: the picture each entry was last looked at.
    stamps: HashMap<u64, Vec<u64>>,
    values: Vec<Option<u32>>,
    picture: u64,
    /// Those of people and those that compose, and the others.
    rounds: [Round; 2],
    /// What the first of them gets of a picture's time: what it took of the last one, and some more.
    first: Duration,
    /// The programs met lately, by their bindings' addresses.
    met: Vec<(usize, u32)>,
    spent: Duration,
    reads: u32,
    counts: Counts,
    said: Option<Instant>,
    summaries: u64,
    second: Option<Instant>,
    lines: [u32; 2],
    /// What happened lately, written or not, for the owner's mark.
    lately: VecDeque<(Instant, bool, String)>,
    marks: u64,
    marked: Option<Instant>,
    tellings: u32,
    /// The picture whose draws are told, and the lines left for it.
    telling: Option<u64>,
    tell_left: usize,
}

/// What the switch says: the time a picture and the file of names.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Spec {
    budget: Duration,
    names: Option<String>,
}

fn spec_of(value: Option<&str>) -> Option<Spec> {
    let value = value?.trim();
    let (time, names) = value.split_once(',').unwrap_or((value, ""));
    let time: u64 = match time.trim() {
        "" | "off" => 0,
        "on" => 1,
        n => n.parse().ok()?,
    };
    (time != 0).then(|| Spec {
        budget: if time < 50 { BUDGET } else { Duration::from_micros(time.min(20_000)) },
        names: Some(names.trim().to_owned()).filter(|n| !n.is_empty()),
    })
}

#[cfg(test)]
thread_local! {
    /// What a test has the switch say on its thread: tests never read the environment.
    static HERE: std::cell::Cell<Option<&'static Spec>> = const { std::cell::Cell::new(None) };
    static REACHED: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn spec() -> Option<&'static Spec> {
    HERE.get()
}

#[cfg(not(test))]
fn spec() -> Option<&'static Spec> {
    static SPEC: std::sync::OnceLock<Option<Spec>> = std::sync::OnceLock::new();
    SPEC.get_or_init(|| spec_of(baremetal_core::switches::TRACE_BLACK.var().ok().as_deref())).as_ref()
}

/// Whether the lists that ran are kept for [`Title::trace_black`].
pub(super) fn on() -> bool {
    spec().is_some()
}

/// The pixel shader each binding's pipeline was made with, by the binding's address: a mesh pipeline's name has its
/// mesh shader only. An address is used again once its pipeline is gone, so each has the number of its making.
#[derive(Default)]
struct Pixels {
    made: u64,
    by: HashMap<usize, (u64, Option<Box<str>>)>,
}

impl Pixels {
    fn made(&mut self, binding: usize, pixel: Option<&str>) {
        self.made += 1;
        self.by.insert(binding, (self.made, pixel.map(Into::into)));
    }
}

fn pixels<R>(f: impl FnOnce(&mut Pixels) -> R) -> R {
    // Tests free their bindings while others make theirs.
    #[cfg(test)]
    {
        thread_local!(static PIXELS: std::cell::RefCell<Pixels> = std::cell::RefCell::default());
        PIXELS.with_borrow_mut(f)
    }
    #[cfg(not(test))]
    {
        static PIXELS: std::sync::Mutex<Option<Pixels>> = std::sync::Mutex::new(None);
        f(PIXELS.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_default())
    }
}

/// A pipeline was made with pixel shader `pixel`.
#[cfg_attr(not(target_vendor = "apple"), allow(dead_code))]
pub(crate) fn made_with<B: GraphicsBackend>(pipe: &crate::native::title::Pipe<B>, pixel: Option<&str>) {
    if let (crate::native::title::Pipe::Render(_, Some(b)), true) = (pipe, on()) {
        pixels(|p| p.made(Rc::as_ptr(b) as usize, pixel));
    }
}

/// The file's lines: a shader's hash, a space, its name.
fn read_names(text: &str) -> HashMap<Box<str>, Box<str>> {
    text.lines().filter_map(|l| l.trim().split_once(' ')).map(|(h, n)| (h.into(), n.trim().into())).collect()
}

/// What a draw is to the picture.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Part {
    /// Of the main scene's materials: it writes the targets of the title's main pass, or takes textures by
    /// index into a colour target over depth (glass, hair and what else is drawn after it).
    Material,
    /// It takes textures by index into colour targets without depth: a page of the ground, a skin.
    Composes,
}

fn part_of<B: GraphicsBackend>(b: &Binding, targets: &Targets<B>) -> Option<Part> {
    let indexed = || b.ps.as_deref().is_some_and(|p| !p.texture_indices.is_empty() || !p.texture_words.indices.is_empty() || !p.texture_records.indices.is_empty() || p.texture_words.lost != 0);
    match (targets.color.len(), &targets.depth) {
        (COLOURS.., _) => Some(Part::Material),
        (1.., Some(_)) if indexed() => Some(Part::Material),
        (1.., None) if indexed() => Some(Part::Composes),
        _ => None,
    }
}

fn mix(h: u64, v: u64) -> u64 {
    (h.rotate_left(5) ^ v).wrapping_mul(0x517c_c1b7_2722_0a95)
}

/// Whether every texel of `bytes` (whole blocks of `format`) is black.
fn is_black(format: Format, bytes: &[u8]) -> bool {
    use Format::*;
    match format {
        Bc1 | Bc1Srgb => bytes.chunks_exact(8).all(|b| b[..4] == [0; 4]),
        Bc2 | Bc3 | Bc3Srgb => bytes.chunks_exact(16).all(|b| b[8..12] == [0; 4]),
        // A block of one colour pair with alpha (mode 6: what compressors on the chip write) has its colours
        // in the 42 bits after the mode.
        Bc7 | Bc7Srgb => bytes.as_chunks::<16>().0.iter().map(|b| u128::from_le_bytes(*b)).all(|b| b == 0 || (b & 0x7f == 0x40 && (b >> 7) & ((1 << 42) - 1) == 0)),
        Rgba8Unorm | Rgba8UnormSrgb | Bgra8Unorm | Bgra8UnormSrgb => bytes.chunks_exact(4).all(|b| b[..3] == [0; 3]),
        _ => bytes.iter().all(|&b| b == 0),
    }
}

impl Trace {
    /// A line for the log: written now if there is room this second, and kept for a mark either way.
    fn say(&mut self, person: bool, line: String, at: Instant, out: &mut Vec<String>) {
        if self.second.is_none_or(|s| at.duration_since(s) >= Duration::from_secs(1)) {
            (self.second, self.lines) = (Some(at), [0; 2]);
        }
        let lines = &mut self.lines[usize::from(person)];
        let room = *lines < LINES;
        if room {
            *lines += 1;
            out.push(line.clone());
        } else {
            self.counts.left_out += 1;
        }
        self.keep(at, room, line);
    }

    /// Keeps a line for a mark that may come.
    fn keep(&mut self, at: Instant, written: bool, line: String) {
        self.lately.push_back((at, written, line));
        while self.lately.len() > LATELY || self.lately.front().is_some_and(|l| at.duration_since(l.0) > BEFORE) {
            self.lately.pop_front();
        }
    }

    fn person(&self, program: u32) -> bool {
        self.programs[program as usize].surface == Surface::Person
    }

    /// [`Self::program`], known at once for one met lately in this picture.
    fn program_met(&mut self, b: &Rc<Binding>) -> u32 {
        const MET: usize = 1024;
        let at = Rc::as_ptr(b) as usize;
        self.met.resize(MET, (0, 0));
        let place = (at >> 4) % MET;
        if self.met[place].0 != at {
            self.met[place] = (at, self.program(b));
        }
        self.met[place].1
    }

    /// The number of the program of `b`.
    fn program(&mut self, b: &Rc<Binding>) -> u32 {
        let at = Rc::as_ptr(b) as usize;
        let (made, pixel) = pixels(|p| p.by.get(&at).cloned()).unwrap_or_default();
        if let Some(&(n, was)) = self.numbers.get(&at)
            && was == made
            && *self.programs[n as usize].name == *b.name
        {
            return n;
        }
        // A pipeline of a vertex shader has both in its name.
        let pixel = pixel.or_else(|| b.name.split_once("pixel ").map(|p| p.1.split(' ').next().unwrap_or("").into()));
        let called = pixel.as_ref().and_then(|p| self.names.as_ref()?.get(p).cloned());
        let words = |b: &Binding| b.texture_words.lost;
        self.programs.push(Program {
            name: (*b.name).into(),
            surface: surface(called.as_deref()),
            pixel,
            called,
            lost: words(b) + b.ps.as_deref().map_or(0, words),
        });
        let n = self.programs.len() as u32 - 1;
        self.numbers.insert(at, (n, made));
        n
    }

    /// A new picture began: what the one before cost, and where this one begins to look.
    fn turn(&mut self, picture: u64, budget: Duration) {
        if picture == self.picture {
            return;
        }
        self.picture = picture;
        if self.rounds.iter().any(|r| r.ordinal != 0) {
            self.counts.pictures += 1;
            self.counts.longest = self.counts.longest.max(self.spent);
        }
        let most = budget * 3 / 4;
        self.first = if self.rounds[0].stopped.is_some() { most } else { (self.rounds[0].spent * 5 / 4 + budget / 16).min(most) };
        self.rounds.iter_mut().for_each(Round::turn);
        (self.spent, self.reads) = (Duration::ZERO, 0);
        self.met.clear();
        if self.known.len() > KNOWN_DRAWS {
            self.known.clear();
        }
    }

    /// The summary of the last [`SUMMARY`], and what was not drawn lately forgotten.
    fn summary(&mut self, at: Instant, out: &mut Vec<String>) {
        let since = match self.said {
            Some(said) if at.duration_since(said) < SUMMARY => return,
            said => said.map(|s| at.duration_since(s).as_secs_f32()),
        };
        self.said = Some(at);
        self.summaries += 1;
        let c = std::mem::take(&mut self.counts);
        let Some(since) = since else { return };
        let picture = self.picture;
        self.spots.retain(|_, s| picture.saturating_sub(s.seen) < GONE);
        self.known.retain(|_, k| k.until > picture);
        if c.pictures == 0 || c.draws == 0 {
            return;
        }
        let n = u64::from(c.pictures);
        let part = |whose: Whose| {
            let mut s = String::new();
            for (why, text) in WHYS.iter().filter(|(w, _)| w.whose() == whose) {
                let (textures, pictures) = c.why[*why as usize];
                if textures != 0 {
                    let _ = write!(s, " {text}={textures}/{pictures}");
                }
            }
            if s.is_empty() { " none".to_owned() } else { s }
        };
        let looked = format!(
            "{} of {} material draws and {} textures a picture, {} of the draws people's, {} composing in all",
            c.looked / n, c.draws / n, c.textures / n, c.people / n, c.composing,
        );
        out.push(format!(
            "black: {since:.0} s, {n} pictures, looked at {looked}; wrong by this host (textures/pictures of them):{}; as the title has it:{}; written on the chip:{}; \
             went wrong under unfinished work: {}; entries written again since: {} a picture; samples whose index nobody follows: {} a picture; entries without a texture: {} a picture; cost {} us a picture, longest {} us, {} texture reads; lines left out: {}",
            part(Whose::Host), part(Whose::Title), part(Whose::Chip), c.under_work, c.rewritten / n, c.lost / n, c.nothing / n, c.spent.as_micros() / u128::from(n), c.longest.as_micros(), c.reads, c.left_out,
        ));
        // Memory the title took away and a composed texture gone dark may be this host's fault as well.
        if c.why.iter().zip(WHYS).all(|(n, (why, _))| n.0 == 0 || why.quiet() || why == Why::WentDark) {
            out.push(format!(
                "black: nothing was wrong with this host's textures in these {since:.0} s ({looked}): what was black then is black by the title's \
                 constants or its light, or by what is not seen here: {} samples a picture whose index nobody follows, {} entries without a texture, \
                 {} black textures written on the chip, what compute programs read, and draws not looked at while they were black",
                c.lost / n, c.nothing / n, c.why[Why::ChipZeros as usize].0,
            ));
        }
    }
}

impl<B: PresentBackend + DescriptorBackend> Title<B> {
    /// Looks at the materials of what was just encoded (module docs).
    pub(crate) fn trace_black(&self, executed: &[Vec<Rc<NativeList<B>>>]) {
        #[cfg(test)]
        REACHED.set(REACHED.get() + 1);
        let Some(spec) = spec() else { return };
        static TRACE: std::sync::Mutex<Option<Trace>> = std::sync::Mutex::new(None);
        let mut trace = TRACE.lock().unwrap_or_else(|e| e.into_inner());
        for line in self.black_lines(spec, trace.get_or_insert_default(), executed, (crate::frame::current(), Instant::now())) {
            tracing::info!("{line}");
        }
    }

    /// The lines to write for the draws of `executed`, in this picture and at this time.
    fn black_lines(&self, spec: &Spec, trace: &mut Trace, executed: &[Vec<Rc<NativeList<B>>>], (picture, at): (u64, Instant)) -> Vec<String> {
        let began = Instant::now();
        let mut out = Vec::new();
        if trace.names.is_none() {
            let file = spec.names.as_deref().unwrap_or("black-names.txt");
            // A plain name lies in the app's Documents folder on iOS.
            let path = baremetal_core::sandbox::documents().map_or_else(|| file.into(), |d| d.join(file));
            let text = std::fs::read_to_string(path).unwrap_or_default();
            let names = read_names(&text);
            out.push(format!("black: on, {} us a picture, {} shader names from {file}", spec.budget.as_micros(), names.len()));
            trace.names = Some(names);
            trace.marks = baremetal_core::owner_mark::count();
        }
        trace.turn(picture, spec.budget);
        let marks = baremetal_core::owner_mark::count();
        if marks != trace.marks {
            (trace.marks, trace.marked, trace.tellings) = (marks, Some(at), 0);
            self.before_the_mark(trace, at, &mut out);
        }
        if trace.marked.is_some_and(|m| at.duration_since(m) > WINDOW) {
            trace.marked = None;
        }
        // At a mark: the draws to tell of, each once, those of all submissions of one picture.
        if trace.marked.is_some_and(|m| at.duration_since(m) >= WINDOW / 3 * trace.tellings) && trace.tellings < 3 {
            (trace.telling, trace.tell_left, trace.tellings) = (Some(picture), MARK_LINES, trace.tellings + 1);
        }
        let telling = trace.telling == Some(picture);
        let (budget, shares) = if telling {
            trace.rounds.iter_mut().for_each(|r| r.start = 0);
            let whole = spec.budget.max(WHOLE);
            (whole, [whole; 2])
        } else {
            (spec.budget, [spec.budget * 3 / 4, spec.budget.saturating_sub(trace.first)])
        };
        let work = self.host.backend.work_mark();
        let mut last: (*const Binding, u32) = (std::ptr::null(), 0);
        let (mut tell, mut told): (Vec<Telling<'_, B>>, HashSet<u64>) = Default::default();
        for cmd in executed.iter().flatten().flat_map(|l| &l.cmds) {
            let Cmd::Draw { binding: Some(b), root, heaps: (Some(heap), _), targets, .. } = cmd else { continue };
            let Some(part) = part_of(b, targets) else { continue };
            if last.0 != Rc::as_ptr(b) {
                last = (Rc::as_ptr(b), trace.program_met(b));
            }
            let (program, composes) = (last.1, part == Part::Composes);
            let person = trace.person(program);
            trace.counts.draws += 1;
            trace.counts.composing += u64::from(composes);
            let round = usize::from(!person && !composes);
            // Only looking counts: going through 10,000 draws takes longer than the smallest budgets.
            let used = [trace.rounds[0].spent, trace.rounds[1].spent];
            if !trace.rounds[round].takes(|| used[0] + used[1] < budget && used[round] < shares[round]) {
                continue;
            }
            let from = Instant::now();
            let roots = root.iter().enumerate().filter_map(|(i, r)| Some((i, RootRef::from_root(r.as_ref()?))));
            let named = self.named_by(b, heap, roots.clone(), trace);
            trace.counts.looked += 1;
            trace.counts.people += u64::from(person);
            trace.counts.lost += u64::from(trace.programs[program as usize].lost);
            let Some(mut known) = trace.known.remove(&named) else { continue };
            // The same draw again: a car's parts, a street's lamps. It saves time only ([`Self::look_at`] looks at
            // a texture once a picture anyway); a mark may come in the middle of a picture and tells of all.
            if std::mem::replace(&mut known.seen, picture) == picture && !telling {
                trace.known.insert(named, known);
                trace.rounds[round].spent += from.elapsed();
                continue;
            }
            for &(index, from) in &known.named {
                self.look_at(heap, index as usize, from, (program, composes), work, trace, at, &mut out);
            }
            if telling && tell.len() < MARK_DRAWS {
                let spots = || known.named.iter().filter_map(|&(i, _)| Some(&trace.spots.get(&(heap.start, i as usize))?.now));
                let size = spots().map(|s| s.size.0.max(s.size.1).checked_shr(s.dropped as u32).unwrap_or(0)).max().unwrap_or(0);
                let wrong = spots().any(|s| s.why.is_some_and(|w| !w.quiet()));
                let id = known.named.iter().fold(u64::from(program), |h, n| mix(h, u64::from(n.0)));
                if (wrong || person || size >= NEAR) && told.insert(id) {
                    tell.push(Telling { rank: (wrong, person, size), program, named: known.named.clone(), heap, binding: b, root });
                }
            }
            trace.known.insert(named, known);
            trace.rounds[round].spent += from.elapsed();
        }
        if telling && !tell.is_empty() {
            self.tell_of(trace, tell, at, &mut out);
        }
        let spent = began.elapsed();
        trace.spent += spent;
        trace.counts.spent += spent;
        trace.summary(at, &mut out);
        out
    }

    /// The number in `trace.known` of the textures a draw of `b` samples.
    fn named_by<'a>(&self, b: &Rc<Binding>, heap: &Rc<NativeHeap<B>>, roots: impl Iterator<Item = (usize, RootRef<'a, B>)> + Clone, trace: &mut Trace) -> u64
    where
        B: 'a,
    {
        let mut id = mix(heap.start, Rc::as_ptr(b) as u64);
        for (slot, root) in roots.clone() {
            id = match root {
                RootRef::Constants(words) => words.iter().fold(mix(id, slot as u64), |h, &w| mix(h, u64::from(w))),
                RootRef::View(address) => mix(mix(id, slot as u64), address),
                RootRef::Table(table, at) => mix(mix(mix(id, slot as u64), table.start), at as u64),
            };
        }
        let picture = trace.picture;
        if trace.known.get(&id).is_some_and(|k| k.until > picture) {
            return id;
        }
        let memory = self.host.memory();
        let mut named: Vec<(u32, From)> = Vec::new();
        let mut add = |index: usize, from| {
            if index < heap.count && index != 0 && !named.iter().any(|n| n.0 == index as u32) {
                named.push((index as u32, from));
            }
        };
        let mesh: &Binding = b;
        for (pixel, access, stage) in [(true, b.ps_heap_access.as_ref(), b.ps.as_deref()), (false, Some(&b.heap_access), Some(mesh))] {
            for e in access.iter().flat_map(|a| &a.bounded) {
                if let &StageHeapElem::Table { slot, offset, writes: false } = e
                    && let Some(RootRef::Table(table, at)) = roots.clone().find_map(|(i, r)| (i == usize::from(slot)).then_some(r))
                    && table.start == heap.start
                {
                    add(at + offset as usize, if pixel { From::Table(slot, offset) } else { From::MeshTable(slot, offset) });
                }
            }
            let Some(stage) = stage else { continue };
            for source in &stage.texture_indices {
                // A lane's slot picks among several; the first is there whatever it picks.
                let source = StageTextureIndex { wide: false, ..*source };
                let mut word = [0; 4];
                if let Some(address) = texture_index_address(&self.host, &memory, source, roots.clone(), None)
                    && read_title_bytes(&memory, address, &mut word)
                {
                    add(texture_index(word), if pixel { From::Index(source.byte_offset) } else { From::MeshIndex(source.byte_offset) });
                }
            }
            let words: &TextureWords = &stage.texture_words;
            let from = if pixel { From::Word } else { From::MeshWord };
            for words in [words, &stage.texture_records] {
                words::follow(&self.host, &memory, words, roots.clone(), &mut trace.values, None, |_| {}, |_, _| true, |index, _| add(index, from));
            }
        }
        // Not all at the same time.
        let until = picture + KNOWN / 2 + id % (KNOWN / 2);
        trace.known.insert(id, Known { until, seen: 0, named: named.into() });
        id
    }

    /// Looks at the texture of entry `index`, once a picture, and says what became of it.
    #[allow(clippy::too_many_arguments)]
    fn look_at(&self, heap: &NativeHeap<B>, index: usize, from: From, (program, composes): (u32, bool), work: Option<u64>, trace: &mut Trace, at: Instant, out: &mut Vec<String>) {
        let picture = trace.picture;
        let stamps = trace.stamps.entry(heap.start).or_default();
        if stamps.len() < heap.count {
            stamps.resize(heap.count, u64::MAX);
        }
        if std::mem::replace(&mut stamps[index], picture) == picture {
            return;
        }
        let at_spot = (heap.start, index);
        let mut spot = trace.spots.remove(&at_spot);
        let Some(now) = self.stand(heap, index, from, spot.as_mut(), trace, at) else {
            trace.spots.extend(spot.map(|s| (at_spot, s)));
            return;
        };
        trace.counts.textures += 1;
        if let Some(why) = now.why {
            let c = &mut trace.counts.why[why as usize];
            c.1 += 1;
            c.0 += u64::from(spot.as_ref().is_none_or(|s| s.now.why != Some(why) || s.now.key != now.key || s.summary != trace.summaries));
        }
        let person = trace.person(program);
        let first = spot.is_none();
        let mut spot = spot.unwrap_or(Spot {
            now, good: None, since: (picture, at), pictures: 0, seen: picture, summary: trace.summaries, told: false, lit: false, look: None, work, program, from,
        });
        if !first && (spot.now.why != now.why || (now.why.is_some() && spot.now.key != now.key)) {
            let unfinished = spot.work.is_some_and(|w| !self.host.backend.work_done(w));
            if spot.now.why.is_none() && now.why.is_some_and(Why::ours) && unfinished && spot.now.key == now.key {
                trace.counts.under_work += 1;
            }
            // What ended, if it was worth a line.
            if let Some(why) = spot.now.why.filter(|w| !w.quiet()) {
                let line = format!(
                    "black: ended reason={} after {} pictures ({}..{picture}, {:.2} s): {}; entry={index} {} {}",
                    why.text(), spot.pictures, spot.since.0, at.duration_since(spot.since.1).as_secs_f32(), now.ended(&spot.now), now.text(),
                    trace.programs[spot.program as usize].text(),
                );
                if spot.told || spot.pictures >= TOLD_AFTER {
                    trace.say(trace.person(spot.program), line, at, out);
                } else {
                    trace.keep(at, false, line);
                }
            }
            (spot.since, spot.pictures, spot.told) = ((picture, at), 0, false);
        }
        spot.pictures += 1;
        spot.now = now;
        (spot.seen, spot.summary, spot.work, spot.program, spot.from) = (picture, trace.summaries, work, program, from);
        match now.why {
            None => spot.good = Some(picture),
            // Two looks are enough when the rounds take several pictures, one for what stays in a composed texture.
            Some(why) if !spot.told && !why.quiet() && ((composes && why.ours()) || (spot.pictures > 1 && picture - spot.since.0 + 1 >= u64::from(TOLD_AFTER))) => {
                spot.told = true;
                let what = if composes { "read by a composing draw: " } else { "" };
                let line = format!("black: {what}{} since picture {}", self.told(index, &spot, &trace.programs), spot.since.0);
                trace.say(person, line, at, out);
            }
            Some(_) => {}
        }
        trace.spots.insert(at_spot, spot);
    }

    fn told(&self, index: usize, spot: &Spot, programs: &[Program]) -> String {
        let good = spot.good.map_or_else(|| "never".to_owned(), |g| g.to_string());
        format!(
            "reason={} entry={index} from={:?} {} last_right={good} {}",
            spot.now.why.map_or("right", Why::text), spot.from, spot.now.text(), programs[spot.program as usize].text(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    /// How the texture stands that the title's record in entry `index` names; none when it names none.
    fn stand(&self, heap: &NativeHeap<B>, index: usize, from: From, spot: Option<&mut Spot>, trace: &mut Trace, at: Instant) -> Option<Stand> {
        let Some((key, placed)) = self.host.entry_texture(heap, index) else {
            trace.counts.nothing += u64::from(!from.bound());
            return None;
        };
        let shown = heap.shows_at(index);
        let t = self.tracked(key);
        let (record, mirror) = self.host.entry_mirror_status(heap, index, Some(key));
        // The title wrote another record there since: what the draw read is not known any more.
        if mirror == "mir=rec_stale" {
            trace.counts.rewritten += 1;
            return None;
        }
        let info = t.map(|t| &t.info).or_else(|| self.pending.get(&key));
        let mut now = Stand {
            key,
            record,
            why: None,
            serial: t.map_or(0, |t| t.serial),
            uploads: t.map_or(0, |t| t.uploads),
            address: placed.map(|p| p.0).or(info.map(|i| i.memory as u64)).unwrap_or(0),
            size: info.map_or((0, 0), |i| (i.width, i.height)),
            format: info.map_or(0, |i| i.format),
            dropped: t.map_or(0, |t| t.dropped),
            covered: self.host.is_covered(key) || self.covered.contains_key(&key),
        };
        let same = |shown: usize| shown == key || self.owner_of(shown) == self.owner_of(key) || self.sharing_object(self.owner_of(key)) == Some(shown);
        now.why = match (shown, t) {
            (None, _) if self.host.is_covered(key) => Some(Why::Emptied),
            (None, _) if self.host.is_evicted(key) => Some(Why::GivenUp),
            (None, None) if now.address != 0 && self.host.memory().resolve(now.address, 1).is_none() => Some(Why::Unmapped),
            (None, None) if self.placed.get(&now.address).is_some_and(|p| p.0 != key) => Some(Why::Taken),
            (None, None) => Some(Why::NotMade),
            (None, Some(_)) => Some(Why::NotShown),
            (Some(shown), _) if !same(shown) => Some(Why::Other),
            (Some(_), None) => Some(Why::Old),
            (Some(_), Some(_)) if mirror == "mir=ver_stale" => Some(Why::Old),
            (Some(_), Some(t)) => self.contents(heap, index, from, key, t, spot, trace, at),
        };
        Some(now)
    }

    /// What is wrong with the contents of texture `key`, which its entry shows.
    #[allow(clippy::too_many_arguments)]
    fn contents(&self, heap: &NativeHeap<B>, index: usize, from: From, key: usize, t: &super::super::Tracked<B>, spot: Option<&mut Spot>, trace: &mut Trace, at: Instant) -> Option<Why> {
        // What the chip writes is not filled from memory; only what a material names by a number is looked at.
        let chip = t.gpu_written || t.barrier_owned || t.info.render_target();
        if chip && (from.bound() || t.info.layout.desc.samples > 1) {
            return None;
        }
        if t.uploads == 0 && !chip {
            return Some(Why::Unfilled);
        }
        let known = spot.as_ref().and_then(|s| s.look).filter(|l| (l.0, l.1) == (t.serial, t.uploads));
        if let Some(l) = known
            && (at.duration_since(l.2) < LOOK || trace.reads >= READS)
        {
            return l.3;
        }
        if trace.reads >= READS {
            return None;
        }
        trace.reads += 1;
        trace.counts.reads += 1;
        let memory = self.host.memory();
        let layout = &t.info.layout;
        let holds = |from: usize, len: usize| {
            (0..4).any(|n| {
                let mut some = [0; 64];
                let start = from + len / 4 * n;
                let some = &mut some[..64.min(t.info.size.saturating_sub(start))];
                read_title_bytes(&memory, t.info.memory as u64 + start as u64, some) && some.iter().any(|&b| b != 0)
            })
        };
        let smallest = layout.mips.last().map_or(0, |m| m.offset as usize);
        let anywhere = || holds(0, t.info.size) || holds(smallest, 256);
        let black = self.smallest_is_black(key, t);
        let lit = spot.as_ref().is_some_and(|s| s.lit);
        let why = if chip {
            (black == Some(true)).then_some(if lit { Why::ChipDark } else { Why::ChipZeros })
        } else if t.blank || black == Some(true) {
            match (anywhere(), t.blank, lit) {
                (true, true, _) => Some(Why::Behind),
                // Black in memory too, and not only on the host?
                (true, false, _) if holds(smallest, 256) && !self.black_in_memory(t) => Some(Why::Lost),
                (_, _, true) => Some(Why::WentDark),
                _ => Some(Why::TitleZeros),
            }
        } else {
            self.finest_shown(heap, index, t).filter(|&(from, len)| holds(from, len)).map(|_| Why::FineBehind)
        };
        if let Some(spot) = spot {
            spot.lit |= black == Some(false);
            spot.look = Some((t.serial, t.uploads, at, why));
        }
        why
    }

    /// Whether the smallest level of the host texture of `key` is black.
    fn smallest_is_black(&self, key: usize, t: &super::super::Tracked<B>) -> Option<bool> {
        const UNREAD: u8 = 0xA5;
        let format = t.info.host_desc_without(t.dropped)?.format;
        let (texture, level, row, rows) = self.host_level(key, t, true)?;
        if row * rows > 4096 {
            return None;
        }
        let mut bytes = vec![UNREAD; row * rows];
        self.host.backend.read_texture(&texture, level, 0, &mut bytes, row, row * rows);
        bytes.iter().any(|&b| b != UNREAD).then(|| is_black(format, &bytes))
    }

    /// The same of its smallest level in title memory; true as well when that cannot be read.
    fn black_in_memory(&self, t: &super::super::Tracked<B>) -> bool {
        let Some(desc) = t.info.host_desc_without(0) else { return true };
        let layout = &t.info.layout;
        let last = layout.mips.len().saturating_sub(1);
        let Some(m) = layout.mips.get(last) else { return true };
        let row = m.width as usize * layout.desc.element_bytes as usize;
        // The slice's memory, whole: only for one that is small; the samples above say the rest.
        if layout.slice_size > 256 << 10 {
            return false;
        }
        let mut tiled = vec![0; layout.slice_size as usize];
        let unreadable = super::super::read_into(Some(&self.host.memory()), t.info.memory as usize, &mut tiled, t.partial);
        let mut texels = vec![0; row * m.height as usize];
        let len = texels.len();
        unreadable || layout.detile(&tiled, last as u32, 0, &mut texels, row, len).is_err() || {
            super::super::to_host(t.info.format, &mut texels);
            is_black(desc.format, &texels)
        }
    }

    /// Where in the texture's memory the finest level is that the view in entry `index` shows, if the
    /// host left that level at zero.
    fn finest_shown(&self, heap: &NativeHeap<B>, index: usize, t: &super::super::Tracked<B>) -> Option<(usize, usize)> {
        let first = match self.host.entry_view_of(heap, index)? {
            View::Shader(_, Some(d)) if d[1] == 4 => d[4] as usize,
            View::Placed(false, _, d) if d[1] == 4 => d[4] as usize,
            _ => return None,
        };
        let (layout, level) = (&t.info.layout, first.max(t.dropped));
        let left = t.uploaded_mips != u32::MAX && level < 32 && t.uploaded_mips >> level & 1 == 0 && (level as u32) < layout.first_tail_mip;
        let from = layout.mips.get(level).filter(|_| left)?.offset as usize;
        let end = if level == 0 { layout.slice_size as usize } else { layout.mips[level - 1].offset as usize };
        Some((from, end.checked_sub(from)?))
    }

    /// The first words of the constant buffers a draw's pixel stage reads through its tables: two draws of
    /// one thing, one black and one not, are told apart by them when their textures are the same.
    fn constants_of<'a>(&self, b: &Binding, roots: impl Iterator<Item = (usize, RootRef<'a, B>)> + Clone) -> String
    where
        B: 'a,
    {
        let (memory, mut text, mut told) = (self.host.memory(), String::new(), 0);
        for (slot, root) in roots {
            match root {
                RootRef::Constants(words) => {
                    let _ = write!(text, " root{slot}={:x?}", &words[..words.len().min(8)]);
                }
                RootRef::Table(table, start) => {
                    for e in b.ps_heap_access.iter().flat_map(|a| &a.bounded) {
                        if let StageHeapElem::Table { slot: s, offset, writes: false } = e
                            && usize::from(*s) == slot
                            && told < 3
                            && let Some(View::Constant(address, size)) = self.host.entry_view_of(table, start + *offset as usize)
                        {
                            let mut bytes = [0; 32];
                            let len = bytes.len().min(size as usize);
                            if read_title_bytes(&memory, address, &mut bytes[..len]) {
                                let words: Vec<u32> = bytes[..len].as_chunks::<4>().0.iter().map(|w| u32::from_le_bytes(*w)).collect();
                                let _ = write!(text, " table{slot}+{offset}={words:x?}");
                                told += 1;
                            }
                        }
                    }
                }
                RootRef::View(_) => {}
            }
        }
        text
    }

    /// What was wrong in the [`BEFORE`] before the owner's mark: what was held back, and what still is.
    fn before_the_mark(&self, trace: &mut Trace, at: Instant, out: &mut Vec<String>) {
        let mut wrong: Vec<(bool, String)> = (trace.spots.iter())
            .filter(|(_, s)| s.now.why.is_some_and(|w| !w.quiet()) && trace.picture.saturating_sub(s.seen) < KNOWN)
            .map(|((_, index), s)| (trace.person(s.program), format!("black: at the mark: {} for {} pictures", self.told(*index, s, &trace.programs), s.pictures)))
            .collect();
        // People's first.
        wrong.sort_unstable_by_key(|w| !w.0);
        let held: Vec<&String> = trace.lately.iter().filter(|l| !l.1 && at.duration_since(l.0) <= BEFORE).map(|l| &l.2).collect();
        out.push(format!(
            "black: the owner's mark in picture {}: {} textures wrong now, {} events of the last {} s that had no line yet",
            trace.picture, wrong.len(), held.len(), BEFORE.as_secs(),
        ));
        if wrong.is_empty() && held.is_empty() {
            out.push(
                "black: nothing was wrong with this host's textures before the mark: look at the constants below, at the light, and at the samples whose index nobody follows".to_owned(),
            );
        }
        out.extend(wrong.into_iter().take(MARK_LINES).map(|w| w.1));
        out.extend(held.into_iter().rev().take(MARK_LINES).map(|l| format!("{l} (before the mark)")));
        trace.lately.clear();
    }

    /// One telling of the mark: the draws with something wrong first, then people's, and of each the nearest first.
    fn tell_of(&self, trace: &mut Trace, mut tell: Vec<Telling<'_, B>>, at: Instant, out: &mut Vec<String>) {
        tell.sort_by_key(|t| std::cmp::Reverse(t.rank));
        let since = trace.marked.map_or(0.0, |m| at.duration_since(m).as_secs_f32());
        out.push(format!(
            "black: {} of the draws of people and near things, picture {}, {since:.1} s after the mark ({} of 3)",
            tell.len(), trace.picture, trace.tellings,
        ));
        for Telling { program, named, heap, binding, root, .. } in tell.into_iter().take(trace.tell_left) {
            trace.tell_left -= 1;
            let p = &trace.programs[program as usize];
            let mut line = format!("black: draw {} not_followed={}", p.text(), p.lost);
            for (index, from) in &named {
                match trace.spots.get(&(heap.start, *index as usize)) {
                    Some(s) => {
                        let _ = write!(
                            line, " | {from:?} entry={index} {} {}x{} f{} dropped={} key={:#x}",
                            s.now.why.map_or("right", Why::text), s.now.size.0, s.now.size.1, s.now.format, s.now.dropped, s.now.key,
                        );
                    }
                    None => {
                        let _ = write!(line, " | {from:?} entry={index} no texture");
                    }
                }
            }
            line.push_str(" | constants:");
            let roots = root.iter().enumerate().filter_map(|(i, r)| Some((i, RootRef::from_root(r.as_ref()?))));
            line.push_str(&self.constants_of(binding, roots));
            out.push(line);
        }
    }
}

#[cfg(test)]
#[path = "black_tests.rs"]
mod tests;
