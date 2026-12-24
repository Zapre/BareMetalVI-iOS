//! `BAREMETAL_TYPED_VIEWS=entry`: the table entries `list::scan_dxil_info` finds a program opens as
//! typed buffers, on programs made here record by record as the translator writes them.
use super::list::{Binding, PendingTyped};
use super::typed_entries::{Rule, TypedEntries, TypedPromote};
use baremetal_shader::emit::{HEAP_VIEWS, HostShader, MEMORY_SPACE, ROOT_SRV_VIEW, UserData};
use baremetal_shader::{HwStage, RootType};

struct Rng(u64);
impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) % n
    }
}

/// LLVM bitcode without abbreviations.
#[derive(Default)]
struct Bits {
    words: Vec<u32>,
    at: usize,
}

const WIDTH: u32 = 3;

impl Bits {
    fn bits(&mut self, value: u64, width: u32) {
        for i in 0..width {
            if self.at.is_multiple_of(32) {
                self.words.push(0);
            }
            self.words[self.at / 32] |= ((value >> i & 1) as u32) << (self.at % 32);
            self.at += 1;
        }
    }
    fn vbr(&mut self, mut value: u64, width: u32) {
        let more = 1u64 << (width - 1);
        while value >= more {
            self.bits(value & (more - 1) | more, width);
            value >>= width - 1;
        }
        self.bits(value, width);
    }
    fn align(&mut self) {
        self.at = self.at.next_multiple_of(32);
    }
    fn record(&mut self, code: u64, ops: &[u64]) {
        self.bits(3, WIDTH);
        [code, ops.len() as u64].iter().chain(ops).for_each(|&v| self.vbr(v, 6));
    }
    fn block(&mut self, id: u64, outer: u32, fill: impl FnOnce(&mut Self)) {
        self.bits(1, outer);
        self.vbr(id, 8);
        self.vbr(u64::from(WIDTH), 4);
        self.align();
        let length = self.words.len();
        self.bits(0, 32);
        fill(self);
        self.bits(0, WIDTH);
        self.align();
        self.words[length] = (self.words.len() - length - 1) as u32;
    }
}

/// The calls the programs here make, as the symbol table names them.
const CALLS: [&str; 9] = [
    "dx.op.createHandleFromHeap", "dx.op.annotateHandle", "dx.op.createHandleFromBinding", "dx.op.cbufferLoadLegacy.i32",
    "dx.op.rawBufferLoad.f32", "dx.op.bufferLoad.f32", "dx.op.threadId.i32", "dx.op.binary.i32", "dx.op.textureLoad.i32",
];
const HEAP: u64 = 1;
const ANNOTATE: u64 = 2;
const BINDING: u64 = 3;
const CBUFFER: u64 = 4;
const RAW_LOAD: u64 = 5;
const TYPED_LOAD: u64 = 6;
const THREAD: u64 = 7;
const BINARY: u64 = 8;
const TEXTURE_LOAD: u64 = 9;

/// One function of a program, its instructions one after another. A value is its number: the
/// functions first, then the constants, then what the instructions make.
#[derive(Default)]
struct Program {
    ints: Vec<u32>,
    records: Vec<(u64, Vec<Op>)>,
    values: u32,
    user_data: Vec<UserData>,
    /// The table entries an index was made for, each of which a view is taken at.
    named: std::collections::BTreeSet<(usize, usize)>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Op {
    Is(u64),
    /// A constant, by its place among the constants.
    Int(usize),
    /// What an instruction made; `Signed`: as a phi names it.
    Made(u32),
    Signed(u32),
    /// The kind a handle is given (`KINDS`), `BLOCK` or `PLACE`.
    Kind(u64),
    /// A function.
    Call(u64),
}

const KINDS: [u32; 6] = [10, 11, 12, 2, 10 | 0x1000, 11 | 0x1000];
/// After them the kind of the root arguments' block, and where it is bound.
const BLOCK: u64 = KINDS.len() as u64;
const PLACE: u64 = BLOCK + 1;
/// Where the host's copy of the entries' words is bound.
const WORDS: u64 = PLACE + 1;

impl Program {
    fn int(&mut self, value: u32) -> Op {
        let known = self.ints.iter().position(|&i| i == value);
        Op::Int(known.unwrap_or_else(|| {
            self.ints.push(value);
            self.ints.len() - 1
        }))
    }
    fn make(&mut self, code: u64, ops: Vec<Op>) -> Op {
        self.records.push((code, ops));
        self.values += 1;
        Op::Made(self.values - 1)
    }
    fn call(&mut self, name: u64, args: &[Op]) -> Op {
        let zero = self.int(0);
        let head = [Op::Is(0), Op::Is(1 << 15), Op::Is(5), Op::Call(name), zero];
        self.make(34, head.into_iter().chain(args.iter().copied()).collect())
    }
    fn binary(&mut self, op: u64, a: Op, b: Op) -> Op {
        self.make(2, vec![a, b, Op::Is(op)])
    }
    fn add(&mut self, a: Op, b: Op) -> Op {
        self.binary(0, a, b)
    }
    fn shifted(&mut self, op: u64, a: Op, by: u32) -> Op {
        let by = self.int(by);
        self.binary(op, a, by)
    }
    /// A dword of the root arguments.
    fn data(&mut self, slot: u8, root: RootType, dword: u32) -> Op {
        let known = self.user_data.iter().position(|u| (u.slot, u.root, u.dword) == (slot, root, dword));
        let index = known.unwrap_or_else(|| {
            self.user_data.push(UserData { index: self.user_data.len() as u32, slot, root, dword });
            self.user_data.len() - 1
        }) as u32;
        let (zero, row) = (self.int(0), self.int(index / 4));
        let made = self.call(BINDING, &[Op::Kind(PLACE), zero, zero]);
        let block = self.call(ANNOTATE, &[made, Op::Kind(BLOCK)]);
        let row = self.call(CBUFFER, &[block, row]);
        self.make(26, vec![row, Op::Is(u64::from(index % 4))])
    }
    /// A heap view of the kind in `KINDS`.
    fn view(&mut self, index: Op, kind: usize) -> Op {
        let zero = self.int(0);
        let made = self.call(HEAP, &[index, zero, zero]);
        self.call(ANNOTATE, &[made, Op::Kind(kind as u64)])
    }
    /// The index of entry `entry` of the table at root `slot`.
    fn entry(&mut self, rng: &mut Rng, slot: u8, entry: u32) -> Op {
        self.named.insert((slot.into(), entry as usize));
        let table = self.data(slot, RootType::Table, 0);
        let mut at = table;
        let mut left = entry * 32;
        if rng.below(3) == 0 {
            let part = rng.below(u64::from(left) + 1) as u32;
            let part = self.int(part);
            at = self.add(at, part);
            let Op::Int(k) = part else { unreachable!() };
            left -= self.ints[k];
        }
        let left = self.int(left);
        at = if rng.below(2) == 0 { self.add(at, left) } else { self.add(left, at) };
        let index = self.shifted(8, at, 5);
        self.guarded(rng, index)
    }
    /// The handle of the entries' words.
    fn words(&mut self) -> Op {
        let zero = self.int(0);
        let made = self.call(BINDING, &[Op::Kind(WORDS), zero, zero]);
        self.call(ANNOTATE, &[made, Op::Kind(1)])
    }
    /// Reads word `word` of the entry at heap index `index`.
    fn word_of(&mut self, words: Op, index: Op, word: u32) {
        let (one, four) = (self.int(1), self.int(4));
        let mut at = self.shifted(7, index, 5);
        if word != 0 {
            let by = self.int(4 * word);
            at = self.add(at, by);
        }
        self.call(RAW_LOAD, &[words, at, four, one, four]);
    }
    /// One of two values: a select or a phi.
    fn either(&mut self, rng: &mut Rng, a: Op, b: Op) -> Op {
        match (rng.below(2), a, b) {
            (0, Op::Made(a), Op::Made(b)) => self.make(16, vec![Op::Is(3), Op::Signed(a), Op::Is(0), Op::Signed(b), Op::Is(0)]),
            _ => {
                let on = self.int(1);
                self.make(29, vec![a, b, on])
            }
        }
    }
    /// The guard the translator puts around some indices.
    fn guarded(&mut self, rng: &mut Rng, index: Op) -> Op {
        if rng.below(3) != 0 {
            return index;
        }
        let (null, on) = (self.int(HEAP_VIEWS - 1), self.int(1));
        self.make(29, vec![null, index, on])
    }
    /// Words nothing but the title's memory says.
    fn word(&mut self, rng: &mut Rng) -> Op {
        let (one, four) = (self.int(1), self.int(4));
        let (slot, at) = (rng.below(3) as u8, rng.below(300) as u32);
        let index = self.entry(rng, slot, at);
        let from = match rng.below(3) {
            0 => {
                let view = self.view(index, 1);
                self.call(RAW_LOAD, &[view, four, four, one, four])
            }
            1 => {
                let view = self.view(index, 2);
                let at = self.data(rng.below(3) as u8, RootType::Table, 0);
                self.call(RAW_LOAD, &[view, at, four, one, four])
            }
            _ => {
                let view = self.view(index, 3);
                self.call(TEXTURE_LOAD, &[view, one, one])
            }
        };
        let word = self.make(26, vec![from, Op::Is(0)]);
        self.make(3, vec![word, Op::Is(3), Op::Is(11)])
    }
    /// The bytes of a heap index that no table's address is in.
    fn elsewhere(&mut self, rng: &mut Rng, deep: u32) -> Op {
        match rng.below(if deep == 0 { 2 } else { 5 }) {
            0 => {
                let word = self.data(4 + rng.below(3) as u8, RootType::Constants, rng.below(4) as u32);
                self.shifted(7, word, 5)
            }
            1 => {
                let word = self.word(rng);
                self.shifted(7, word, 5)
            }
            2 => {
                let (a, b) = (self.elsewhere(rng, deep - 1), self.elsewhere(rng, deep - 1));
                self.call(BINARY, &[a, b])
            }
            3 => {
                let (a, b) = (self.elsewhere(rng, deep - 1), self.elsewhere(rng, deep - 1));
                self.either(rng, a, b)
            }
            _ => {
                let (a, by) = (self.elsewhere(rng, deep - 1), rng.below(64) as u32 * 32);
                let by = self.int(by);
                self.add(a, by)
            }
        }
    }
    /// The bytes of a heap index with a table's address or something unknown in it.
    fn in_a_table(&mut self, rng: &mut Rng, deep: u32) -> Op {
        let other = self.elsewhere(rng, 1);
        let inner = if deep != 0 && rng.below(2) == 0 {
            self.in_a_table(rng, deep - 1)
        } else if rng.below(3) == 0 {
            let lane = self.call(THREAD, &[]);
            self.shifted(7, lane, 5)
        } else {
            self.data(rng.below(3) as u8, RootType::Table, 0)
        };
        match rng.below(4) {
            0 => self.add(other, inner),
            1 => self.call(BINARY, &[other, inner]),
            2 => self.either(rng, inner, other),
            _ => self.add(inner, other),
        }
    }

    fn shader(&self) -> HostShader {
        let mut b = Bits::default();
        let functions = CALLS.len() as u64 + 1;
        // The kinds' first words are constants too, then the kinds, then the root block's place.
        let ints: Vec<u32> = self.ints.iter().chain(&KINDS).copied().chain([0, 2, 13, 1, MEMORY_SPACE]).collect();
        let kinds = functions + ints.len() as u64;
        let first = kinds + KINDS.len() as u64 + 3;
        b.block(8, 2, |b| {
            b.block(17, WIDTH, |b| {
                let name = |b: &mut Bits, s: &str| b.record(19, &s.bytes().map(u64::from).collect::<Vec<_>>());
                b.record(1, &[6]);
                b.record(2, &[]);
                name(b, "dx.types.ResourceProperties");
                b.record(20, &[0, 3, 3]);
                name(b, "dx.types.ResBind");
                b.record(20, &[0, 3, 3, 3, 3]);
                b.record(7, &[32]);
                b.record(21, &[0, 0]);
                b.record(21, &[0, 3]);
            });
            b.record(8, &[4, 0, 0, 0]);
            CALLS.iter().for_each(|_| b.record(8, &[5, 0, 1, 0]));
            b.block(11, WIDTH, |b| {
                b.record(1, &[3]);
                ints.iter().for_each(|&i| b.record(4, &[u64::from(i) << 1]));
                b.record(1, &[1]);
                let words = functions + self.ints.len() as u64;
                (0..KINDS.len() as u64).for_each(|k| b.record(7, &[words + k, words + k]));
                let [zero, constants, block] = [0, 1, 2].map(|n| words + KINDS.len() as u64 + n);
                b.record(7, &[block, zero]);
                b.record(1, &[2]);
                b.record(7, &[zero, zero, zero, constants]);
                b.record(7, &[block + 1, block + 1, block + 2, zero]);
            });
            b.block(14, WIDTH, |b| {
                let calls = CALLS.iter().enumerate();
                calls.for_each(|(n, name)| b.record(1, &[n as u64 + 1].into_iter().chain(name.bytes().map(u64::from)).collect::<Vec<_>>()));
            });
            b.block(12, WIDTH, |b| {
                b.record(1, &[1]);
                let mut next = first;
                for (code, ops) in &self.records {
                    let made = next;
                    let of = |op: &Op| match *op {
                        Op::Is(v) => v,
                        Op::Int(k) => made - functions - k as u64,
                        Op::Made(k) => made - first - u64::from(k),
                        Op::Signed(k) => (made - first - u64::from(k)) << 1,
                        Op::Kind(k) => made - kinds - k,
                        Op::Call(name) => made - name,
                    };
                    b.record(*code, &ops.iter().map(of).collect::<Vec<_>>());
                    next += 1;
                }
                b.record(10, &[]);
            });
        });
        let code: Vec<u8> = b"BC\xC0\xDE".iter().copied().chain(b.words.iter().flat_map(|w| w.to_le_bytes())).collect();
        let part = [[0u32; 2].map(u32::to_le_bytes).concat(), b"DXIL".to_vec(), [0u32, 16, code.len() as u32].map(u32::to_le_bytes).concat(), code].concat();
        let head = [&b"DXBC"[..], &[0; 24], &1u32.to_le_bytes(), &36u32.to_le_bytes(), b"DXIL", &(part.len() as u32).to_le_bytes()].concat();
        HostShader {
            stage: HwStage::Cs,
            dxil: [head, part].concat(),
            user_data: self.user_data.clone(),
            samplers: vec![],
            static_samplers: vec![],
            root_cbvs: vec![],
            root_srvs: vec![],
            root_uavs: vec![],
            memory: false,
            memory_writes: false,
            view_addresses: false,
            heap: true,
            heap_writes: false,
            view_marks: false,
            splits: vec![],
            table_entries: vec![],
        }
    }
}

/// Views at places of every sort, typed and not; what the typed ones add up to is known.
#[test]
fn a_scan_names_the_entries_a_program_opens_as_typed_and_no_fewer() {
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let (mut named, mut whole, mut elsewhere, mut known) = (0, 0, 0, 0);
    for round in 0..6000 {
        let mut p = Program::default();
        let mut opened = Some((std::collections::BTreeSet::new(), false));
        let mut unknown = false;
        for _ in 0..1 + rng.below(6) {
            let kind = rng.below(KINDS.len() as u64) as usize;
            let mut entries = Vec::new();
            let mut other = false;
            let mut lost = false;
            let index = match rng.below(12) {
                0..6 => {
                    let (slot, entry) = (rng.below(4) as u8, rng.below(256) as u32);
                    entries.push((usize::from(slot), entry as usize));
                    p.entry(&mut rng, slot, entry)
                }
                6 => {
                    // Past what a set names.
                    lost = true;
                    let (slot, entry) = if rng.below(2) == 0 { (4 + rng.below(3) as u8, 0) } else { (0, 256 + rng.below(99) as u32) };
                    p.entry(&mut rng, slot, entry)
                }
                7 => {
                    // One of two.
                    let two = [0; 2].map(|_| (rng.below(4) as u8, rng.below(256) as u32));
                    entries.extend(two.map(|(slot, entry)| (usize::from(slot), entry as usize)));
                    let [a, b] = two.map(|(slot, entry)| p.entry(&mut rng, slot, entry));
                    p.either(&mut rng, a, b)
                }
                8 => {
                    other = true;
                    let at = rng.below(4000) as u32;
                    p.int(at)
                }
                9 => {
                    other = true;
                    if rng.below(4) == 0 {
                        p.data(7, RootType::Descriptor, ROOT_SRV_VIEW)
                    } else {
                        let bytes = p.elsewhere(&mut rng, 3);
                        let index = p.shifted(8, bytes, 5);
                        p.guarded(&mut rng, index)
                    }
                }
                _ => {
                    lost = true;
                    let bytes = p.in_a_table(&mut rng, 2);
                    let index = p.shifted(8, bytes, 5);
                    p.guarded(&mut rng, index)
                }
            };
            unknown |= lost;
            if rng.below(4) == 0 {
                let words = p.words();
                p.word_of(words, index, rng.below(8) as u32);
            }
            let view = p.view(index, kind);
            let one = p.int(1);
            p.call(TYPED_LOAD, &[view, one]);
            if KINDS[kind] & 0xff != 10 {
                continue;
            }
            opened = opened.filter(|_| !lost).map(|(mut set, was)| {
                set.extend(entries);
                (set, was | other)
            });
        }
        let b = Binding::of(&p.shader());
        assert!(b.typed_buffers);
        let found = b.typed_entries.map(|s| (s.list().into_iter().collect(), s.elsewhere));
        assert_eq!(found, opened, "program {round}");
        let nameable = p.named.iter().all(|&(slot, entry)| slot < 4 && entry < 256);
        let reads = b.table_reads.map(|s| s.list().into_iter().collect());
        assert_eq!(reads, (nameable && !unknown).then_some(p.named), "what program {round} reads of its tables");
        known += usize::from(reads.is_some());
        match found {
            None => whole += 1,
            Some((_, true)) => elsewhere += 1,
            Some(_) => named += 1,
        }
    }
    assert!(named > 900 && whole > 900 && elsewhere > 300, "too few of a kind: {named} {whole} {elsewhere}");
    assert!(known > 900, "too few whose reads are known: {known}");
}

/// A read of the host's copy of an entry's words is a read of the entry, and one nobody can place may
/// be of any.
#[test]
fn a_read_of_an_entrys_words_is_a_read_of_the_entry() {
    let mut rng = Rng(9);
    let reads = |p: &Program| Binding::of(&p.shader()).table_reads.map(|s| s.list());
    let start = |rng: &mut Rng| {
        let mut p = Program::default();
        let index = p.entry(rng, 1, 5);
        p.view(index, 1);
        let words = p.words();
        (p, words)
    };
    let (mut p, words) = start(&mut rng);
    for (slot, entry, word) in [(0, 3, 0), (2, 9, 3)] {
        let index = p.entry(&mut rng, slot, entry);
        p.word_of(words, index, word);
    }
    assert_eq!(reads(&p), Some(vec![(0, 3), (1, 5), (2, 9)]));
    // A word past its entry is the next one's.
    let index = p.entry(&mut rng, 0, 20);
    p.word_of(words, index, 8 + 2);
    assert_eq!(reads(&p), Some(vec![(0, 3), (0, 21), (1, 5), (2, 9)]));
    // At an index out of the title's memory it is an entry of the title's choice.
    let bytes = p.elsewhere(&mut rng, 0);
    let index = p.shifted(8, bytes, 5);
    let before = reads(&p);
    p.word_of(words, index, 1);
    assert!(before.is_some() && reads(&p).is_some());
    // At one with a table's address in it, or in another way than word by word, nobody knows.
    let bytes = p.in_a_table(&mut rng, 1);
    let index = p.shifted(8, bytes, 5);
    p.word_of(words, index, 0);
    assert_eq!(reads(&p), None);
    let (mut p, words) = start(&mut rng);
    let (four, all) = (p.int(4), p.int(15));
    let at = p.int(64);
    p.call(RAW_LOAD, &[words, at, four, all, four]);
    assert_eq!(reads(&p), None);
    let (mut p, words) = start(&mut rng);
    let one = p.int(1);
    p.call(TYPED_LOAD, &[words, one]);
    assert_eq!(reads(&p), None);
}

/// A sampler of a table at a fixed place is a read of that entry of 16 bytes. One that a lane picks in
/// a table may be any of it, and then the table is as long as it always was.
#[test]
fn a_sampler_of_a_table_is_a_read_of_it() {
    let mut rng = Rng(5);
    let reads = |p: &Program| Binding::of(&p.shader()).table_reads.map(|s| s.list());
    let sampler = |p: &mut Program, index: Op| {
        let (one, zero) = (p.int(1), p.int(0));
        p.call(HEAP, &[index, one, zero]);
    };
    let placed = |p: &mut Program, slot: u8, entry: u32| {
        let (table, by) = (p.data(slot, RootType::Table, 0), p.int(entry * 16));
        let at = p.add(table, by);
        p.shifted(8, at, 4)
    };
    let mut p = Program::default();
    let index = p.entry(&mut rng, 1, 5);
    p.view(index, 1);
    let index = placed(&mut p, 2, 7);
    sampler(&mut p, index);
    assert_eq!(reads(&p), Some(vec![(1, 5), (2, 7)]));
    // Control flow picks one of two, or the title's own words say which of the heap.
    let (a, b) = (placed(&mut p, 2, 1), placed(&mut p, 3, 0));
    let on = p.int(1);
    let index = p.make(29, vec![a, b, on]);
    sampler(&mut p, index);
    let word = p.data(6, RootType::Constants, 1);
    let bytes = p.shifted(7, word, 4);
    let index = p.shifted(8, bytes, 4);
    sampler(&mut p, index);
    assert_eq!(reads(&p), Some(vec![(1, 5), (2, 1), (2, 7), (3, 0)]));
    // It is checked against what is declared as every other entry.
    let of = |n: usize| Binding { table_entries: vec![(1, 6), (2, n), (3, 1)], ..Binding::of(&p.shader()) };
    assert_eq!(crate::native::table_reach::declared(Some(&of(8)), 2), Some(8));
    assert_eq!(crate::native::table_reach::declared(Some(&of(7)), 2), None);
    // A lane's own.
    let (table, lane) = (p.data(2, RootType::Table, 0), p.call(THREAD, &[]));
    let by = p.shifted(7, lane, 4);
    let at = p.add(table, by);
    let index = p.shifted(8, at, 4);
    sampler(&mut p, index);
    assert_eq!(reads(&p), None);
}

/// Every doubt about a program leaves its whole reach.
#[test]
fn a_program_the_scan_does_not_know_keeps_its_whole_reach() {
    let mut rng = Rng(7);
    let start = |rng: &mut Rng| {
        let mut p = Program::default();
        let index = p.entry(rng, 1, 5);
        let view = p.view(index, 0);
        let one = p.int(1);
        p.call(TYPED_LOAD, &[view, one]);
        p
    };
    let entries = |p: &Program| Binding::of(&p.shader()).typed_entries.map(|s| s.list());
    let mut p = start(&mut rng);
    assert_eq!(entries(&p), Some(vec![(1, 5)]));
    // A handle never given its kind.
    let (index, zero) = (p.entry(&mut rng, 1, 6), p.int(0));
    p.call(HEAP, &[index, zero, zero]);
    assert_eq!(entries(&p), Some(vec![(1, 5), (1, 6)]));
    // A view of a heap nobody can name: it may be a buffer's.
    let mut p = start(&mut rng);
    let (index, zero) = (p.entry(&mut rng, 1, 7), p.int(0));
    let which = p.data(5, RootType::Constants, 0);
    p.call(HEAP, &[index, which, zero]);
    assert_eq!(entries(&p), Some(vec![(1, 5), (1, 7)]));
    // A typed buffer of the root signature, and one with no kind.
    for kind in [Some(0), None] {
        let mut p = start(&mut rng);
        let zero = p.int(0);
        let made = p.call(BINDING, &[Op::Kind(PLACE), zero, zero]);
        if let Some(kind) = kind {
            p.call(ANNOTATE, &[made, Op::Kind(kind)]);
        }
        assert_eq!(entries(&p), None);
    }
    // A call of another form.
    let mut p = start(&mut rng);
    let zero = p.int(0);
    p.call(HEAP, &[zero, zero]);
    assert_eq!(entries(&p), None);
    // No program at all.
    let none = HostShader { dxil: Vec::new(), ..start(&mut rng).shader() };
    assert_eq!(Binding::of(&none).typed_entries, None);
    assert!(Binding::of(&none).typed_buffers);
    // A program without a typed buffer opens none.
    let mut p = Program::default();
    let index = p.entry(&mut rng, 1, 5);
    p.view(index, 1);
    assert_eq!(Binding::of(&p.shader()).typed_entries, Some(TypedEntries::default()));
}

#[test]
fn only_the_wanted_marks_are_taken() {
    let mut rng = Rng(0x243f_6a88_85a3_08d3);
    for _ in 0..3000 {
        let mut set = TypedEntries::default();
        let mut wanted = std::collections::BTreeSet::new();
        for _ in 0..rng.below(12) {
            let entry = rng.below(260) as u32;
            assert_eq!(set.add(2, entry), entry < 256);
            wanted.extend((entry < 256).then_some(entry as usize));
        }
        assert!(!set.add(4, 0));
        let (at, end) = (rng.below(500) as usize, rng.below(900) as usize);
        let mut marks = PendingTyped::default();
        let marked: std::collections::BTreeMap<usize, bool> = (0..rng.below(400)).map(|_| (rng.below(800) as usize, rng.below(3) == 0)).collect();
        marked.iter().for_each(|(&i, &explicit)| marks.set(i, true, explicit));
        let promote = TypedPromote::of(true, Some(&set), 2, at);
        (0..900).for_each(|i| assert_eq!(promote.wants(i), i.checked_sub(at).is_some_and(|n| wanted.contains(&n))));
        let mut out = Vec::new();
        promote.drain((at, end), &mut marks, &mut out);
        let taken = |i: usize| i < end && marked.contains_key(&i) && promote.wants(i);
        assert_eq!(out, (0..900).filter(|&i| taken(i)).collect::<Vec<_>>());
        for (&i, &explicit) in &marked {
            assert_eq!((marks.contains(i), marks.is_explicit(i)), (!taken(i), explicit && !taken(i)));
        }
        // The count of the marks of typed formats is right: they all come out, once.
        let mut rest = Vec::new();
        marks.drain_explicit(&mut rest);
        assert_eq!(rest, marked.iter().filter(|(i, explicit)| **explicit && !taken(**i)).map(|(&i, _)| i).collect::<Vec<_>>());
        assert!(!marks.has_explicit());
    }
}

#[test]
fn the_rule_asks_for_what_both_stages_open() {
    let of = |entries: &[u32]| {
        let mut set = TypedEntries::default();
        entries.iter().for_each(|&e| assert!(set.add(0, e)));
        Some(set)
    };
    let both = TypedEntries::join(of(&[1, 70]), of(&[2, 70])).unwrap();
    assert_eq!(both.list(), [(0, 1), (0, 2), (0, 70)]);
    assert_eq!(TypedEntries::join(of(&[1]), None), None);
    let on = Rule::of(Some(" entry "));
    assert_eq!((on, Rule::of(Some("entry,quick"))), (Rule { entries: true, quick: false }, Rule { entries: true, quick: true }));
    assert_eq!([None, Some(""), Some("program"), Some("1")].map(Rule::of), [Rule::default(); 4]);
    let ps = std::rc::Rc::new(Binding { typed_buffers: true, typed_entries: of(&[2, 70]), ..Binding::default() });
    let draw = Binding { typed_buffers: true, typed_entries: Some(both), ps: Some(ps.clone()), ..Binding::default() };
    assert_eq!(on.opened(Some(&draw)), Some(&both));
    assert_eq!(Rule::default().opened(Some(&draw)), None);
    // A pixel stage that opens more than its draw knows of, or no one knows what.
    let less = Binding { typed_entries: of(&[1, 70]), ..draw.clone() };
    assert_eq!(on.opened(Some(&less)), None);
    let unknown = std::rc::Rc::new(Binding { typed_entries: None, ..(*ps).clone() });
    assert_eq!(on.opened(Some(&Binding { ps: Some(unknown), ..draw.clone() })), None);
    assert_eq!(on.opened(Some(&Binding { typed_entries: None, ..draw })), None);
    assert_eq!(on.opened(None), None);
    // One that also computes the index of a typed buffer: with it go the entries it declares and never
    // names. Of a program whose reads nobody knows, all.
    let mut far = both;
    far.elsewhere = true;
    let table = Binding { typed_buffers: true, typed_entries: Some(far), table_entries: vec![(0, 73)], ..Binding::default() };
    assert_eq!(on.opened(Some(&table)), None);
    let reads = of(&(0..73).filter(|n| ![5, 71].contains(n)).collect::<Vec<_>>());
    let table = Binding { table_reads: reads, bake_meta_cache: Default::default(), ..table };
    assert_eq!(on.opened(Some(&table)).unwrap().list(), [(0, 1), (0, 2), (0, 5), (0, 70), (0, 71)]);
    // A program nobody knows gets every entry, one without a typed buffer none.
    assert!(TypedPromote::of(true, None, 0, 5).wants(1000) && !TypedPromote::of(false, None, 0, 5).wants(5));
}

/// `BAREMETAL_TYPED_PROGRAMS=<list>`: a line `name<tab>file` for each converted program on this
/// machine; prints what the host finds for those with a typed buffer, for a comparison with another
/// scan of them.
#[test]
#[ignore = "needs a list of converted programs"]
fn the_entries_of_converted_programs() {
    let list = std::fs::read_to_string(std::env::var("BAREMETAL_TYPED_PROGRAMS").expect("a list")).unwrap();
    let (mut typed, mut known) = (0, 0);
    for line in list.lines() {
        let (name, file) = line.split_once('\t').expect("name, file");
        let bytes = std::fs::read(file).unwrap();
        let Some(Ok(shader)) = crate::native_entry::unseal(&bytes).and_then(crate::native_entry::decode) else { continue };
        let b = Binding::of(&shader);
        if !b.typed_buffers {
            continue;
        }
        typed += 1;
        known += usize::from(b.typed_entries.is_some());
        let set = b.typed_entries.unwrap_or_default();
        let entries: Vec<_> = set.list().iter().map(|(slot, entry)| format!("{slot}:{entry}")).collect();
        println!("TYPED\t{name}\t{}\t{}\t{}\t{}", u8::from(b.typed_entries.is_none()), u8::from(set.elsewhere), u8::from(b.heap), entries.join(" "));
    }
    println!("{typed} programs with typed buffers, {known} with their entries known");
}
