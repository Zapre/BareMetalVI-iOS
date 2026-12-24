//! The places of the title's data the values go to, by name, and the parser of the items.
//!
//! Each named place was read in the title's executable (version 1.0.2.1, image offsets): the comment
//! beside it says where the title reads it. The offsets are of that build only (`super::known_build`).

use std::borrow::Cow;
use std::ops::Range;

use crate::modules::stream_budget::grow::ByHand;

/// How a value lies in the title's memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    F32,
    I32,
    U32,
    U64,
    U8,
}
use Kind::{F32, I32, U8, U32, U64};

impl Kind {
    const ALL: [Kind; 5] = [F32, I32, U32, U64, U8];

    fn word(self) -> &'static str {
        match self {
            F32 => "f32",
            I32 => "i32",
            U32 => "u32",
            U64 => "u64",
            U8 => "u8",
        }
    }

    pub(super) fn size(self) -> usize {
        match self {
            F32 | I32 | U32 => 4,
            U64 => 8,
            U8 => 1,
        }
    }

    /// The bits `text` stands for: a finite number, a whole one, or a whole one in hex (`0xF1`).
    fn bits(self, text: &str) -> Option<u64> {
        let hex = text.strip_prefix("0x").or(text.strip_prefix("0X"));
        let whole = match hex {
            Some(digits) => u64::from_str_radix(digits, 16).ok().map(i128::from),
            None => text.parse::<i128>().ok(),
        };
        match self {
            F32 => text
                .parse::<f32>()
                .ok()
                .filter(|v| v.is_finite())
                .map(|v| u64::from(v.to_bits())),
            // In hex all 32 bits, the sign's too.
            I32 if hex.is_none() => {
                let whole = whole.and_then(|v| i32::try_from(v).ok());
                whole.map(|v| u64::from(v as u32))
            }
            I32 | U32 => whole.and_then(|v| u32::try_from(v).ok()).map(u64::from),
            U64 => whole.and_then(|v| u64::try_from(v).ok()),
            U8 => whole.and_then(|v| u8::try_from(v).ok()).map(u64::from),
        }
    }

    pub(super) fn number(self, bits: u64) -> f64 {
        match self {
            F32 => f64::from(f32::from_bits(bits as u32)),
            I32 => f64::from(bits as i32),
            U32 | U64 | U8 => bits as f64,
        }
    }

    pub(super) fn show(self, bits: u64) -> String {
        match self {
            F32 => f32::from_bits(bits as u32).to_string(),
            I32 => (bits as i32).to_string(),
            U32 | U64 | U8 => bits.to_string(),
        }
    }
}

/// Where a value lies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Place {
    /// This far from the image's base, in its writable data.
    Image(usize),
    /// In the title's drawing phase of this kind, this far from its start.
    Phase {
        kind: u32,
        at: usize,
    },
    /// In every loudness meter of the title's sound mixer: how many channels it measures.
    Meters,
    /// The people beyond a distance: how many frames their pose may stay, and that distance (`super::turns`).
    PeopleEvery,
    PeopleFrom,
    /// The task with this hash in the graph the word at this offset points at (`super::turns`).
    Task {
        graph: usize,
        hash: u32,
    },
}

/// What a value may do to the title's own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Rule {
    /// Take its place, whatever it is.
    Free,
    /// Only lower it: the title has room for its own number and no more.
    Lower,
    /// Only raise it, up to the size of the pool of streamed memory; back down it never goes below what
    /// is handed out of the pool, as a hand-out compares the two for being equal (+0x523851f).
    Budget,
    /// Only clear bits of it: the sun shadow cascades, some of which the title leaves out itself in cutscenes,
    /// and the passes that go to its second queue. Two places have this rule: which one an item is for says its
    /// place ([`CASCADES`]), never the rule.
    Mask,
    /// Only take it from 1 to 0, once the title has made the targets it stands for, and it is 1 again
    /// when the title makes them anew (a reset of its frame resources): it makes none while this is 0.
    Targets,
}

/// A place with a name.
pub(super) struct Named {
    pub(super) name: &'static str,
    pub(super) place: Place,
    pub(super) kind: Kind,
    pub(super) rule: Rule,
    /// The least and the most it can be set to.
    range: (f64, f64),
}

const fn at(name: &'static str, at: usize, kind: Kind, least: f64, most: f64) -> Named {
    let (place, rule) = (Place::Image(at), Rule::Free);
    Named {
        name,
        place,
        kind,
        rule,
        range: (least, most),
    }
}

const fn ruled(mut named: Named, rule: Rule) -> Named {
    named.rule = rule;
    named
}

/// A switch of the title's drawing phase of this kind.
const fn phase(name: &'static str, kind: u32, at: usize) -> Named {
    Named {
        name,
        place: Place::Phase { kind, at },
        kind: U8,
        rule: Rule::Free,
        range: (0.0, 1.0),
    }
}

/// Where the title has the sun shadow cascades that are drawn (`cascades`): `hold` waits for a cleared shadow map
/// before one of them is left out, and knows the item by this place.
pub(super) const CASCADES: usize = 0x84D_E7DA;

/// Where the title has the passes that may go to its second queue (`queue_mask`). A reset makes targets by this
/// word too (`hold`: before a reset it is the title's own again).
pub(super) const QUEUE_MASK: usize = 0x76B_8FE0;
/// The title's copy of [`QUEUE_MASK`] for the frame its render threads work on (+0x2629530).
pub(super) const QUEUE_MASK_NOW: usize = QUEUE_MASK + 4;

/// The names. A live tool of the PC side (`phone_live.py`) uses the same ones.
pub(super) static NAMED: &[Named] = &[
    // Under this strength of the sun there is no sun shadow at all (+0x146da97).
    at("sun_min", 0x84D_DBF0, F32, 0.0, 1e9),
    // The sun shadow cascades that are drawn, a bit each, the nearest first (+0x7b5171, +0x111c5b9).
    ruled(at("cascades", CASCADES, U8, 0.0, 255.0), Rule::Mask),
    // How many cascades take all objects, not only coarse ones (+0x9806c3), and how far they reach
    // (+0x146e029).
    ruled(at("cascade_limit", 0x84D_DBE0, I32, 2.0, 4.0), Rule::Lower),
    at("cascade_dist", 0x84D_DD30, F32, 0.1, 4.0),
    // The shadow views lamps get in a frame (+0x55bbfc0, asked at +0x151934f), and up to where their
    // shadows are wanted, a factor (+0x1f0ddb).
    ruled(at("lamp_views", 0x6AD_D8F4, U8, 1.0, 16.0), Rule::Lower),
    at("lamp_distance", 0x6B5_20B8, F32, 0.0, 4.0),
    // The reflection and the indirect light passes (+0x15b4ab0 and the like ask before each).
    ruled(at("reflections", 0x876_E10C, U8, 0.0, 1.0), Rule::Targets),
    ruled(at("indirect", 0x876_A0D8, U8, 0.0, 1.0), Rule::Targets),
    // The distances of the detail levels, a factor for each (+0x3e57551 on), and those of people and
    // vehicles (+0x3e57572, +0x3e57583). The title eases over to them within a few frames.
    at("lod0", 0xA15_E0AC, F32, 0.1, 4.0),
    at("lod1", 0xA15_E0B0, F32, 0.1, 4.0),
    at("lod2", 0xA15_E0B4, F32, 0.1, 4.0),
    at("lod3", 0xA15_E0B8, F32, 0.1, 4.0),
    at("lod4", 0xA15_E0BC, F32, 0.1, 4.0),
    at("lod5", 0xA15_E0C0, F32, 0.1, 4.0),
    at("lod6", 0xA15_E0C4, F32, 0.1, 4.0),
    at("people_lod", 0xA15_E09C, F32, 0.1, 4.0),
    at("vehicle_lod", 0xA15_E0A0, F32, 0.1, 4.0),
    // The settings' factor for all of these (+0x45f476; in a story scene the title takes 1 at least), and
    // what it adds to a vehicle's (+0x551879a).
    at("lod_scale", 0xA15_E200, F32, 0.1, 4.0),
    at("vehicle_lod_bias", 0x8FE_0850, F32, -0.9, 4.0),
    // Up to where decals are drawn, a factor (+0x17763bd).
    at("decal_dist", 0xA95_E698, F32, 0.0, 100.0),
    // Metres from which a face seen only in a shadow gets no shape of its own (+0x4fb243a).
    at("far_faces", 0x7BD_E77C, F32, 0.0, 1000.0),
    // How many people walk about and stand in scenarios (+0x4ed4f08, +0xe9f48). The title sets the
    // two beside them together with these; nothing that reads them was found.
    at("people", 0x6DD_5870, F32, 0.0, 4.0),
    at("people2", 0x6DD_5874, F32, 0.0, 4.0),
    at("scenario_people", 0x6DD_5878, F32, 0.0, 4.0),
    at("scenario2", 0x6DD_587C, F32, 0.0, 4.0),
    // The share of the people the hour and the place allow (+0x40590); 1 is no override.
    at("people_share", 0x6D3_1B54, F32, 0.0, 1.0),
    // How many cars drive and are parked (+0x513f340, +0x4f566c0).
    at("traffic", 0xA4A_7D40, F32, 0.0, 4.0),
    at("parked", 0xA4A_7D3C, F32, 0.0, 4.0),
    // The title's own "leave this phase out" byte (+0x51d126e, +0xc63124) of the phase that looks for
    // what goes into the ray tracing structures.
    phase("rt_off", 0x13, 0x751),
    // The lighting phase's other switch, the one the title clears itself for a frame without a world
    // (+0x27e5a10). Not +0x751: the title then records a stand-in that reads a null pointer (+0x3261507).
    phase("lighting", 0x1, 0x753),
    // The sun's shadow maps; the rain maps; the mirror. Each frame's jobs are not recorded at all.
    phase("sun_maps_off", 0x16, 0x751),
    phase("rain_maps_off", 0x28, 0x751),
    phase("mirror_off", 0x2B, 0x751),
    // The passes that may go to the title's second queue, a bit each: 0xDE4F at its start (+0x1ca31f0). Once a
    // frame +0x2629530 latches it into the word behind it (+0x76b8fe4), which its render threads ask through
    // +0x522dda0; a thread that is none asks this word itself there. 0 is the title's own single-queue mode: the
    // latch gives 0 by itself while the byte +0xa943959 is 0, and of the fifteen places that ask, four ask for
    // a bit that 0xDE4F has clear (0x20, 0x80, 0x100, 0x2000), so the path without the queue runs in every
    // frame. The title ORs 0x42 into it (+0x5eb7410): bits are only cleared here, and one the title sets again
    // is cleared again at the next frame's end. The bit 0x200 is asked as well when targets are made: at the start
    // and at every reset (+0x26204b0, +0x1d95620, +0x5793e50): their maker gets another number with the bit.
    ruled(at("queue_mask", QUEUE_MASK, U32, 0.0, 65535.0), Rule::Mask),
    // Sound: voices mixed at most and what they may cost (+0x4dca10e, +0x4dca142); each sound updated
    // only in its turn (+0x148184d), when its number and the update's agree under a mask (+0x1481867):
    // without the mask that byte does nothing. The title clears the mask in every frame, after the
    // updates (+0x4fa0bb): held here it is back for the next ones.
    ruled(at("voices", 0x9CE_1118, I32, 0.0, 255.0), Rule::Lower),
    ruled(
        at("voice_budget", 0xA92_409C, I32, 0.0, 2_147_483_647.0),
        Rule::Lower,
    ),
    at("sound_low_now", 0x6CE_E314, U8, 0.0, 1.0),
    at("sound_mask", 0xAA3_1C57, U8, 0.0, 15.0),
    // How many channels each loudness meter of the mixer measures: 16, or 0 for none (+0x4e5ebb0), and
    // the loudness it gives stays the last one.
    Named {
        name: "meters",
        place: Place::Meters,
        kind: U32,
        rule: Rule::Free,
        range: (0.0, 16.0),
    },
    // How far each texture level is wanted (+0x4fd06b6), and how much farther away than it is an
    // object counts when it is to be loaded (+0xbda689, +0xbda613).
    at("tex_distance", 0x745_3E20, F32, 0.05, 4.0),
    // Bytes of the pool of streamed textures and geometry that may be handed out (+0x14c6d2,
    // +0x221c0dc, +0x5238518). Ours is a lower one than the title's 3,977 MiB (`super::stream_budget`).
    ruled(
        at(
            "tex_budget",
            0x9C3_E060,
            U64,
            1_879_048_192.0,
            4_170_186_752.0,
        ),
        Rule::Budget,
    ),
    at("stream_dist_a", 0x684_2F80, F32, 0.25, 16.0),
    at("stream_dist_b", 0x684_2F84, F32, 0.25, 16.0),
    // Degrees: a smaller object is not loaded (+0x1da513, +0x1da692, +0x770c8a).
    at("small_cull", 0x684_984C, F32, 0.0, 45.0),
    // Metres from which people are animated every third frame, and those of type 8 (+0x10ac840); which
    // table of distances simplifies their motion, 0 the nearest (+0x31f76a7).
    at("anim_far", 0x7BD_E76C, F32, 0.0, 10_000.0),
    at("anim_far_8", 0x7BD_E770, F32, 0.0, 10_000.0),
    at("motion", 0x6AC_B3FC, U32, 0.0, 4.0),
    // People this many metres away or more get a new pose in one of so many frames at least (`super::turns`).
    Named {
        name: "people_every",
        place: Place::PeopleEvery,
        kind: U32,
        rule: Rule::Free,
        range: (1.0, 16.0),
    },
    Named {
        name: "people_from",
        place: Place::PeopleFrom,
        kind: F32,
        rule: Rule::Free,
        range: (5.0, 1000.0),
    },
    // Thins hair out with the distance (+0x7fedc1, +0x93530); far below -8 heads go bald.
    at("hair_step", 0x69C_3F28, F32, -8.0, 4.0),
    // PLACE FOR `world_step` AND `sound_round` (when this is merged with `modules/title_clock.rs`): they
    // are no numbers of the title's data but of that module, set from any thread with `set_longest_step`
    // and `set_sound_round` (milliseconds, 0 the title's own). They need a `Place` of their own, which
    // `hold::Holder::change` passes on as it does `Place::Meters`: the item's number when it comes or
    // changes, the switch's when it goes.
];

/// The image's writable data (its `.data`). Nothing outside it is ever written.
pub(super) const DATA: Range<usize> = 0x67E_2000..0xABC_E398;

/// The words of the title this feature itself goes by: a value there would break it, or the title.
const KEPT: &[Range<usize>] = &[
    super::RESET_ASKED..super::RESET_ASKED + 4,
    super::DEVICE..super::DEVICE + 8,
    super::PHASES..super::PHASES + 8,
    super::MIXER..super::MIXER + 8,
    super::POOL_USED..super::POOL_USED + 8,
    super::POOL_SIZE..super::POOL_SIZE + 8,
];

/// A value for one place, or the word that it stays the title's.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Item {
    pub(super) name: Cow<'static, str>,
    pub(super) place: Place,
    pub(super) kind: Kind,
    pub(super) rule: Rule,
    /// The value's bits; `None` for `<name>=title`.
    pub(super) bits: Option<u64>,
}

fn span(place: Place, kind: Kind) -> Option<Range<usize>> {
    match place {
        Place::Image(at) => Some(at..at + kind.size()),
        _ => None,
    }
}

fn meet(a: &Range<usize>, b: &Range<usize>) -> bool {
    a.start < b.end && b.start < a.end
}

impl Item {
    /// Whether two items are for the same bytes, or for some of the same.
    fn clashes(&self, other: &Item) -> bool {
        match (span(self.place, self.kind), span(other.place, other.kind)) {
            (Some(a), Some(b)) => meet(&a, &b),
            _ => self.place == other.place,
        }
    }
}

/// The items of one source: the switch, or the file.
#[derive(Debug, Default, PartialEq)]
pub(super) struct Asked {
    /// The word `off` stands in it.
    pub(super) off: bool,
    pub(super) items: Vec<Item>,
    /// What cannot be used, and why: the others count.
    pub(super) bad: Vec<String>,
}

/// The most items one source may have.
const MOST: usize = 64;

/// The most bad items that are named: each is a line of the log, and a file may be no list of values at all.
const MOST_BAD: usize = 16;

/// As much of `text` as a line of the log takes.
fn short(text: &str) -> &str {
    text.char_indices()
        .nth(48)
        .map_or(text, |(end, _)| &text[..end])
}

/// Reads the items of `text`: `<name>=<value>`, `@<hex offset>:<f32|i32|u32|u64|u8>=<value>`,
/// `task:<hex offset>/<hex hash>=<frames>` or `off`, parted by commas, semicolons, spaces or line ends; `#`
/// starts a comment that runs to the end of its line. Of two items for one place the later counts.
pub(super) fn parse(text: &str) -> Asked {
    let mut asked = Asked::default();
    let mut unnamed = 0usize;
    for line in text.trim_start_matches('\u{feff}').lines() {
        let line = line.split('#').next().unwrap_or_default();
        // Spaces around an equals sign part nothing.
        let line = line.split('=').map(str::trim).collect::<Vec<_>>().join("=");
        let parts = line.split(|c: char| matches!(c, ',' | ';') || c.is_whitespace());
        for word in parts.filter(|w| !w.is_empty()) {
            if word.eq_ignore_ascii_case("off") {
                asked.off = true;
                continue;
            }
            let why = match item(word) {
                Ok(_) if asked.items.len() == MOST => format!("more than {MOST} items"),
                Ok(item) => {
                    put(&mut asked.items, item);
                    continue;
                }
                Err(why) => why,
            };
            if asked.bad.len() == MOST_BAD {
                unnamed += 1;
            } else {
                asked.bad.push(format!("{}: {why}", short(word)));
            }
        }
    }
    if unnamed > 0 {
        asked.bad.push(format!("and {unnamed} more"));
    }
    asked
}

/// Has `item` among `items`, in place of what is there for the same bytes.
pub(super) fn put(items: &mut Vec<Item>, item: Item) {
    items.retain(|other| !other.clashes(&item));
    items.push(item);
}

/// The budget of streamed memory, with no value asked for.
pub(super) fn budget() -> Item {
    let named = NAMED.iter().find(|n| n.rule == Rule::Budget);
    named.expect("the budget has a name").item()
}

/// What the switch and the file say about the budget of streamed memory, the file before the switch.
pub(super) fn budget_by_hand(switch: &Asked, file: Option<&Asked>) -> ByHand {
    if file.is_some_and(|f| f.off) {
        return ByHand::Leave;
    }
    let mut items = file.iter().flat_map(|f| &f.items).chain(&switch.items);
    match items
        .find(|item| item.rule == Rule::Budget)
        .map(|item| item.bits)
    {
        None => ByHand::Nothing,
        Some(Some(bytes)) => ByHand::AtLeast(bytes),
        Some(None) => ByHand::Leave,
    }
}

/// What is to be held: the switch's items, the file's in place of those for the same place, and nothing
/// at all while the file says `off`.
pub(super) fn merged(switch: &Asked, file: Option<&Asked>) -> Vec<Item> {
    let mut all = switch.items.clone();
    if let Some(file) = file {
        if file.off {
            return Vec::new();
        }
        for item in &file.items {
            put(&mut all, item.clone());
        }
    }
    all.retain(|item| item.bits.is_some());
    all
}

fn item(word: &str) -> Result<Item, String> {
    let (name, value) = word.split_once('=').ok_or_else(|| {
        let kinds = Kind::ALL.map(Kind::word).join("|");
        format!("expected <name>=<value>, @<hex offset>:<{kinds}>=<value>, task:<hex offset>/<hex hash>=<n> or off")
    })?;
    let task = name.strip_prefix("task:").map(task).transpose()?;
    let mut item = match name.strip_prefix('@') {
        _ if task.is_some() => task.ok_or("no task")?,
        Some(at) => anywhere(at)?,
        None => NAMED
            .iter()
            .find(|n| n.name.eq_ignore_ascii_case(name))
            .map(Named::item)
            .ok_or("no value of that name is known")?,
    };
    if value.eq_ignore_ascii_case("title") {
        return Ok(item);
    }
    let kind = item.kind;
    let bits = kind
        .bits(value)
        .ok_or_else(|| format!("{} is no {}", short(value), kind.word()))?;
    if let Some(named) = NAMED.iter().find(|n| n.name == item.name) {
        let (least, most) = named.range;
        if !(least..=most).contains(&kind.number(bits)) {
            return Err(format!("{} goes from {least} to {most}", named.name));
        }
    }
    if matches!(item.place, Place::Task { .. }) && bits > TASK_MOST {
        return Err(format!("a task goes from 0 (never) to {TASK_MOST}"));
    }
    item.bits = Some(bits);
    Ok(item)
}

impl Named {
    fn item(&self) -> Item {
        let (name, place) = (Cow::Borrowed(self.name), self.place);
        Item {
            name,
            place,
            kind: self.kind,
            rule: self.rule,
            bits: None,
        }
    }
}

/// The most frames of which a task runs in one.
const TASK_MOST: u64 = 16;

/// The task `<hex offset of its graph's word>/<hex hash>` names: its value is of how many frames it runs in one,
/// 0 for none.
fn task(text: &str) -> Result<Item, String> {
    let hex = |digits: &str| {
        let digits = digits.strip_prefix("0x").unwrap_or(digits);
        u64::from_str_radix(digits, 16).ok()
    };
    let wrong = || "expected task:<hex offset>/<hex hash>=<frames>";
    let (graph, hash) = text.split_once('/').ok_or_else(wrong)?;
    let graph = hex(graph).ok_or_else(wrong)? as usize;
    let hash = hex(hash)
        .and_then(|h| u32::try_from(h).ok())
        .ok_or_else(wrong)?;
    if graph % 8 != 0 || !(DATA.contains(&graph) && DATA.contains(&(graph + 7))) {
        return Err("the graph's word lies outside the title's writable data".into());
    }
    Ok(Item {
        name: Cow::Owned(format!("task:{graph:X}/{hash:08X}")),
        place: Place::Task { graph, hash },
        kind: U32,
        rule: Rule::Free,
        bits: None,
    })
}

/// The place `<hex offset>:<type>` names. One that has a name is that name's, with its range and rule.
fn anywhere(text: &str) -> Result<Item, String> {
    let (at, kind) = text
        .split_once(':')
        .ok_or("expected @<hex offset>:<type>=<value>")?;
    let kind = Kind::ALL
        .into_iter()
        .find(|k| kind.eq_ignore_ascii_case(k.word()))
        .ok_or("the type is f32, i32, u32, u64 or u8")?;
    let digits = at.strip_prefix("0x").unwrap_or(at);
    let at = usize::from_str_radix(digits, 16).map_err(|_| "the offset is no hex number")?;
    if at % kind.size() != 0 {
        return Err(format!("a {} lies at a multiple of its size", kind.word()));
    }
    if !(DATA.contains(&at) && DATA.contains(&(at + kind.size() - 1))) {
        let Range { start, end } = DATA;
        return Err(format!(
            "outside the title's writable data (+{start:#x} to +{end:#x})"
        ));
    }
    let here = at..at + kind.size();
    let over = |n: &&Named| span(n.place, n.kind).is_some_and(|s| meet(&s, &here));
    match NAMED.iter().find(over) {
        Some(n) if n.place == Place::Image(at) && n.kind == kind => return Ok(n.item()),
        Some(n) => return Err(format!("that is {}, a {}", n.name, n.kind.word())),
        None => {}
    }
    if KEPT.iter().any(|k| meet(k, &here)) {
        return Err("a word this feature itself goes by".into());
    }
    let name = Cow::Owned(format!("@{at:X}:{}", kind.word()));
    Ok(Item {
        name,
        place: Place::Image(at),
        kind,
        rule: Rule::Free,
        bits: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bits(asked: &Asked, name: &str) -> Option<u64> {
        asked
            .items
            .iter()
            .find(|i| i.name == name)
            .and_then(|i| i.bits)
    }

    /// The bits of a float, as an item has them.
    fn float(value: f32) -> u64 {
        u64::from(value.to_bits())
    }

    #[test]
    fn items_are_names_or_places_with_a_type() {
        let asked =
            parse("sun_min=1e9,cascades=0xF1,cascade_limit=3,@A95E010:f32=0.8,@0xa95e014:u32=0");
        assert_eq!(asked.bad, Vec::<String>::new());
        assert!(!asked.off);
        assert_eq!(asked.items.len(), 5);
        assert_eq!(bits(&asked, "sun_min"), Some(float(1e9)));
        assert_eq!(bits(&asked, "cascades"), Some(0xF1));
        assert_eq!(bits(&asked, "cascade_limit"), Some(3));
        assert_eq!(bits(&asked, "@A95E010:f32"), Some(float(0.8)));
        assert_eq!(bits(&asked, "@A95E014:u32"), Some(0));
        // Signs, hex in every whole type, and an i32 below nought.
        let asked = parse("hair_step=-4 @A95E010:i32=-5 @A95E014:i32=0xFFFFFFFE @A95E018:u8=255");
        assert_eq!(asked.bad, Vec::<String>::new());
        let all: Vec<u64> = asked.items.iter().filter_map(|i| i.bits).collect();
        assert_eq!(all, [float(-4.0), 0xFFFF_FFFB, 0xFFFF_FFFE, 255]);
        // Eight bytes, and the two names that are no plain word of the data.
        let asked = parse("tex_budget=0x90000000 meters=0 @A95E010:u64=0xFFFFFFFFFFFFFFFF");
        assert_eq!(asked.bad, Vec::<String>::new());
        let all: Vec<u64> = asked.items.iter().filter_map(|i| i.bits).collect();
        assert_eq!(all, [2304 << 20, 0, u64::MAX]);
        assert_eq!(asked.items[0].rule, Rule::Budget);
        assert_eq!(asked.items[1].place, Place::Meters);
        // Nothing asked for is nothing.
        for empty in ["", "  \n ,, ;\n", "# sun_min=1e9\n"] {
            assert_eq!(parse(empty), Asked::default(), "{empty:?}");
        }
    }

    #[test]
    fn a_file_has_lines_comments_and_spaces() {
        let text = "\u{feff}# the prison window, 23 December\r\n\
                    sun_min = 1e9   # no sun shadow\r\n\
                    lod0=0.5 lod1 =0.6, lod2= 0.6;lod3=0.7\r\n\
                    \t@A95E010:f32 = -0.3\r\n\
                    \r\n\
                    #rt_off=1\r\n\
                    reflections=title\r\n";
        let asked = parse(text);
        assert_eq!(asked.bad, Vec::<String>::new());
        let names: Vec<&str> = asked.items.iter().map(|i| &*i.name).collect();
        let expected = [
            "sun_min",
            "lod0",
            "lod1",
            "lod2",
            "lod3",
            "@A95E010:f32",
            "reflections",
        ];
        assert_eq!(names, expected);
        assert_eq!(bits(&asked, "lod1"), Some(float(0.6)));
        assert_eq!(bits(&asked, "reflections"), None);
    }

    #[test]
    fn a_bad_item_is_named_and_the_others_count() {
        for (word, why) in [
            ("sunmin=1", "no value of that name"),
            ("lod0", "expected <name>=<value>"),
            ("=5", "no value of that name"),
            ("lod0=", "is no f32"),
            ("lod0=half", "is no f32"),
            ("lod0=nan", "is no f32"),
            ("sun_min=1e40", "is no f32"),
            ("lod0=0", "goes from 0.1 to 4"),
            ("cascade_limit=5", "goes from 2 to 4"),
            ("cascade_limit=2.5", "is no i32"),
            ("cascades=256", "is no u8"),
            ("reflections=2", "goes from 0 to 1"),
            ("@A15E200=1", "expected @<hex offset>:<type>=<value>"),
            ("@A15E200:f64=1", "the type is"),
            ("@lod:f32=1", "no hex number"),
            ("@A15E201:f32=1", "multiple of its size"),
            ("@A95E014:u64=1", "multiple of its size"),
            ("@A95E010:u64=-1", "is no u64"),
            ("@A95E010:u32=0x100000000", "is no u32"),
            // Bytes, not MiB; and never more than the title's own.
            ("tex_budget=2304", "goes from 1879048192 to 4170186752"),
            ("tex_budget=0x100000000", "goes from 1879048192"),
            ("meters=17", "goes from 0 to 16"),
            ("queue_mask=65536", "goes from 0 to 65535"),
            ("queue_mask=-1", "is no u32"),
            ("queue_mask=0.5", "is no u32"),
            // Code, read-only data, just past the data, another section.
            ("@146DA20:u8=0", "outside the title's writable data"),
            ("@61ECC90:u32=0", "outside the title's writable data"),
            ("@ABCE398:u8=0", "outside the title's writable data"),
            ("@AF40000:u32=0", "outside the title's writable data"),
            (
                "@FFFFFFFFFFFFFFFC:u32=0",
                "outside the title's writable data",
            ),
            // A named place by another type, or a part of it, would go round its rule.
            ("@876E10C:u32=0", "that is reflections, a u8"),
            ("@84DDBE0:f32=1", "that is cascade_limit, a i32"),
            ("@84DDBE1:u8=1", "that is cascade_limit, a i32"),
            ("@76B8FE0:u8=0", "that is queue_mask, a u32"),
            ("@76B8FE2:u8=0", "that is queue_mask, a u32"),
            ("@76B8FE0:u64=0", "that is queue_mask, a u32"),
            // The words the feature goes by.
            ("@75DE420:u8=1", "itself goes by"),
            ("@75DE454:u32=0", "itself goes by"),
            ("@983C0E0:u32=0", "itself goes by"),
            ("@A924088:u64=0", "itself goes by"),
            ("@98D26D8:u64=0", "itself goes by"),
        ] {
            let asked = parse(&format!("lod1=0.5,{word},lod2=0.5"));
            assert_eq!(asked.bad.len(), 1, "{word}");
            assert!(
                asked.bad[0].starts_with(word) && asked.bad[0].contains(why),
                "{:?}",
                asked.bad
            );
            let names: Vec<&str> = asked.items.iter().map(|i| &*i.name).collect();
            assert_eq!(names, ["lod1", "lod2"], "{word}");
        }
        // The last byte of the data is a place; so is one in hex with a named one's offset and type,
        // which is that one.
        assert_eq!(parse("@ABCE397:u8=1").bad, Vec::<String>::new());
        let asked = parse("@876E10C:u8=0");
        assert_eq!(
            (&*asked.items[0].name, asked.items[0].rule),
            ("reflections", Rule::Targets)
        );
        assert!(parse("@84DDBE0:i32=9").bad[0].contains("goes from 2 to 4"));
        // Too many.
        let many: String = (0..70)
            .map(|i| format!("@{:X}:u32=1 ", 0xA95_E000 + 4 * i))
            .collect();
        let asked = parse(&many);
        assert_eq!((asked.items.len(), asked.bad.len()), (MOST, 70 - MOST));
    }

    /// Each bad item is a line in the phone's log: a file that is no list of values must not fill it.
    #[test]
    fn a_text_that_is_no_list_of_values_is_not_said_word_by_word() {
        let asked = parse(&"x ".repeat(32 << 10));
        assert!(asked.bad.len() <= 17, "{}", asked.bad.len());
        assert_eq!(asked.bad.last().unwrap(), "and 32752 more");
        let long: usize = parse(&"\u{fffd}".repeat(20_000))
            .bad
            .iter()
            .map(String::len)
            .sum();
        assert!(long < 500, "{long}");
        // The good ones among them count, and a list with a few bad ones is said whole.
        assert_eq!(
            parse(&format!("{} lod0=0.5", "x ".repeat(500))).items.len(),
            1
        );
        assert_eq!(parse("a b c").bad.len(), 3);
    }

    /// Any text: no panic, and never an item outside the writable data, on a word the feature goes by, or two
    /// for the same bytes.
    #[test]
    fn no_text_gives_an_item_that_may_not_be() {
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let mut random = move |below: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % below
        };
        const PLACES: [&str; 12] = [
            "@84DDBE0",
            "@84DDBE2",
            "@75DE420",
            "@75DE424",
            "@98D26D8",
            "@67E2000",
            "@67E1FFF",
            "@ABCE397",
            "@0xABCE394",
            "@FFFFFFFFFFFFFFFF",
            "lod0",
            "meters",
        ];
        const REST: [&str; 14] = [
            ":u8=", ":u32=", ":u64=", ":i32=", ":f32=", "=", "=", "title", "3", "-1", "off", " ",
            "@", "\u{e9}",
        ];
        let mut some = 0;
        for _ in 0..200_000 {
            let mut text = String::new();
            for _ in 0..1 + random(3) {
                text += PLACES[random(12) as usize];
                for _ in 0..2 + random(2) {
                    text += REST[random(14) as usize];
                }
                text += [" ", ",", ""][random(3) as usize];
            }
            let asked = parse(&text);
            some += asked.items.len();
            for (i, item) in asked.items.iter().enumerate() {
                if let Some(here) = span(item.place, item.kind) {
                    assert!(DATA.start <= here.start && here.end <= DATA.end, "{text}");
                    assert!(here.start.is_multiple_of(item.kind.size()), "{text}");
                    assert!(!KEPT.iter().any(|k| meet(k, &here)), "{text}");
                }
                assert!(
                    !asked.items[i + 1..].iter().any(|o| o.clashes(item)),
                    "{text}"
                );
            }
        }
        assert!(some > 1000, "{some}");
    }

    #[test]
    fn the_later_item_and_the_file_win_place_by_place() {
        let asked = parse("lod0=0.5 lod0=0.8 @A95E010:u32=1 @A95E012:u8=2");
        let left: Vec<_> = asked.items.iter().map(|i| (&*i.name, i.bits)).collect();
        assert_eq!(left, [("lod0", Some(float(0.8))), ("@A95E012:u8", Some(2))]);

        let switch = parse("sun_min=1e9,lod0=0.5,rt_off=1,traffic=0.5");
        let held = |file: Option<&str>| {
            let items = merged(&switch, file.map(parse).as_ref());
            let mut names: Vec<String> = items
                .iter()
                .map(|i| format!("{}={}", i.name, i.kind.show(i.bits.unwrap())))
                .collect();
            names.sort();
            names
        };
        assert_eq!(
            held(None),
            ["lod0=0.5", "rt_off=1", "sun_min=1000000000", "traffic=0.5"]
        );
        assert_eq!(held(Some("")), held(None));
        assert_eq!(
            held(Some("rt_off=0\n@84DDBF0:f32=2\ntraffic=title\nparked=0")),
            ["lod0=0.5", "parked=0", "rt_off=0", "sun_min=2"]
        );
        assert_eq!(held(Some("parked=0 off")), Vec::<String>::new());
        assert!(parse("OFF").off && parse("off,lod0=1").off);
    }

    /// What growth (`stream_budget::grow`) goes by: the file before the switch, and nothing grows beside the word
    /// `title` or the word `off` in the file.
    #[test]
    fn the_budget_asked_for_by_hand_is_the_files_and_then_the_switchs() {
        let hand = |switch: &str, file: Option<&str>| {
            budget_by_hand(&parse(switch), file.map(parse).as_ref())
        };
        assert_eq!(hand("lod0=0.5", Some("lod1=0.5")), ByHand::Nothing);
        assert_eq!(
            hand("tex_budget=0x90000000", None),
            ByHand::AtLeast(2304 << 20)
        );
        assert_eq!(
            hand("tex_budget=0x90000000", Some("tex_budget=2684354560")),
            ByHand::AtLeast(2560 << 20)
        );
        assert_eq!(
            hand("tex_budget=0x90000000", Some("lod0=1")),
            ByHand::AtLeast(2304 << 20)
        );
        // Its address with its type is the name.
        assert_eq!(
            hand("@9C3E060:u64=0x90000000", None),
            ByHand::AtLeast(2304 << 20)
        );
        for leave in ["tex_budget=title", "lod0=1 off", "@9C3E060:u64=title"] {
            assert_eq!(
                hand("tex_budget=0x90000000", Some(leave)),
                ByHand::Leave,
                "{leave}"
            );
        }
        assert_eq!(hand("tex_budget=title", None), ByHand::Leave);
    }

    #[test]
    fn every_named_place_lies_whole_in_the_writable_data() {
        for (i, n) in NAMED.iter().enumerate() {
            if let Place::Image(at) = n.place {
                assert_eq!(at % n.kind.size(), 0, "{}", n.name);
                assert!(
                    DATA.contains(&at) && DATA.contains(&(at + n.kind.size() - 1)),
                    "{}",
                    n.name
                );
                let here = at..at + n.kind.size();
                assert!(!KEPT.iter().any(|k| meet(k, &here)), "{}", n.name);
            }
            assert!(n.range.0 < n.range.1, "{}", n.name);
            assert!(
                !n.name
                    .contains(|c: char| c.is_ascii_uppercase() || c == '@'),
                "{}",
                n.name
            );
            for other in &NAMED[i + 1..] {
                assert_ne!(n.name, other.name);
                assert!(
                    !n.item().clashes(&other.item()),
                    "{} and {}",
                    n.name,
                    other.name
                );
            }
        }
    }

    /// `queue_mask` is the word the title's passes ask before they go to its second queue: a u32 of the image's
    /// data, by its name or by its place, from 0 (everything on one queue) to all sixteen bits, and with the rule
    /// that only clears bits. That rule is the cascades' too, and names neither: the cascades are their place.
    #[test]
    fn the_queue_mask_is_a_word_that_only_loses_bits() {
        let asked = parse("queue_mask=0 cascades=0xF1");
        assert_eq!(asked.bad, Vec::<String>::new());
        let mask = &asked.items[0];
        assert_eq!(
            (&*mask.name, mask.place, mask.kind, mask.rule, mask.bits),
            ("queue_mask", Place::Image(0x76B_8FE0), U32, Rule::Mask, Some(0))
        );
        for (text, value) in [
            ("queue_mask=0xDE4F", 0xDE4F),
            ("queue_mask=65535", 0xFFFF),
            ("QUEUE_MASK=1", 1),
            ("@76B8FE0:u32=0x4000", 0x4000),
            ("@0x76b8fe0:U32=0", 0),
        ] {
            let asked = parse(text);
            assert_eq!(asked.bad, Vec::<String>::new(), "{text}");
            assert_eq!(bits(&asked, "queue_mask"), Some(value), "{text}");
            assert_eq!(asked.items[0].rule, Rule::Mask, "{text}");
        }
        let own = parse("queue_mask=title");
        assert_eq!((own.items.len(), bits(&own, "queue_mask")), (1, None));
        // The word behind it is the title's latch of it (+0x2629530 writes it in every frame): another place.
        assert_eq!(&*parse("@76B8FE4:u32=0").items[0].name, "@76B8FE4:u32");
        let with_rule = |rule| {
            let named = NAMED.iter().filter(move |n| n.rule == rule);
            named.map(|n| n.name).collect::<Vec<_>>()
        };
        assert_eq!(with_rule(Rule::Mask), ["cascades", "queue_mask"]);
        let cascades = NAMED.iter().filter(|n| n.place == Place::Image(CASCADES));
        assert_eq!(cascades.map(|n| n.name).collect::<Vec<_>>(), ["cascades"]);
    }

    /// The sets the values are tried in on the phone.
    #[test]
    fn the_sets_tried_live_are_read_as_they_are_written_there() {
        for set in [
            "sun_min=1e9",
            "cascades=241",
            "rt_off=1",
            "reflections=0",
            "indirect=0",
            "people_lod=0.6",
            "lod0=0.5 lod1=0.6 lod2=0.6 lod3=0.7 lod4=0.8 lod5=0.5 lod6=0.8",
            "meters=0 sound_low_now=1 sound_mask=3 voices=32 tex_distance=0.5 cascade_dist=0.75 far_faces=5",
            "people=0.5 people2=0.5 scenario_people=0.5 scenario2=0.5 traffic=0.5 parked=0.5",
            "stream_dist_a=4 stream_dist_b=4 hair_step=-8 anim_far=20 vehicle_lod=0.5 people_share=0.5",
            "tex_budget=2415919104",
            "far_faces=0 people=0 traffic=0 lamp_views=3 lamp_distance=0.6 decal_dist=0.35 motion=0",
            "queue_mask=0",
        ] {
            let asked = parse(set);
            assert_eq!(asked.bad, Vec::<String>::new(), "{set}");
            assert_eq!(asked.items.len(), set.split(' ').count(), "{set}");
        }
    }
}
