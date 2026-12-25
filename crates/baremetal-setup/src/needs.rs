//! What the game does not start without, whatever a list says or leaves out.

use std::fs::File;
use std::path::Path;

use crate::find::Found;
use crate::set::Home;
use crate::trouble::Trouble;
use crate::{Places, files};

/// The version of the game the app was made for. The app brings the code of this one program along in its
/// own form, so no other program will do.
pub const VERSION: &str = "1.0.2.1";
/// When that program was built and how much memory it takes, as its own header says.
const BUILT: u32 = 0x6AF7_83D4;
const IMAGE: u32 = 0x0B06_D000;

/// Without one of these archives the game ends in its first seconds.
pub(crate) const PACKS: [&str; 2] = [
    "appdata0.rpf.gpk",
    "data/ttdb/graphics/ttdb_graphics.ttpf.gpk",
];

/// What has to lie beside the program, in small letters: the libraries it names itself, and the file that
/// names the game (the saves lie in a folder of that name).
pub(crate) const BESIDE: [&str; 8] = [
    "bink2scarlett.dll",
    "xboxbvhbuilder.dll",
    "amd_fidelityfx_loader_xbox.dll",
    "libhttpclient.gdk.dll",
    "msvcp140.dll",
    "vcruntime140.dll",
    "vcruntime140_1.dll",
    "microsoftgame.config",
];

/// The note that comes with the graphics programs (crates/baremetal-metal, prebuilt.rs). They are made on a
/// computer, an iPhone cannot do it: without them there is no picture.
pub(crate) const GRAPHICS: &str = "PREBUILT";

pub(crate) fn graphics_are_here(places: &Places) -> bool {
    places.home(Home::LibraryCache).join(GRAPHICS).is_file()
}

/// Whether `path` is a program, but not the one the app was made for. A file that cannot be read or is no
/// program at all is another matter: the comparison with the list finds it.
pub(crate) fn is_another_version(path: &Path) -> bool {
    let mut head = [0; 4096];
    let read = File::open(path).and_then(|f| files::read_at(&f, &mut head, 0));
    let number = |at: usize| {
        let bytes = head.get(at..at + 4)?;
        Some(u32::from_le_bytes(bytes.try_into().ok()?))
    };
    if read.is_err() || !head.starts_with(b"MZ") {
        return false;
    }
    let Some(at) = number(60).map(|at| at as usize) else {
        return false;
    };
    number(at) == Some(u32::from_le_bytes(*b"PE\0\0"))
        && (number(at + 8), number(at + 80)) != (Some(BUILT), Some(IMAGE))
}

/// Whether the set in `found` is of any use on this phone. Asked before the first byte is copied: a hundred
/// gigabytes later would be late.
pub(crate) fn fits(places: &Places, found: &Found) -> Result<(), Trouble> {
    let mut files = found.set.files.iter().zip(&found.files);
    if let Some((_, program)) = files.clone().find(|(f, _)| f.is_program())
        && is_another_version(program)
    {
        return Err(Trouble::another_version());
    }
    if !graphics_are_here(places)
        && !files.any(|(f, _)| f.home == Home::LibraryCache && f.path == GRAPHICS)
    {
        return Err(Trouble::no_graphics());
    }
    Ok(())
}
