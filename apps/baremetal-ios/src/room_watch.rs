//! The phone's side of `room.rs`: a thread that reads the room which is really empty, for one log line every ten
//! seconds, and tells where the shader files were found, a minute after the game's start and when a world appears.
//!
//! On a thread of its own because a reading asks the kernel for the disk: in the standstill of 22 December 2026 the
//! calls that did so never came back. Then these lines end, and nothing else waits for them.

use std::sync::OnceLock;
use std::time::Instant;

use baremetal_metal::packed_cache::{self, Counts};

use crate::logln;
use crate::room::{self, Short, Told, Watch};

/// The game's start: when, and what the shader files had been read for before it (the checks read them too).
static GAME: OnceLock<(Instant, Files)> = OnceLock::new();
/// Metal libraries, then translations: `None` where nothing counts those.
type Files = (Counts, Option<Counts>);

/// Starts the thread. Once, at launch.
pub fn start() {
    if let Err(e) = std::thread::Builder::new().name("room".into()).spawn(watch) {
        logln!("room: no thread to follow it ({e})");
    }
}

/// Whether the game may start with the room that is really empty now (`BAREMETAL_START_ROOM_MB`); the log says why not.
/// `anyway`: the player was asked and said so.
pub fn may_start(anyway: bool) -> Result<(), Short> {
    let raw = baremetal_core::switches::START_ROOM_MB.var().ok();
    let (limit, note) = room::start_limit(raw.as_deref());
    if let Some(note) = note {
        logln!("{note}");
    }
    let empty = crate::data::really_empty();
    if anyway {
        logln!("boot: started anyway, by hand, whatever room there is");
    }
    room::may_start(empty, limit, anyway).inspect_err(|short| logln!("{}", short.line()))
}

/// The game is about to start.
pub fn game_starts() {
    let _ = GAME.set((Instant::now(), shader_files()));
}

fn shader_files() -> Files {
    (
        baremetal_metal::disk::served(),
        baremetal_gpu::shader_cache::served(),
    )
}

fn watch() {
    let start = Instant::now();
    let (mut room, mut told) = (Watch::default(), Told::default());
    let mut in_game = false;
    // The game's frames and draws at the last look.
    let mut drawn = (0, 0);
    loop {
        let asked = Instant::now();
        let empty = crate::data::really_empty();
        let (took, at) = (asked.elapsed(), start.elapsed());
        let game = GAME.get();
        if game.is_some()
            && !std::mem::replace(&mut in_game, true)
            && let Some(line) = room.game_starts(at, empty)
        {
            logln!("{line}");
        }
        if let Some(line) = room.look(at, empty, took) {
            logln!("{line}");
        }
        if let Some((began, before)) = game {
            let now = (
                baremetal_hle::stall::title_frame().unwrap_or(0),
                baremetal_gpu::native::draws_recorded(),
            );
            let world = baremetal_hle::modules::stream_budget::draws_a_world(
                now.0.saturating_sub(drawn.0),
                now.1.saturating_sub(drawn.1),
            );
            drawn = now;
            if let Some(when) = told.look(began.elapsed(), world) {
                let (libraries, translations) = shader_files();
                let libraries = libraries.since(&before.0);
                let translations = translations.map(|t| t.since(&before.1.unwrap_or_default()));
                logln!(
                    "{}",
                    packed_cache::line(&when, &libraries, translations.as_ref())
                );
            }
        }
        std::thread::sleep(Watch::LOOK);
    }
}
