//! The camera of the frame the title is drawing (`BAREMETAL_SMOOTH`).
//!
//! What the title does (its executable, version 1.0.2.1, image offsets). It keeps the cameras of its
//! views in tables of two records of 0x730 bytes each; that of the main view is at +0xa94bbb0. Its
//! update side writes the one its update index names (+0xa210d10; written by +0x6544d0, flipped by
//! +0x511ad0). Its render thread (+0x23cefb0) runs the draw lists of a frame with the one the drawing
//! index names (+0xa210d14) and flips that index only when they are through (+0x23cf3e0). So while a
//! pass of a frame is being recorded, the drawing index names the camera the frame is drawn with, and
//! nothing writes it.
//!
//! In a record: the camera's axes and place as rows of four at +0xc0 (right, up, back, eye); a 1 at
//! +0x6cc for the views that are no camera; the near and far planes, the vertical field of view in
//! degrees and the aspect at +0x6d0; a 1 at +0x714 for a perspective view.
//!
//! All of it is known from reading the executable. What a run shows is judged by the presenter against
//! the title's own motion vectors (`baremetal_backend::smooth::judge`), and a camera that does not
//! explain them is not used.

use baremetal_gpu::native::View;

const TABLE: usize = 0xa94_bbb0;
const RECORD: usize = 0x730;
const DRAWING: usize = 0xa21_0d14;

/// The code that flips the drawing index, the code that names the update index beside it, and the
/// one that names the table: another build of the title is left alone.
const BUILD: [(usize, &[u8]); 3] = [
    (
        0x23c_f3e0,
        &[0xb8, 1, 0, 0, 0, 0x2b, 0x41, 0x5c, 0x89, 0x41, 0x5c, 0xc3],
    ),
    (0x51_1ad5, &[0x2b, 0x05, 0x35, 0xf2, 0xcf, 0x09]),
    (0x65_4725, &[0x4c, 0x8d, 0x35, 0x84, 0x74, 0x2f, 0x0a]),
];

/// Reads the title's memory: `false` when it cannot be read.
type Read<'a> = &'a dyn Fn(usize, &mut [u8]) -> bool;

/// Whether the image at `base` is the build this module knows.
fn known_build(base: usize, read: Read) -> bool {
    BUILD.iter().all(|(at, code)| {
        let mut there = [0; 12];
        let there = &mut there[..code.len()];
        read(base + at, there) && there == *code
    })
}

/// The camera a record holds; `None` for a view that is no camera.
fn view_of(record: &[u8; RECORD]) -> Option<View> {
    let word = |at: usize| u32::from_le_bytes(std::array::from_fn(|i| record[at + i]));
    let row = |at: usize| std::array::from_fn(|i| f32::from_bits(word(at + 4 * i)));
    if word(0x714) & 0xff != 1 || word(0x6cc) & 0xff != 0 {
        return None;
    }
    let [near, far, degrees] = row(0x6d0);
    let view = View {
        right: row(0xc0),
        up: row(0xd0),
        back: row(0xe0),
        eye: row(0xf0),
        tan_y: (degrees.to_radians() * 0.5).tan(),
        aspect: f32::from_bits(word(0x6dc)),
        near,
        far,
    };
    view.is_sound().then_some(view)
}

/// The camera the drawing index names in the image at `base`.
fn drawing_in(base: usize, read: Read) -> Option<View> {
    let mut index = [0; 4];
    if !read(base + DRAWING, &mut index) {
        return None;
    }
    let index = u32::from_le_bytes(index) as usize;
    if index > 1 {
        return None;
    }
    let at = base + TABLE + index * RECORD;
    let [mut record, mut again] = [[0; RECORD]; 2];
    // Nothing should write it now: read twice, a record that changes meanwhile is not used.
    if !read(at, &mut record) || !read(at, &mut again) || record != again {
        return None;
    }
    view_of(&record)
}

/// The camera of the frame the title is drawing. Called while it records a pass of the frame.
#[cfg(all(target_vendor = "apple", target_arch = "aarch64"))]
pub(crate) fn drawing() -> Option<View> {
    static BASE: std::sync::OnceLock<Option<usize>> = std::sync::OnceLock::new();
    let read = |at: usize, out: &mut [u8]| baremetal_gpu::native::safe_read(at as *const u8, out);
    let base = (*BASE.get_or_init(|| {
        let base = crate::runtime::main_image().filter(|&base| known_build(base, &read));
        match base {
            Some(base) => tracing::info!("smooth: the title's camera is read at {:#x}", base + TABLE),
            None => tracing::warn!("smooth: not the title's build this knows: its camera is not read, and pictures are carried by its motion vectors alone"),
        }
        base
    }))?;
    drawing_in(base, &read)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    const BASE: usize = 0x1_4000_0000;

    fn put(record: &mut [u8], at: usize, words: &[f32]) {
        for (i, w) in words.iter().enumerate() {
            record[at + 4 * i..][..4].copy_from_slice(&w.to_le_bytes());
        }
    }

    /// A record of a camera at `eye` that looks along +y, z up.
    fn record(eye: [f32; 3]) -> [u8; RECORD] {
        let mut r = [0xaa; RECORD];
        put(&mut r, 0xc0, &[1.0, 0.0, 0.0, 0.0]);
        put(&mut r, 0xd0, &[0.0, 0.0, 1.0, 0.0]);
        put(&mut r, 0xe0, &[0.0, -1.0, 0.0, 0.0]);
        put(&mut r, 0xf0, &[eye[0], eye[1], eye[2], 1.0]);
        put(&mut r, 0x6d0, &[0.1, 5000.0, 50.0, 16.0 / 9.0]);
        r[0x6cc] = 0;
        r[0x714] = 1;
        r
    }

    /// Memory that holds `parts`, and nothing else.
    pub(crate) fn memory(parts: Vec<(usize, Vec<u8>)>) -> impl Fn(usize, &mut [u8]) -> bool {
        move |at, out| {
            let part = parts
                .iter()
                .find(|(from, bytes)| *from <= at && at + out.len() <= from + bytes.len());
            part.map(|(from, bytes)| out.copy_from_slice(&bytes[at - from..][..out.len()]))
                .is_some()
        }
    }

    #[test]
    fn a_record_gives_the_camera_it_was_made_from() {
        let view = view_of(&record([1.0, -2.0, 3.0])).expect("a camera");
        assert_eq!((view.right, view.up), ([1.0, 0.0, 0.0], [0.0, 0.0, 1.0]));
        assert_eq!((view.back, view.eye), ([0.0, -1.0, 0.0], [1.0, -2.0, 3.0]));
        assert!((view.tan_y - 25f32.to_radians().tan()).abs() < 1e-6);
        assert_eq!(
            (view.near, view.far, view.aspect),
            (0.1, 5000.0, 16.0 / 9.0)
        );
    }

    #[test]
    fn what_is_no_camera_gives_none() {
        let with = |at: usize, value: u8| {
            let mut r = record([0.0; 3]);
            r[at] = value;
            view_of(&r)
        };
        assert!(with(0x714, 1).is_some());
        assert!(with(0x714, 0).is_none(), "not a perspective view");
        assert!(with(0x6cc, 1).is_none(), "the title's flag for other views");
        assert!(with(0xc3, 0x7f).is_none(), "axes that are none");
        assert!(view_of(&[0; RECORD]).is_none(), "never written");
    }

    #[test]
    fn the_drawing_index_picks_the_record() {
        let at = |index: u32| {
            let mut table = record([1.0, 0.0, 0.0]).to_vec();
            table.extend(record([2.0, 0.0, 0.0]));
            let parts = vec![
                (BASE + TABLE, table),
                (BASE + DRAWING, index.to_le_bytes().to_vec()),
            ];
            drawing_in(BASE, &memory(parts)).map(|v| v.eye[0])
        };
        assert_eq!([at(0), at(1), at(2)], [Some(1.0), Some(2.0), None]);
        assert!(drawing_in(BASE, &memory(vec![])).is_none(), "not mapped");
    }

    #[test]
    fn a_record_written_meanwhile_is_not_used() {
        let reads = std::cell::Cell::new(0);
        let read = |at: usize, out: &mut [u8]| {
            reads.set(reads.get() + 1);
            match at - BASE {
                DRAWING => out.fill(0),
                _ => out.copy_from_slice(&record([reads.get() as f32, 0.0, 0.0])),
            }
            true
        };
        assert!(drawing_in(BASE, &read).is_none());
    }

    #[test]
    fn another_build_is_left_alone() {
        let parts = |change: usize| {
            let parts = BUILD.iter().enumerate().map(|(i, (at, code))| {
                let mut code = code.to_vec();
                code[2] ^= u8::from(i == change);
                (BASE + at, code)
            });
            memory(parts.collect())
        };
        assert!(known_build(BASE, &parts(usize::MAX)));
        assert!((0..BUILD.len()).all(|i| !known_build(BASE, &parts(i))));
    }
}
