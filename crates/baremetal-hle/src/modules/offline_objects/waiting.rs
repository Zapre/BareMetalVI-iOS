//! What the title has asked its loader for and has not got (`BAREMETAL_OBJECTS_WAITING`): a wall that is missing
//! from the picture is either in this list, with where its bytes are, or the title thinks that it has it.

use super::*;
use std::time::Duration;

/// The state of an entry whose object is there.
const LOADED: u16 = 5;
/// Objects whose place is worked out in one look, at most.
const PLACES: usize = 24;

/// An object that was not there at the last look.
#[derive(Clone, Copy, Debug)]
struct Wait {
    since: Duration,
    told: bool,
}

/// The objects waited for, between two looks.
#[derive(Default)]
pub struct Waits(BTreeMap<u32, Wait>);

/// An object that has been waited for too long.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Late {
    pub id: u32,
    pub kind: u8,
    /// 1: counts what it needs, 2: waits for that, 3: ready to be read, 4: being read.
    pub state: u16,
    /// The start of its bytes and how many they are, where the title's functions say so.
    pub place: Option<(Range, u64)>,
}

/// One look at the loader's entries.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Look {
    pub entries: u32,
    /// How many are in each state.
    pub states: [u32; 16],
    /// How many have been waited for too long, and those of them that were not told before.
    pub late: u32,
    pub new: Vec<Late>,
    /// Objects told before that are there now, and how long they took.
    pub came: Vec<(u32, Duration)>,
}

impl Loader {
    /// Looks through the loader's entries at time `now`, on the title's main thread. `None` while a walk runs.
    pub fn look<H: Host>(&self, h: &H, waits: &mut Waits, now: Duration, after: Duration) -> Option<Look> {
        let manager = r64(self.base + MANAGER);
        if manager == 0 || r32(manager + 0x10) != 0 {
            return None;
        }
        let mut look = Look::default();
        let mut before = std::mem::take(&mut waits.0);
        let mut late = Vec::new();
        self.locked(h, || {
            for shard in 0..u64::from(SHARDS) {
                let table = manager + 0x20 + shard * 0xA0 + 16 * u64::from(r32(manager + 0x14));
                let entries = r64(table + 8);
                for i in 0..if entries == 0 { 0 } else { u64::from(r32(table + 4)) } {
                    let entry = entries + i * ENTRY as u64;
                    let (id, state) = (r32(entry) & ID, state(entry));
                    look.entries += 1;
                    look.states[usize::from(state)] += 1;
                    let known = before.remove(&id);
                    if state >= LOADED {
                        look.came.extend(known.filter(|w| w.told && state == LOADED).map(|w| (id, now.saturating_sub(w.since))));
                        continue;
                    }
                    let mut wait = known.unwrap_or(Wait { since: now, told: false });
                    if now.saturating_sub(wait.since) >= after {
                        look.late += 1;
                        if !wait.told && late.len() < PLACES {
                            wait.told = true;
                            late.push((id, r8(entry + 0x16), state));
                        }
                    }
                    waits.0.insert(id, wait);
                }
            }
        });
        look.new = late.into_iter().map(|(id, kind, state)| Late { id, kind, state, place: self.place(h, id, kind) }).collect();
        Some(look)
    }

    fn place<H: Host>(&self, h: &H, id: u32, kind: u8) -> Option<(Range, u64)> {
        let kinds = r64(self.base + KINDS);
        let of = (0..u64::from(r16(self.base + KIND_COUNT))).map(|k| r64(kinds + 8 * k)).find(|&k| k != 0 && number(k) == kind)?;
        let (ranges, _) = self.ranges(h, id, of, kind, self.handle(id)?)?;
        Some((*ranges.first()?, ranges.iter().map(|r| u64::from(r.len)).sum()))
    }
}
