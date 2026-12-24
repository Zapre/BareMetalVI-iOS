//! A person's program finds its textures through the number of a material (`words.rs`): emptied, they
//! come back before the draw with the switch on, and stay black with it off.

use super::super::cloth::tests::{Draw, MASK, MATERIAL, NAME, place};
use super::super::FastMode;
use super::*;
use crate::native::list::WordStep;
use crate::native::textures::HEAP_READ_KEEP;
use crate::native::textures::placed_key;
use baremetal_backend::resources::DrawCall;
use baremetal_formats::texture::Swizzle;

/// The number of the material, and where the word of its texture is in the 100 bytes of it.
const NUMBER: u32 = 5;
const WORD: usize = 0x40;

/// The program: the word at root constant 1 of the buffer is a material's number, and at 100 bytes
/// times that number are the indices of its textures.
fn words() -> TextureWords {
    let mut w = TextureWords::default();
    let mut step = |s| w.step(s).unwrap();
    let place = step(WordStep::Root { slot: 4, dword: 1 });
    let number = step(WordStep::Word { table: 0, entry: 0, at: place });
    let size = step(WordStep::Const(100));
    let start = step(WordStep::Mul(number, size));
    let offset = step(WordStep::Const(WORD as u32));
    let at = step(WordStep::Add(start, offset));
    let index = step(WordStep::Word { table: 0, entry: 0, at });
    w.indices.push(index);
    w.done()
}

/// The title places a texture of 32x32 texels at `at` and writes the record of its view into entry `entry`, with
/// the description a view has in the game: the host can make it from that alone. Its key.
pub(in crate::native::textures::bake) fn real(d: &mut Draw, entry: usize, at: usize) -> usize {
    let address = d.s.address(at) as u64;
    let words = [3, 0, 0, 0, 32, 0, 32, 1 | 1 << 16, 28, 1, 0, 0x100 | Swizzle::LINEAR.0, 0, 0];
    let key = placed_key(address, &words);
    d.s.t.placed_view(address, key, 1, crate::resource::placed_info(address, &words).unwrap(), true);
    let mut view = [0; 16];
    (view[0], view[1], view[5], view[7]) = (28, 4, u32::MAX, 1);
    (view[10], view[11]) = (address as u32, (address >> 32) as u32);
    let record = d.s.records[entry].as_ptr() as u64;
    crate::descriptor::record(record, View::Placed(false, words, view));
    assert!(d.s.t.host.mirror(record).unwrap());
    d.s.keys.push(key);
    d.s.submit(&[]);
    key
}

/// Where the draws of these tests have their mask and their table.
pub(in crate::native::textures::bake) const MASK_AT: usize = 0x8000;
pub(in crate::native::textures::bake) const TABLE_AT: usize = 0xa000;

/// A person's draw, whose mask nothing but [`words`] names. And the mask's key.
pub(in crate::native::textures::bake) fn person() -> (Draw, usize) {
    let mut d = Draw::new();
    let mask = real(&mut d, MASK, MASK_AT);
    d.s.memory[0x5000 + MATERIAL..][..4].copy_from_slice(&NUMBER.to_le_bytes());
    d.s.memory[0x5000 + NUMBER as usize * 100 + WORD..][..4].copy_from_slice(&(MASK as u32).to_le_bytes());
    d.b.ps = Some(Rc::new(Binding { texture_words: words(), ..Binding::default() }));
    (d, mask)
}

/// Another thing is placed over the memory of entry `entry`'s texture `key`, and no work names that one for a while:
/// the host gives it up and empties its entry. The title's records stay as they are.
pub(in crate::native::textures::bake) fn cover(d: &mut Draw, entry: usize, key: usize, at: usize) {
    let record = d.s.records[entry];
    // None is kept for being small or while there is room (`textures/kept.rs`).
    d.s.t.kept = crate::native::textures::kept::Kept::new(0);
    place(&mut d.s, 1, at - 0x80, 8);
    let rows = d.s.address(0x6000) as u64;
    crate::descriptor::record(d.s.records[1].as_ptr() as u64, View::Constant(rows, 48));
    d.s.rest();
    assert!(d.s.t.host.is_covered(key), "given up as covered");
    assert_eq!((d.s.shown(entry), d.s.records[entry]), (0, record), "its entry is emptied, its record is there");
}

/// A submission of the draw: what its scan names is made and filled before it.
pub(in crate::native::textures::bake) fn draw(d: &mut Draw, mode: FastMode) {
    let lists = d.lists(NAME, DrawCall::Mesh { groups: [1, 1, 1] });
    d.s.t.keep_heap_draw_sources_in(lists.iter().flatten().map(|l| &**l), mode);
    d.s.submit(&[]);
}

#[test]
fn a_persons_emptied_texture_is_shown_again_before_its_draw() {
    for mode in [FastMode::Off, FastMode::On] {
        for on in [false, true] {
            HERE.set(Some(on));
            let (mut d, mask) = person();
            assert_eq!(d.s.texel(MASK), 0x11);
            cover(&mut d, MASK, mask, MASK_AT);
            draw(&mut d, mode);
            assert_eq!(d.s.shown(MASK) != 0, on, "{mode:?}: the switch is {on}");
            assert_eq!(d.s.t.host.is_covered(mask), !on);
            if on {
                assert_eq!(d.s.texel(MASK), 0x11, "filled from the title's memory");
                // It stays while it is drawn, and the thing over its memory never empties it again.
                for _ in 0..3 * HEAP_READ_KEEP {
                    draw(&mut d, mode);
                    assert_ne!(d.s.shown(MASK), 0);
                }
                d.s.rest();
                assert_ne!(d.s.shown(MASK), 0);
            }
            HERE.set(None);
        }
    }
}

/// The textures of a material are not looked for again at each of its draws, but often enough that none of
/// them is taken for one out of use.
#[test]
fn a_materials_textures_are_named_every_few_submissions() {
    let (d, _) = person();
    let memory = d.s.t.host.memory();
    let mut memo = Memo::default();
    let mut names = |serial: Option<u64>, draw: &Draw| {
        let mut n = Vec::new();
        let roots = draw.roots.iter().map(|(i, r)| (*i, RootRef::from_root(r)));
        name(&d.s.t.host, &memory, &draw.b, &d.s.heap, roots, &mut memo, (serial.unwrap_or(0), serial.is_some()), |_| {}, |i| n.push(i));
        n
    };
    let named: Vec<usize> = (1..=17).map(|serial| names(Some(serial), &d).len()).collect();
    assert_eq!((named.iter().sum::<usize>(), named[0], named[8], named[16]), (3, 1, 1, 1), "{named:?}");
    assert_eq!(names(None, &d), [MASK], "a scan that is kept has them each time");
    const { assert!(2 * AGAIN < HEAP_READ_KEEP) };
}

/// Every record and every word on the way is told, so that a kept result falls with any of them.
#[test]
fn what_was_read_on_the_way_is_told() {
    let (d, _) = person();
    let (mut records, mut read) = (Vec::new(), Vec::new());
    let roots = d.roots.iter().map(|(i, r)| (*i, RootRef::from_root(r)));
    let ps = d.b.ps.as_ref().unwrap();
    let mut found = Vec::new();
    follow(&d.s.t.host, &d.s.t.host.memory(), &ps.texture_words, roots, &mut Vec::new(), None, |r| match r {
        Read::Record(_, entry, _) => records.push(entry),
        Read::Word(at, word) => read.push((at as usize - d.s.address(0x5000), word.map(u32::from_le_bytes))),
    }, |_, _| true, |index, slot| found.push((index, slot)));
    assert_eq!(found, [(MASK, 0)]);
    assert_eq!(records, [2], "the buffer's view, once");
    assert_eq!(read, [(MATERIAL, Some(NUMBER)), (NUMBER as usize * 100 + WORD, Some(MASK as u32))]);
}

/// A number that differs from pixel to pixel picks a slot of a layered material: every slot's textures are named,
/// and what leads to the material is read once.
#[test]
fn every_slot_of_a_layered_material_is_named() {
    let mut w = TextureWords::default();
    let mut step = |s| w.step(s).unwrap();
    let place = step(WordStep::Root { slot: 4, dword: 1 });
    let unused = step(WordStep::Const(77));
    let (slot, size) = (step(WordStep::Slot), step(WordStep::Const(6)));
    let row = step(WordStep::Shl(slot, size));
    let start = step(WordStep::Word { table: 0, entry: 0, at: place });
    let at = step(WordStep::Add(row, start));
    let index = step(WordStep::Word { table: 0, entry: 0, at });
    assert_eq!(step(WordStep::Const(6)), size, "a step is kept once");
    assert_ne!(unused, size);
    w.indices.push(index);
    let w = w.done();
    let (mut read, mut found, mut places) = (Vec::new(), Vec::new(), Vec::new());
    let mut values = Vec::new();
    for going_on in [true, false] {
        w.follow(
            &mut values,
            |slot, dword| (slot == 4 && dword == 1).then_some(0x120),
            |_, _, at| {
                read.push(at);
                // The last slots lie past the buffer.
                if at == 0x120 { Some(0x400) } else { (at < 0x400 + 64 * 10).then_some(at / 64) }
            },
            |_, _| None,
            |place| {
                places.push(place);
                going_on
            },
            |index, slot| found.push((index, slot)),
        );
    }
    assert_eq!(found, (0..10).map(|n| (16 + n, n)).collect::<Vec<_>>());
    assert_eq!(read.iter().filter(|&&at| at == 0x120).count(), 2, "once a draw");
    assert_eq!(read.len(), 2 + crate::native::list::TEXTURE_INDEX_SLOTS as usize, "known by its place, nothing more is read");
    assert_eq!(places[0], places[1]);
}
