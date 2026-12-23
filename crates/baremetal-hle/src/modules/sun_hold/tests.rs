use super::*;

/// The mock image reaches just past the last place looked at.
const SIZE: usize = INDEX + 8;

/// The title's side as the module docs have it.
struct Title {
    image: Vec<u64>,
    phase: Vec<u64>,
    viewport: Vec<u64>,
    /// What the map in memory was drawn with, and in which frame.
    map: Option<(Vec<u8>, u32)>,
    frame: u32,
    searched: u32,
}

/// What a frame's shading reads.
struct Shaded {
    block: Vec<u8>,
    did: Did,
}

impl Title {
    fn new() -> Title {
        let mut t = Title {
            image: vec![0; SIZE / 8],
            phase: vec![0; 0x5000 / 8],
            viewport: vec![0; 0x730 / 8],
            map: None,
            frame: 0,
            searched: 0,
        };
        t.put(UPDATE_CODE, &UPDATE_BYTES);
        t.put(ACTIVE_CODE, &ACTIVE_BYTES);
        t.put(FIT_CODE, &FIT_BYTES);
        t.put(SIZE_CODE, &SIZE_BYTES);
        t.put(METHODS - 8, &0x1234u64.to_le_bytes());
        for at in 0..METHOD_COUNT {
            let code = match at {
                UPDATE => UPDATE_CODE,
                ACTIVE => ACTIVE_CODE,
                _ => 0x10_0000 + at * 0x10,
            };
            let code = (t.base() + code) as u64;
            t.put(METHODS + at * 8, &code.to_le_bytes());
        }
        let (methods, phase) = ((t.base() + METHODS) as u64, t.phase.as_ptr() as u64);
        t.phase[0] = methods;
        t.put(PHASE, &phase.to_le_bytes());
        t.phase[VIEWPORT / 8] = t.viewport.as_ptr() as u64;
        t.put(FLAGS, &[1]);
        t.put(CASCADES, &[0xF]);
        t.camera([0.0; 3], 0.0);
        t.zoom(0.7);
        t
    }

    fn base(&self) -> usize {
        self.image.as_ptr() as usize
    }

    fn put(&mut self, at: usize, bytes: &[u8]) {
        assert!(at + bytes.len() <= SIZE);
        // SAFETY: inside the mock image.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), self.image.as_mut_ptr().cast::<u8>().add(at), bytes.len()) };
    }

    fn view(&mut self, at: usize, floats: &[f32]) {
        for (i, f) in floats.iter().enumerate() {
            // SAFETY: inside the mock viewport.
            unsafe { self.viewport.as_mut_ptr().cast::<u8>().add(at + i * 4).cast::<f32>().write(*f) };
        }
    }

    /// The camera at `place`, turned by `degrees` about the up axis.
    fn camera(&mut self, place: [f32; 3], degrees: f32) {
        let (s, c) = degrees.to_radians().sin_cos();
        self.view(AXES, &[c, s, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, -s, c, 0.0, 0.0]);
        self.view(AXES + 0x30, &place);
    }

    fn zoom(&mut self, tangent: f32) {
        self.view(TANGENTS, &[tangent, tangent * 0.5625]);
    }

    fn block(&self, index: usize) -> *mut u8 {
        (self.base() + SUN + FIRST + index * BLOCK) as *mut u8
    }

    fn index(&self) -> usize {
        self.image[INDEX / 8] as usize & 1
    }

    /// The title's update: every byte of the block says which frame wrote it, but for what the title takes
    /// from its settings and the sun.
    fn own(&self, light: f32, counts: u8, map: u64) {
        let block = self.block(self.index());
        let (s, c) = light.to_radians().sin_cos();
        let mut bytes = vec![self.frame as u8; BLOCK];
        bytes[COUNTS..COUNTS + 8].fill(counts);
        bytes[FEATURES] = 0x27 | (self.frame as u8 & 1) << 7;
        bytes[MAPS..MAPS + 8].copy_from_slice(&map.to_le_bytes());
        bytes[MAPS + 8..MAPS + 16].fill(0);
        for (i, f) in [c, s, 0.0, 0.0, -s, c, 0.0, 0.0].iter().enumerate() {
            bytes[LIGHT + i * 4..LIGHT + i * 4 + 4].copy_from_slice(&f.to_le_bytes());
        }
        for i in 0..4 {
            bytes[ENDS + i * 4..ENDS + i * 4 + 4].copy_from_slice(&(10.0f32 * (i + 1) as f32).to_le_bytes());
        }
        // SAFETY: the mock image's block and the mock phase's byte.
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), block, BLOCK);
            self.phase.as_ptr().cast::<u8>().cast_mut().add(WANTED).write(1);
        }
    }

    fn wanted(&self) -> bool {
        // SAFETY: inside the mock phase.
        unsafe { self.phase.as_ptr().cast::<u8>().add(WANTED).read_volatile() == 1 }
    }

    /// One frame of the title with `sun` in it.
    fn frame(&mut self, sun: &Sun, every: u32) -> Shaded {
        self.frame_with(sun, every, 40.0, 4, 0x1000)
    }

    fn frame_with(&mut self, sun: &Sun, every: u32, light: f32, counts: u8, map: u64) -> Shaded {
        self.frame += 1;
        let phase = self.phase.as_ptr() as usize;
        let on = self.image[FLAGS / 8] & 1 != 0;
        // The update's caller clears the byte first; the update does nothing without a sun.
        // SAFETY: the mock phase and image.
        let did = unsafe {
            self.phase.as_mut_ptr().cast::<u8>().add(WANTED).write(0);
            sun.update(phase, every, || {
                if on {
                    self.own(light, counts, map);
                }
            })
        };
        let wanted = self.wanted();
        self.searched += u32::from(wanted);
        self.image[INDEX / 8] ^= 1;
        // SAFETY: the mock image.
        let active = unsafe { sun.active() };
        // SAFETY: the mock block that was just written.
        let block = unsafe { std::slice::from_raw_parts(self.block(self.index() ^ 1), BLOCK) }.to_vec();
        if active && on {
            assert!(wanted, "a map is drawn without its part of the scene");
            self.map = Some((block.clone(), self.frame));
        } else {
            assert!(!wanted, "the scene is searched for nothing");
        }
        assert_eq!(active, did != Did::Kept);
        if on {
            // The map and the matrices it is read with are of one frame, the camera's part is of this one.
            let (with, _) = self.map.as_ref().expect("a map was drawn");
            for part in MAP {
                assert_eq!(block[part.clone()], with[part.clone()], "{part:x?}");
            }
            for at in [0, 0x8F, 0x2EB8, 0x2EBF, 0x2F20, 0x31FF, 0x3230, 0x3233, 0x3278, BLOCK - 1] {
                assert_eq!(block[at], self.frame as u8, "{at:#x}");
            }
        }
        Shaded { block, did }
    }

    fn run(&mut self, sun: &Sun, every: u32, frames: u32) -> Vec<Did> {
        (0..frames).map(|_| self.frame(sun, every).did).collect()
    }
}

fn drawn(did: &[Did]) -> String {
    did.iter().map(|d| if *d == Did::Kept { '-' } else { 'D' }).collect()
}

#[test]
fn a_still_camera_has_a_map_in_one_of_every_so_many_frames() {
    for (every, turns) in [(0, "DDDDDDDDD"), (1, "DDDDDDDDD"), (2, "D-D-D-D-D"), (3, "D--D--D--"), (8, "D-------D")] {
        let mut title = Title::new();
        let sun = Sun::new(title.base());
        let did = title.run(&sun, every, 9);
        assert_eq!(drawn(&did), turns, "{every}");
        // The scene is searched for the sun in just those frames.
        assert_eq!(title.searched as usize, turns.matches('D').count());
    }
}

#[test]
fn the_shaders_get_the_cascades_the_map_was_drawn_with_and_the_camera_of_the_frame() {
    // Checked in every frame by `frame_with`; here that the two do differ.
    let mut title = Title::new();
    let sun = Sun::new(title.base());
    title.frame(&sun, 3);
    let second = title.frame(&sun, 3);
    let third = title.frame(&sun, 3);
    assert_eq!((second.block[0], second.block[0x1000]), (2, 1));
    // Two frames on, the block that is written still has the first frame's cascades, not the second's.
    assert_eq!((third.block[0], third.block[0x1000]), (3, 1));
    // Places the update writes (its code's own offsets): the light's axes, the fades, the cascades' sizes,
    // offsets, viewports, places and depths, their ends and the limits of the last are the map's; the
    // camera's matrix, the clouds' shadow, the jitter, the planes and near and far are the frame's.
    for at in [0x90, 0xD0, 0x110, 0x120, 0x150, 0x1A0, 0x8D0, 0x1000, 0x2620, 0x2D80, 0x2E40, 0x2EA0, 0x2EB0, 0x2EF0, 0x3210, 0x3228, 0x3240, 0x3250] {
        assert_eq!(third.block[at], 1, "{at:#x}");
    }
    for at in [0x00, 0x30, 0x40, 0x60, 0x80, 0x2EB8, 0x2F20, 0x3020, 0x3024, 0x30F0, 0x31F8, 0x3230] {
        assert_eq!(third.block[at], 3, "{at:#x}");
    }
}

#[test]
fn a_camera_that_moves_turns_or_zooms_has_its_map_at_once() {
    let steps: [(&str, fn(&mut Title), Did); 7] = [
        ("half a metre", |t| t.camera([0.4, 0.3, 0.0], 0.0), Did::Kept),
        ("a metre", |t| t.camera([0.0, 1.0, 0.0], 0.0), Did::Camera),
        ("five degrees", |t| t.camera([0.0; 3], 5.0), Did::Kept),
        ("seven degrees", |t| t.camera([0.0; 3], 7.0), Did::Camera),
        ("a little nearer", |t| t.zoom(0.68), Did::Kept),
        ("a zoom", |t| t.zoom(0.5), Did::Camera),
        ("no number", |t| t.camera([f32::NAN, 0.0, 0.0], 0.0), Did::Camera),
    ];
    for (name, step, did) in steps {
        let mut title = Title::new();
        let sun = Sun::new(title.base());
        title.frame(&sun, 4);
        step(&mut title);
        assert_eq!(title.frame(&sun, 4).did, did, "{name}");
    }
}

#[test]
fn small_steps_add_up_to_a_new_map() {
    // The distance counts from where the map was drawn for, not from the last frame.
    let mut title = Title::new();
    let sun = Sun::new(title.base());
    let mut did = Vec::new();
    for step in 0..8 {
        title.camera([0.3 * step as f32, 0.0, 0.0], 0.0);
        did.push(title.frame(&sun, 8).did);
    }
    assert_eq!(drawn(&did), "D--D--D-");
}

/// How many frames there are from one map to the next, by how far the camera moves in each: the table of the
/// switch's note, which is what the hold saves. From 0.75 m a frame on it saves nothing.
#[test]
fn a_moving_camera_leaves_less_of_the_hold_and_a_fast_one_none() {
    let note = include_str!("../../../../../docs/switches/BAREMETAL_SUN_HOLD.md");
    for (metres, frames) in [(0.0, [2, 4, 8]), (0.1, [2, 4, 8]), (0.2, [2, 4, 4]), (0.37, [2, 3, 3]), (0.7, [2, 2, 2]), (0.8, [1, 1, 1]), (2.0, [1, 1, 1])] {
        for (every, frames) in [2, 4, 8].into_iter().zip(frames) {
            let mut title = Title::new();
            let sun = Sun::new(title.base());
            let maps = (0..48).filter(|&frame| {
                title.camera([metres * frame as f32, 0.0, 0.0], 0.0);
                title.frame(&sun, every).did != Did::Kept
            });
            assert_eq!(48 / maps.count(), frames, "{metres} m a frame, one map in {every}");
        }
        let line = format!("| {metres} m | {} | {} | {} |", frames[0], frames[1], frames[2]);
        assert!(note.contains(&line), "not in the note: {line}");
    }
}

#[test]
fn another_light_map_number_of_cascades_or_choice_of_them_has_its_map_at_once() {
    let cases = [
        ("the same", 40.0, 4, 0x1000, Did::Kept),
        ("the sun a tenth of a degree on", 40.1, 4, 0x1000, Did::Kept),
        ("the sun a degree on", 41.0, 4, 0x1000, Did::Sun),
        ("three cascades", 40.0, 3, 0x1000, Did::Sun),
        ("another map", 40.0, 4, 0x2000, Did::Sun),
    ];
    for (name, light, counts, map, did) in cases {
        let mut title = Title::new();
        let sun = Sun::new(title.base());
        title.frame(&sun, 4);
        assert_eq!(title.frame_with(&sun, 4, light, counts, map).did, did, "{name}");
    }
    let mut title = Title::new();
    let sun = Sun::new(title.base());
    title.frame(&sun, 4);
    title.put(CASCADES, &[1]);
    assert_eq!(title.frame(&sun, 4).did, Did::Sun);
    assert_eq!(title.frame(&sun, 4).did, Did::Kept);
}

#[test]
fn no_map_is_kept_over_frames_without_a_sun() {
    let mut title = Title::new();
    let sun = Sun::new(title.base());
    assert_eq!(drawn(&title.run(&sun, 4, 2)), "D-");
    // Without a sun the phase is active, as the title has it: it clears the map then.
    title.put(FLAGS, &[0]);
    assert_eq!(title.run(&sun, 4, 2), [Did::NoSun; 2]);
    title.put(FLAGS, &[1]);
    assert_eq!(title.run(&sun, 4, 2), [Did::Turn, Did::Kept]);
}

#[test]
fn the_turn_may_change_while_the_title_runs() {
    let mut title = Title::new();
    let sun = Sun::new(title.base());
    assert_eq!(drawn(&title.run(&sun, 1, 3)), "DDD");
    assert_eq!(drawn(&title.run(&sun, 4, 6)), "D---D-");
    assert_eq!(drawn(&title.run(&sun, 1, 3)), "DDD");
    assert_eq!(sun.line(), "kept in 4 frames, drawn in 8 at their turn, 0 as the camera moved, 0 as the sun or its map changed; 0 without sun shadows");
}

#[test]
fn passes_of_the_last_frame_may_ask_while_the_next_update_runs() {
    let mut title = Title::new();
    let sun = Sun::new(title.base());
    title.frame(&sun, 2);
    // Frame 2 keeps the map; frame 3 draws one, and its update runs while frame 2's passes still ask.
    title.frame(&sun, 2);
    let phase = title.phase.as_ptr() as usize;
    // SAFETY: the mock image and phase.
    unsafe {
        assert!(!sun.active());
        sun.update(phase, 2, || {
            assert!(!sun.active());
            title.own(40.0, 4, 0x1000);
        });
        assert!(!sun.active());
    }
    title.image[INDEX / 8] ^= 1;
    // SAFETY: as above.
    assert!(unsafe { sun.active() });
}

#[test]
fn an_index_that_is_none_leaves_everything_to_the_title() {
    let mut title = Title::new();
    let sun = Sun::new(title.base());
    title.run(&sun, 4, 2);
    title.image[INDEX / 8] = 7;
    let mut own = false;
    // SAFETY: the mock image and phase; ours must not touch a block here.
    unsafe {
        assert_eq!(sun.update(title.phase.as_ptr() as usize, 4, || own = true), Did::Turn);
        assert!(sun.active());
    }
    assert!(own);
}

#[test]
fn only_the_two_methods_of_the_known_build_are_replaced() {
    let mut title = Title::new();
    let base = title.base();
    // SAFETY: the mock image, whose methods nothing calls.
    unsafe {
        assert!(known_code(base));
        let ours = methods(base, 0x11, 0x22);
        for at in 0..=METHOD_COUNT {
            let has = ((ours as usize + at * 8 - 8) as *const u64).read();
            let own = ((base + METHODS + at * 8 - 8) as *const u64).read();
            let want = [(UPDATE + 1, 0x11), (ACTIVE + 1, 0x22)].iter().find(|w| w.0 == at).map_or(own, |w| w.1);
            assert_eq!(has, want, "{at}");
        }
        assert!(route(base, ours));
        assert_eq!(title.phase[0], ours);
        // Once is enough; a phase made again is routed again; no phase, or one with other methods, is not.
        assert!(!route(base, ours));
        title.phase[0] = (base + METHODS) as u64;
        assert!(route(base, ours));
        title.phase[0] = 0x5678;
        assert!(!route(base, ours));
        assert_eq!(title.phase[0], 0x5678);
        title.put(PHASE, &[0; 8]);
        assert!(!route(base, ours));
    }
    for at in [UPDATE_CODE + 6, ACTIVE_CODE, FIT_CODE + 10, SIZE_CODE + 3, METHODS + UPDATE * 8, METHODS + ACTIVE * 8] {
        let mut title = Title::new();
        title.put(at, &[0x90]);
        // SAFETY: the mock image.
        assert!(!unsafe { known_code(title.base()) }, "{at:#x}");
    }
}

#[test]
fn the_code_compared_names_the_places_used() {
    let to = |at: usize, end: usize, bytes: &[u8]| at + end + i32::from_le_bytes(bytes.try_into().unwrap()) as usize;
    let number = |bytes: &[u8]| u32::from_le_bytes(bytes.try_into().unwrap()) as usize;
    assert_eq!(to(UPDATE_CODE + 5, 7, &UPDATE_BYTES[7..11]), FLAGS);
    assert_eq!(number(&UPDATE_BYTES[16..20]), WANTED);
    assert_eq!(to(FIT_CODE, 7, &FIT_BYTES[3..7]), INDEX);
    assert_eq!(to(FIT_CODE + 7, 7, &FIT_BYTES[10..14]), SUN);
    assert_eq!(number(&SIZE_BYTES[3..7]), BLOCK);
    assert_eq!(number(&SIZE_BYTES[11..15]), FIRST);
    assert!(MAP.windows(2).all(|w| w[0].end <= w[1].start) && MAP[3].end <= BLOCK);
}

#[test]
fn the_switch_is_a_number_of_frames() {
    for none in [None, Some(""), Some(" "), Some("0"), Some("off")] {
        assert_eq!(parse(none), Ok(None), "{none:?}");
    }
    for n in 1..=LONGEST {
        assert_eq!(parse(Some(&format!(" {n} "))), Ok(Some(n)));
    }
    for bad in ["9", "-1", "2.5", "on", "1/2"] {
        assert!(parse(Some(bad)).is_err(), "{bad}");
    }
}
