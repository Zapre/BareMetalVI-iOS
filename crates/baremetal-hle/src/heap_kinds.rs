//! What the blocks of the host heap are, the small ones too.
//!
//! `footprint: parts` says how much the heap holds, and [`crate::heap_watch`] whose the large
//! blocks of Rust code are. Metal, the GPU's driver and C code ask the system themselves, mostly
//! for some hundred bytes at a time. On the phone that was a gigabyte, it grew with the pictures
//! drawn, and nothing said what it was.
//!
//! `BAREMETAL_HEAP_OWNERS_KIB=<KiB>,<minutes>` has the footprint thread go through every block in
//! use of every malloc zone once in so many minutes, and write which sizes and which Objective-C
//! classes grew the most since the first time (blocks and MiB, and the change of both):
//!
//! ```text
//! footprint: heap kinds: 3401220 blocks of 1081.4 MiB in 5 zones (0 cut short), 900 s after the first count; what allocates waited 140 ms
//! footprint: heap kinds by size: 640: 812334 495.8 (+240112 +146.6); 48: 401220 18.4 (+1200 +0.1)
//! footprint: heap kinds by class, about: AGXTexture: 406112 247.9 (+120001 +73.2)
//! ```
//!
//! A zone is cut short when it says it could not go on: its numbers are then too low. A size is the
//! allocator's: a request of 592 bytes can be a block of 640. The classes are an
//! estimate from one page in sixteen: to know a block's class its first word has to be read, and
//! reading them all would bring what the system had compressed back into memory.
//!
//! The cost: every thread that allocates waits while a zone is walked (tenths of a second in all),
//! and the first count makes the runtime set up every class there is, which takes some MiB for good.

use std::collections::BTreeMap;
use std::ffi::{c_uint, c_void};

/// Blocks, and the bytes in them.
type Held = [u64; 2];
/// By kind: a slot of [`slot_of`], or a class's address.
type Kinds = BTreeMap<u64, Held>;

/// Blocks up to this size are told apart by sixteen bytes, larger ones by the power of two in them.
const FINE: usize = 32 << 10;
const FINE_SLOTS: usize = FINE / 16 + 1;
const SLOTS: usize = FINE_SLOTS + 25;

fn slot_of(bytes: usize) -> usize {
    match bytes {
        0..=FINE => bytes.div_ceil(16),
        _ => (FINE_SLOTS + (bytes / FINE).ilog2() as usize).min(SLOTS - 1),
    }
}

fn slot_name(slot: u64) -> String {
    match (slot as usize).checked_sub(FINE_SLOTS) {
        None => (slot * 16).to_string(),
        Some(k) => format!("over {} KiB", (FINE >> 10) << k),
    }
}

const PAGE: usize = 16 << 10;
/// The classes come from one page in so many.
const ONE_IN: u64 = 16;

fn is_read(page: usize) -> bool {
    ((page as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 32).is_multiple_of(ONE_IN)
}

/// One walk over the heap. It is filled while the zones are locked, so nothing here may ask for
/// memory once it is made.
pub(crate) struct Count<'a> {
    sizes: Vec<Held>,
    /// The addresses of all classes in rising order, and what was found of each.
    classes: &'a [u64],
    found: Vec<Held>,
    /// The bits of an object's first word that are its class's address.
    class_bits: u64,
    /// Fills the words from an address on; `false` if they cannot be read.
    read: &'a dyn Fn(u64, &mut [u64]) -> bool,
    /// The page read last, whether that worked, and its words.
    page: usize,
    readable: bool,
    words: Vec<u64>,
}

impl<'a> Count<'a> {
    fn new(classes: &'a [u64], class_bits: u64, read: &'a dyn Fn(u64, &mut [u64]) -> bool) -> Self {
        Self {
            sizes: vec![[0; 2]; SLOTS],
            classes,
            found: vec![[0; 2]; classes.len()],
            class_bits,
            read,
            page: 0,
            readable: false,
            words: vec![0; PAGE / 8],
        }
    }

    fn block(&mut self, start: usize, bytes: usize) {
        let add = |held: &mut Held| {
            held[0] += 1;
            held[1] += bytes as u64;
        };
        add(&mut self.sizes[slot_of(bytes)]);
        let page = start / PAGE;
        if !is_read(page) {
            return;
        }
        if page != self.page {
            self.page = page;
            self.readable = (self.read)((page * PAGE) as u64, &mut self.words);
        }
        if self.readable
            && let Ok(class) = self
                .classes
                .binary_search(&(self.words[start % PAGE / 8] & self.class_bits))
        {
            add(&mut self.found[class]);
        }
    }

    /// What was found, without the empty kinds: by size, and by class for the whole heap.
    fn kinds(&self) -> [Kinds; 2] {
        let sizes = (0..).zip(&self.sizes).map(|(slot, held)| (slot, *held));
        let classes = self.classes.iter().zip(&self.found);
        let classes = classes.map(|(class, held)| (*class, held.map(|n| n * ONE_IN)));
        let some = |(_, held): &(u64, Held)| held[0] != 0;
        [sizes.filter(some).collect(), classes.filter(some).collect()]
    }
}

/// What a zone calls with the blocks it has in use, some at a time (`vm_range_recorder_t`).
unsafe extern "C" fn record(
    _task: u32,
    count: *mut c_void,
    _kind: c_uint,
    ranges: *const [usize; 2],
    n: c_uint,
) {
    // SAFETY: `count` is the `Count` given with this function, which nobody else uses during the
    // walk, and `ranges` has `n` pairs of an address and a size.
    let (count, ranges) = unsafe {
        (
            &mut *count.cast::<Count>(),
            std::slice::from_raw_parts(ranges, n as usize),
        )
    };
    for &[start, bytes] in ranges {
        count.block(start, bytes);
    }
}

/// The `most` kinds that changed the most since `first`, by bytes, and the largest where none did.
fn changed(now: &Kinds, first: &Kinds, most: usize, name: impl Fn(u64) -> String) -> String {
    let of = |kinds: &Kinds, kind| kinds.get(&kind).copied().unwrap_or_default();
    let gone = first.keys().filter(|kind| !now.contains_key(kind));
    let mut all: Vec<_> = now
        .keys()
        .chain(gone)
        .map(|&kind| {
            let (held, then) = (of(now, kind), of(first, kind));
            let change: [i64; 2] = std::array::from_fn(|i| held[i] as i64 - then[i] as i64);
            (kind, held, change)
        })
        .collect();
    all.sort_by_key(|(_, held, change)| std::cmp::Reverse((change[1].unsigned_abs(), held[1])));
    let mib = |bytes: f64| bytes / f64::from(1 << 20);
    let one = |&(kind, held, change): &(u64, Held, [i64; 2])| {
        let (bytes, more) = (mib(held[1] as f64), mib(change[1] as f64));
        let name = name(kind);
        format!(
            "{name}: {} {bytes:.1} ({:+} {more:+.1})",
            held[0], change[0]
        )
    };
    let all: Vec<_> = all.iter().take(most).map(one).collect();
    all.join("; ")
}

/// The three lines of one count ([module docs](self)); it is the `first` one if there is none yet.
fn lines(
    count: &Count,
    first: &mut Option<[Kinds; 2]>,
    how: &str,
    class: impl Fn(u64) -> String,
) -> [String; 3] {
    let now = count.kinds();
    let (blocks, bytes) = now[0]
        .values()
        .fold((0, 0), |(n, b), held| (n + held[0], b + held[1]));
    let mib = bytes as f64 / f64::from(1 << 20);
    let [sizes, classes] = first.get_or_insert_with(|| now.clone());
    [
        format!("footprint: heap kinds: {blocks} blocks of {mib:.1} MiB {how}"),
        format!(
            "footprint: heap kinds by size: {}",
            changed(&now[0], sizes, 16, slot_name)
        ),
        format!(
            "footprint: heap kinds by class, about: {}",
            changed(&now[1], classes, 24, class)
        ),
    ]
}

#[cfg(all(target_vendor = "apple", target_arch = "aarch64"))]
pub(crate) use system::Counts;

#[cfg(all(target_vendor = "apple", target_arch = "aarch64"))]
mod system {
    use super::{Count, Kinds, lines, record};
    use std::ffi::{CStr, c_char, c_int, c_uint, c_void};
    use std::time::{Duration, Instant};

    /// `malloc_zone_t`, as far as it is used here (malloc/malloc.h).
    #[repr(C)]
    struct Zone {
        calls: [*const c_void; 9],
        name: *const c_char,
        batch: [*const c_void; 2],
        introspect: *const Introspect,
    }

    /// `malloc_introspection_t`, as far as it is used here.
    #[repr(C)]
    struct Introspect {
        enumerator: Option<Enumerator>,
        others: [*const c_void; 4],
        force_lock: Option<unsafe extern "C" fn(*const Zone)>,
        force_unlock: Option<unsafe extern "C" fn(*const Zone)>,
    }

    // As the allocator of iOS 27.0.1 itself reads them.
    const _: () = assert!(
        std::mem::offset_of!(Zone, introspect) == 0x60
            && std::mem::offset_of!(Introspect, force_lock) == 0x28
            && std::mem::offset_of!(Introspect, force_unlock) == 0x30
    );

    /// Whether a pointer of the system's is an address as it stands. In a process with pointer
    /// authentication (ours has none) it would carry a signature.
    fn plain(pointer: usize) -> bool {
        pointer != 0 && pointer >> 47 == 0
    }

    type Recorder = unsafe extern "C" fn(u32, *mut c_void, c_uint, *const [usize; 2], c_uint);
    type Enumerator = unsafe extern "C" fn(
        task: u32,
        context: *mut c_void,
        kinds: c_uint,
        zone: *const Zone,
        reader: *const c_void,
        recorder: Recorder,
    ) -> c_int;
    /// `MALLOC_PTR_IN_USE_RANGE_TYPE`.
    const IN_USE: c_uint = 1;

    unsafe extern "C" {
        fn malloc_get_all_zones(
            task: u32,
            reader: *const c_void,
            zones: *mut *const *const Zone,
            count: *mut c_uint,
        ) -> c_int;
    }
    #[link(name = "objc", kind = "dylib")]
    unsafe extern "C" {
        static objc_debug_isa_class_mask: usize;
        fn objc_copyClassList(count: *mut c_uint) -> *mut u64;
        fn class_getName(class: *const c_void) -> *const c_char;
    }

    /// The counts of a run.
    pub(crate) struct Counts {
        every: Duration,
        next: Instant,
        first: Option<[Kinds; 2]>,
        began: Instant,
    }

    impl Counts {
        /// One every so many minutes, the first when the first of them are over.
        pub(crate) fn every(minutes: u64) -> Self {
            let every = Duration::from_secs(minutes.saturating_mul(60).min(86_400));
            let now = Instant::now();
            Self {
                every,
                next: now + every,
                first: None,
                began: now,
            }
        }

        /// Counts and logs, if it is time.
        pub(crate) fn if_due(&mut self) {
            let now = Instant::now();
            if now < self.next {
                return;
            }
            self.next = now + self.every;
            if self.first.is_none() {
                self.began = now;
            }
            let classes = classes();
            let read = |from: u64, words: &mut [u64]| crate::guest_stack::read_words(from, words);
            // SAFETY: a constant of the Objective-C runtime.
            let bits = unsafe { objc_debug_isa_class_mask } as u64;
            let mut count = Count::new(&classes, bits, &read);
            let ([zones, cut], waited) = walk(&mut count);
            let how = format!(
                "in {zones} zones ({cut} cut short), {} s after the first count; what allocates waited {} ms",
                now.duration_since(self.began).as_secs(),
                waited.as_millis()
            );
            // SAFETY: every address in `classes` is a class, and classes stay.
            let name = |class: u64| unsafe {
                CStr::from_ptr(class_getName(class as *const c_void))
                    .to_string_lossy()
                    .into_owned()
            };
            for line in lines(&count, &mut self.first, &how, name) {
                tracing::info!("{line}");
            }
        }
    }

    /// The addresses of all classes, in rising order.
    fn classes() -> Vec<u64> {
        let mut n = 0;
        // SAFETY: the runtime gives a block of `n` class pointers, which the caller frees.
        let mut all = unsafe {
            let list = objc_copyClassList(&mut n);
            if list.is_null() {
                return Vec::new();
            }
            let all = std::slice::from_raw_parts(list, n as usize).to_vec();
            libc::free(list.cast());
            all
        };
        all.sort_unstable();
        all
    }

    /// Every zone's blocks in use into `count`: how many zones that were, how many of them did not
    /// get to the end, and how long they were locked.
    fn walk(count: &mut Count) -> ([usize; 2], Duration) {
        let (mut list, mut n) = (std::ptr::null(), 0);
        // SAFETY: with neither a task nor a reader the list is this process's own.
        let refused = unsafe { malloc_get_all_zones(0, std::ptr::null(), &mut list, &mut n) };
        if refused != 0 || list.is_null() {
            return ([0; 2], Duration::ZERO);
        }
        // Copied, because a zone made meanwhile can move the list.
        // SAFETY: `n` zones, as the system says.
        let zones = unsafe { std::slice::from_raw_parts(list, n as usize) }.to_vec();
        let (mut walked, mut cut, mut locked) = (0, 0, Duration::ZERO);
        for zone in zones {
            // SAFETY: a registered zone and its table of functions.
            let calls = unsafe {
                let calls = zone.as_ref().map(|zone| zone.introspect);
                calls
                    .filter(|calls| plain(calls.addr()))
                    .and_then(|calls| calls.as_ref())
            };
            let Some(Introspect {
                enumerator: Some(each),
                force_lock: Some(lock),
                force_unlock: Some(unlock),
                ..
            }) = calls
            else {
                continue;
            };
            if ![*each as usize, *lock as usize, *unlock as usize]
                .into_iter()
                .all(plain)
            {
                continue;
            }
            let began = Instant::now();
            // SAFETY: the zone's own functions, called as the header says, for this process.
            // `record` asks for no memory and for no lock while the zone is locked.
            let error = unsafe {
                lock(zone);
                let context = std::ptr::from_mut(count).cast();
                let error = each(0, context, IN_USE, zone, std::ptr::null(), record);
                unlock(zone);
                error
            };
            locked += began.elapsed();
            walked += 1;
            cut += usize::from(error != 0);
        }
        ([walked, cut], locked)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A heap of the test's own: blocks in rising order, each with its first word.
    struct Heap(Vec<(usize, usize, u64)>);

    impl Heap {
        /// `n` blocks of `bytes` whose first word is `first`, on pages of their own from `from` on.
        fn put(&mut self, from: usize, n: usize, bytes: usize, first: u64) {
            let on_a_page = (PAGE / bytes).max(1);
            let step = bytes.div_ceil(PAGE) * PAGE;
            self.0.extend((0..n).map(|i| {
                (
                    from + i / on_a_page * step + i % on_a_page * bytes,
                    bytes,
                    first,
                )
            }));
        }

        /// The words of the page at `from`: rubbish but for the blocks that begin there.
        fn read(&self, from: u64, words: &mut [u64]) -> bool {
            assert!(from.is_multiple_of(PAGE as u64) && is_read(from as usize / PAGE));
            words.fill(0x1234);
            for &(start, _, first) in &self.0 {
                if start / PAGE == from as usize / PAGE {
                    words[start % PAGE / 8] = first;
                }
            }
            true
        }

        fn count(&self, first: &mut Option<[Kinds; 2]>) -> [String; 3] {
            let read = |from: u64, words: &mut [u64]| self.read(from, words);
            let mut count = Count::new(&[0x1000, 0x2000, 0x3000], 0x0f_ffff_fff8, &read);
            let ranges: Vec<[usize; 2]> = self.0.iter().map(|b| [b.0, b.1]).collect();
            for some in ranges.chunks(100) {
                // SAFETY: as a zone calls it.
                unsafe {
                    record(
                        0,
                        std::ptr::from_mut(&mut count).cast(),
                        1,
                        some.as_ptr(),
                        some.len() as c_uint,
                    )
                };
            }
            lines(&count, first, "here", |class| format!("Class{class:x}"))
        }
    }

    #[test]
    fn the_kind_that_grew_is_named_first_by_size_and_by_class() {
        let (mut first, mut heap) = (None, Heap(Vec::new()));
        // An object of class 2000 has other bits in its first word too.
        heap.put(1 << 32, 50_000, 640, 0x2000 | 0x10_0000_0000_0005);
        heap.put(2 << 32, 90_000, 48, 7);
        heap.put(3 << 32, 3, 5 << 20, 0x1000);
        let [all, sizes, classes] = heap.count(&mut first);
        assert_eq!(all, "footprint: heap kinds: 140003 blocks of 49.6 MiB here");
        assert!(
            sizes.starts_with("footprint: heap kinds by size: 640: 50000 30.5 (+0 +0.0); over 4096 KiB: 3 15.0 (+0 +0.0); 48: 90000"),
            "nothing has changed yet, so the largest come first: {sizes}"
        );
        assert!(classes.contains("Class2000: ") && !classes.contains("Class3000"));

        heap.put(4 << 32, 25_000, 640, 0x2000);
        heap.0.retain(|b| b.1 != 5 << 20);
        let [_, sizes, classes] = heap.count(&mut first);
        assert!(
            sizes.starts_with("footprint: heap kinds by size: 640: 75000 45.8 (+25000 +15.3); over 4096 KiB: 0 0.0 (-3 -15.0); 48: 90000 4.1 (+0 +0.0)"),
            "{sizes}"
        );
        // One page in sixteen stands for all: 25,000 are about 1,000 pages.
        let more = classes
            .split_once("Class2000: ")
            .and_then(|(_, rest)| rest.split_once("(+")?.1.split_once(' '))
            .map(|(blocks, _)| blocks.parse::<i64>().unwrap())
            .unwrap();
        assert!(
            (18_000..32_000).contains(&more),
            "{more} of 25,000: {classes}"
        );
    }

    #[test]
    fn sizes_are_told_apart_by_sixteen_bytes_and_then_by_the_power_of_two() {
        let name = |bytes| slot_name(slot_of(bytes) as u64);
        for (bytes, called) in [
            (16, "16"),
            (17, "32"),
            (592, "592"),
            (640, "640"),
            (32 << 10, "32768"),
            ((32 << 10) + 1, "over 32 KiB"),
            ((64 << 10) - 1, "over 32 KiB"),
            (64 << 10, "over 64 KiB"),
            (1 << 30, "over 1048576 KiB"),
        ] {
            assert_eq!(name(bytes), called);
        }
        assert!(slot_of(usize::MAX) < SLOTS);
    }

    #[test]
    fn a_page_that_cannot_be_read_counts_by_size_only() {
        let read = |_: u64, _: &mut [u64]| false;
        let mut count = Count::new(&[0], u64::MAX, &read);
        for i in 0..1_000 {
            count.block(i * PAGE, 64);
        }
        let [sizes, classes] = count.kinds();
        assert_eq!(
            sizes.into_iter().collect::<Vec<_>>(),
            [(4, [1_000, 64_000])]
        );
        assert!(classes.is_empty(), "{classes:?}");
    }
}
