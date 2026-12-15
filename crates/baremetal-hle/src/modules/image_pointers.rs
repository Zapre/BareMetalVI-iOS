//! A watch on the pointers into the title's image that its writable sections hold
//! (`BAREMETAL_WATCH_IMAGE_POINTERS`): says when one of them has its low half zeroed, which word, what it
//! pointed to, and in which interval.
//!
//! Why. Three phone runs ended on a pointer that read 0x100000000: a job's function pointer (the title's
//! job runner, image +0x63cd0, called it), a vtable pointer (a read through 0x100000008, +0x4e98dd0) and an
//! element of an array of pointers in the image's own data (+0x25e5000 read through it). The image is at
//! 0x140000000, so a pointer to its code or data reads 0x00000001_4xxxxxxx, and with its low four bytes
//! zeroed it reads exactly 0x100000000. Something stores four zero bytes over the low half of such
//! pointers. This watch finds every pointer it hits in the image's data, not only the one the title next
//! uses, and when: the list says what kind of word is hit, and the interval which host calls to look at.
//!
//! How. A full scan of the resident pages of the image's writable sections notes every word that points
//! into the image (its place and its target). Every `CHECK` the noted words are read again: one that reads
//! 0x100000000 is logged with what it pointed to and the words around it; one that points elsewhere in the
//! image is noted anew; one that holds something else is dropped. Every `every` a full scan notes the
//! pointers anew. Only a word this watch saw hold a pointer is ever logged: a phone run showed 256 words of
//! the title's own data that read 0x100000000 legitimately (pairs of 32-bit numbers, pages made resident
//! after the first scan) and used up the lines. Reading only; pages that are not resident are skipped
//! (`mincore`), so the scan makes no memory resident.
//!
//! Cost: one scan of the image's writable sections (about 70 MB, the resident part of it) every `every`,
//! and a read of each noted word every `CHECK`. Off by default.

use std::time::Duration;

/// The value a pointer into the image reads with its low half zeroed.
pub const ZEROED: u64 = 0x1_0000_0000;
/// Between two reads of the noted words.
const CHECK: Duration = Duration::from_millis(100);
/// Lines of hits at most.
const MOST_LINES: u32 = 256;

/// The switch's value: seconds between full scans, 1 to 600; unset, empty, `0` or `off` is off.
pub fn parse(raw: Option<&str>) -> Result<Option<Duration>, String> {
    match raw.map(str::trim) {
        None | Some("" | "0" | "off") => Ok(None),
        Some(v) => match v.parse::<u64>() {
            Ok(s) if (1..=600).contains(&s) => Ok(Some(Duration::from_secs(s))),
            _ => Err(format!("BAREMETAL_WATCH_IMAGE_POINTERS={v}: seconds from 1 to 600, or 0")),
        },
    }
}

/// A writable section of the image: its offset from the image's base and its length.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Section {
    pub rva: u32,
    pub len: u32,
}

/// The image's size and its writable sections, from its PE headers. `read32` gives the four bytes at an
/// offset from the image's base.
pub fn layout(read32: &dyn Fn(u32) -> u32) -> Option<(u32, Vec<Section>)> {
    const WRITABLE: u32 = 0x8000_0000;
    let nt = read32(0x3c);
    if read32(nt) != 0x4550 {
        return None;
    }
    let sections = read32(nt + 4) >> 16 & 0xffff;
    let optional = read32(nt + 20) & 0xffff;
    let size = read32(nt + 24 + 0x38);
    let table = nt + 24 + optional;
    let writable = (0..sections)
        .map(|i| table + 40 * i)
        .filter(|&s| read32(s + 36) & WRITABLE != 0)
        .map(|s| Section { rva: read32(s + 12), len: read32(s + 8) })
        .filter(|s| s.len != 0 && s.rva.checked_add(s.len).is_some_and(|end| end <= size))
        .collect();
    Some((size, writable))
}

/// A word that points into the image: its offset from the base, and the offset it points to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Noted {
    pub at: u32,
    pub target: u32,
}

/// What became of a noted word when it was read again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Now {
    Same,
    /// Points elsewhere in the image.
    Moved(u32),
    /// Its low half zeroed: reads [`ZEROED`].
    Zeroed,
    /// Holds something that is no pointer into the image.
    Gone,
}

/// What the word `value` is, for a word that pointed to `target` of an image of `size` bytes at `base`.
pub fn now(value: u64, target: u32, base: u64, size: u32) -> Now {
    if value == ZEROED {
        return Now::Zeroed;
    }
    match value.checked_sub(base) {
        Some(off) if off < u64::from(size) => {
            if off as u32 == target {
                Now::Same
            } else {
                Now::Moved(off as u32)
            }
        }
        _ => Now::Gone,
    }
}

/// The words of `words` (read from offset `from` of the image) that point into an image of `size` bytes at
/// `base`, and those that read [`ZEROED`].
pub fn scan(words: &[u64], from: u32, base: u64, size: u32, noted: &mut Vec<Noted>, zeroed: &mut Vec<u32>) {
    for (k, &w) in words.iter().enumerate() {
        let at = from + 8 * k as u32;
        if w == ZEROED {
            zeroed.push(at);
        } else if let Some(off) = w.checked_sub(base)
            && off < u64::from(size)
        {
            noted.push(Noted { at, target: off as u32 });
        }
    }
}

#[cfg(all(target_vendor = "apple", target_arch = "aarch64"))]
pub use sys::start;

#[cfg(all(target_vendor = "apple", target_arch = "aarch64"))]
mod sys {
    use super::{CHECK, MOST_LINES, Noted, Now, Section, ZEROED, layout, now, parse, scan};
    use std::collections::HashSet;
    use std::time::{Duration, Instant};

    /// Starts the watch if the switch asks for it. Once.
    pub fn start() {
        static STARTED: std::sync::Once = std::sync::Once::new();
        STARTED.call_once(|| {
            let raw = baremetal_core::switches::WATCH_IMAGE_POINTERS.var().ok();
            let every = match parse(raw.as_deref()) {
                Ok(Some(every)) => every,
                Ok(None) => return,
                Err(why) => return tracing::warn!("image pointers: {why}; not watched"),
            };
            let spawned = std::thread::Builder::new().name("image pointers".into()).spawn(move || {
                crate::thread_class::bookkeeping();
                watch(every)
            });
            if let Err(error) = spawned {
                tracing::warn!(%error, "image pointers: no thread for the watch");
            }
        });
    }

    /// The resident pages of `[at, at + len)`, as runs of host pages: (offset into the range, length).
    fn resident(at: usize, len: usize) -> Vec<(usize, usize)> {
        // SAFETY: asks the page size.
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as usize;
        let first = at & !(page - 1);
        let end = (at + len).div_ceil(page) * page;
        let pages = (end - first) / page;
        let mut vec = vec![0u8; pages];
        // SAFETY: `vec` has a byte for each page of the range, which is the image's own mapping.
        if unsafe { libc::mincore(first as *const libc::c_void, end - first, vec.as_mut_ptr().cast()) } != 0 {
            return Vec::new();
        }
        let mut runs: Vec<(usize, usize)> = Vec::new();
        for (i, &v) in vec.iter().enumerate() {
            if v & 1 == 0 {
                continue;
            }
            let (from, to) = ((first + i * page).max(at), (first + (i + 1) * page).min(at + len));
            match runs.last_mut() {
                Some(last) if last.0 + last.1 == from - at => last.1 += to - from,
                _ => runs.push((from - at, to - from)),
            }
        }
        runs
    }

    /// One full scan: the noted words and the words that read [`ZEROED`], resident pages only.
    fn full(base: usize, size: u32, sections: &[Section]) -> (Vec<Noted>, Vec<u32>) {
        let (mut noted, mut zeroed) = (Vec::new(), Vec::new());
        for s in sections {
            let start = (s.rva as usize).next_multiple_of(8);
            let end = s.rva as usize + s.len as usize;
            for (off, len) in resident(base + start, end - start) {
                let from = start + off;
                let copy: Vec<u64> = (0..len / 8)
                    // SAFETY: resident pages of the image's writable section, mapped for its life; a word is
                    // read whole, and one the title writes meanwhile only looks changed for one look.
                    .map(|k| unsafe { std::ptr::read_volatile((base + from + 8 * k) as *const u64) })
                    .collect();
                scan(&copy, from as u32, base as u64, size, &mut noted, &mut zeroed);
            }
        }
        (noted, zeroed)
    }

    fn words_around(base: usize, at: u32, size: u32) -> (Vec<String>, Vec<String>) {
        let word = |k: i64| -> String {
            let off = i64::from(at) + 8 * k;
            if off < 0 || off as u64 + 8 > u64::from(size) {
                return "-".into();
            }
            // SAFETY: inside the image's mapping.
            format!("{:x}", unsafe { std::ptr::read_volatile((base + off as usize) as *const u64) })
        };
        ((-4..0).map(word).collect(), (1..5).map(word).collect())
    }

    fn watch(every: Duration) {
        let base = loop {
            std::thread::sleep(Duration::from_millis(200));
            if let Some(Some(base)) = super::super::stream_budget::image() {
                break base;
            }
            if let Some(None) = super::super::stream_budget::image() {
                return tracing::warn!("image pointers: the title is not the build this watch knows; not watched");
            }
        };
        // SAFETY: the mapped image's headers.
        let read32 = |off: u32| unsafe { ((base + off as usize) as *const u32).read_unaligned() };
        let Some((size, sections)) = layout(&read32) else {
            return tracing::warn!("image pointers: the image's headers are not as expected; not watched");
        };
        let began = Instant::now();
        let (mut noted, zeroed) = full(base, size, &sections);
        tracing::info!(
            sections = sections.len(),
            bytes = sections.iter().map(|s| u64::from(s.len)).sum::<u64>(),
            pointers = noted.len(),
            already_zeroed = zeroed.len(),
            every_s = every.as_secs(),
            "image pointers: the pointers into the image that its writable sections hold are watched (BAREMETAL_WATCH_IMAGE_POINTERS)"
        );
        let (mut said, mut lines) = (HashSet::new(), 0u32);
        let mut last_full = Instant::now();
        let mut last_look = Instant::now();
        let mut say = |at: u32, what: String, since: Instant| {
            if !said.insert(at) || lines >= MOST_LINES {
                return;
            }
            lines += 1;
            let (before, after) = words_around(base, at, size);
            tracing::error!(
                "image pointers: the word at image+{at:#x} reads {ZEROED:#x} now: {what}; it changed between {} and {} ms of the watch; the 4 words before it {before:?}, the 4 after {after:?}",
                since.saturating_duration_since(began).as_millis(),
                began.elapsed().as_millis(),
            );
        };
        loop {
            std::thread::sleep(CHECK);
            let look = Instant::now();
            noted.retain_mut(|n| {
                // SAFETY: a word of the image's writable section that was resident; reading it may page it in.
                let value = unsafe { std::ptr::read_volatile((base + n.at as usize) as *const u64) };
                match now(value, n.target, base as u64, size) {
                    Now::Same => true,
                    Now::Moved(target) => {
                        n.target = target;
                        true
                    }
                    Now::Zeroed => {
                        say(n.at, format!("it pointed to image+{:#x}, whose low half was zeroed", n.target), last_look);
                        false
                    }
                    Now::Gone => false,
                }
            });
            last_look = look;
            if last_full.elapsed() >= every {
                // Pointers written since the last scan, and pages made resident since, are noted now.
                noted = full(base, size, &sections).0;
                last_full = Instant::now();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: u64 = 0x1_4000_0000;
    const SIZE: u32 = 0x0a00_0000;

    #[test]
    fn the_switch() {
        assert_eq!(parse(None), Ok(None));
        assert_eq!(parse(Some("0")), Ok(None));
        assert_eq!(parse(Some(" 2 ")), Ok(Some(Duration::from_secs(2))));
        assert!(parse(Some("601")).is_err());
        assert!(parse(Some("x")).is_err());
    }

    #[test]
    fn a_pointer_with_its_low_half_zeroed_is_told_from_one_that_moved_or_went() {
        assert_eq!(now(BASE + 0x100, 0x100, BASE, SIZE), Now::Same);
        assert_eq!(now(BASE + 0x200, 0x100, BASE, SIZE), Now::Moved(0x200));
        assert_eq!(now(ZEROED, 0x100, BASE, SIZE), Now::Zeroed);
        assert_eq!(now(0x72_69c1_1f00, 0x100, BASE, SIZE), Now::Gone);
        assert_eq!(now(BASE + u64::from(SIZE), 0x100, BASE, SIZE), Now::Gone);
    }

    #[test]
    fn a_scan_notes_pointers_into_the_image_and_zeroed_words() {
        let words = [0, BASE + 0x63cd0, ZEROED, 0x72_0000_0000, BASE + u64::from(SIZE) - 1];
        let (mut noted, mut zeroed) = (Vec::new(), Vec::new());
        scan(&words, 0x1000, BASE, SIZE, &mut noted, &mut zeroed);
        assert_eq!(noted, vec![Noted { at: 0x1008, target: 0x63cd0 }, Noted { at: 0x1020, target: SIZE - 1 }]);
        assert_eq!(zeroed, vec![0x1010]);
    }

    #[test]
    fn the_layout_is_read_from_the_headers() {
        // A PE header at 0x80 with two sections, the second writable.
        let mut image = vec![0u8; 0x400];
        let put = |image: &mut Vec<u8>, at: usize, v: u32| image[at..at + 4].copy_from_slice(&v.to_le_bytes());
        put(&mut image, 0x3c, 0x80);
        put(&mut image, 0x80, 0x4550);
        put(&mut image, 0x84, 2 << 16);
        put(&mut image, 0x80 + 20, 0xf0);
        put(&mut image, 0x80 + 24 + 0x38, 0x9000);
        let table = 0x80 + 24 + 0xf0;
        put(&mut image, table + 8, 0x1000);
        put(&mut image, table + 12, 0x1000);
        put(&mut image, table + 36, 0x6000_0020);
        put(&mut image, table + 40 + 8, 0x3000);
        put(&mut image, table + 40 + 12, 0x5000);
        put(&mut image, table + 40 + 36, 0xc000_0040);
        let read32 = |off: u32| u32::from_le_bytes(image[off as usize..off as usize + 4].try_into().unwrap());
        assert_eq!(layout(&read32), Some((0x9000, vec![Section { rva: 0x5000, len: 0x3000 }])));
    }
}
