//! The title's film library itself, as a Windows program calls it, and the title's four file functions for it.
use crate::modules::films::{self, Library};
use std::cell::Cell;
use std::ffi::{CString, c_void};
use std::fs::File;
use std::os::windows::fs::FileExt;
use std::path::Path;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

#[link(name = "kernel32")]
unsafe extern "system" {
    fn LoadLibraryExA(name: *const i8, file: *mut c_void, flags: u32) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, name: *const i8) -> *mut c_void;
}

pub struct Bink {
    module: usize,
    pub library: Library,
}

unsafe fn call(f: usize, a: &[u64]) -> u64 {
    let a = |i: usize| a.get(i).copied().unwrap_or(0);
    // SAFETY: a function of the library, which takes up to four whole numbers; more registers do no harm.
    unsafe {
        let f: unsafe extern "win64" fn(u64, u64, u64, u64) -> u64 = std::mem::transmute(f);
        f(a(0), a(1), a(2), a(3))
    }
}

/// The archives of the title, by the numbers the film file gives them.
static ARCHIVES: OnceLock<Vec<File>> = OnceLock::new();
/// Bytes that were read of the archives, and reads.
pub static READ: AtomicU64 = AtomicU64::new(0);

/// A clip as a file: which archive, where it starts, how far the library has read, and whether the reads go by the
/// films' way or straight to the archive.
struct Open {
    archive: u32,
    from: u64,
    size: u64,
    at: u64,
    ours: bool,
}

thread_local!(static NEXT: Cell<(u32, u64, u64, bool)> = const { Cell::new((0, 0, 0, false)) });

fn theirs(archive: u32, at: u64, out: &mut [u8]) -> Result<usize, std::io::Error> {
    READ.fetch_add(out.len() as u64, Relaxed);
    let file = &ARCHIVES.get().expect("archives")[archive as usize];
    let mut done = 0;
    while done < out.len() {
        match file.seek_read(&mut out[done..], at + done as u64)? {
            0 => break,
            n => done += n,
        }
    }
    Ok(done)
}

unsafe extern "win64" fn file_open(slot: *mut u64, _name: *const i8, _size: *mut u64) -> i32 {
    let (archive, from, size, ours) = NEXT.get();
    let open = Box::new(Open { archive, from, size, at: 0, ours });
    // SAFETY: the library's place for our handle.
    unsafe { slot.write(Box::into_raw(open) as u64) };
    1
}

unsafe extern "win64" fn file_read(slot: *mut u64, to: *mut u8, n: u64) -> u64 {
    // SAFETY: our handle, and the library's buffer of `n` bytes.
    let (open, out) = unsafe {
        let open = &mut *(slot.read() as *mut Open);
        let n = n.min(open.size - open.at.min(open.size)) as usize;
        (open, std::slice::from_raw_parts_mut(to, n))
    };
    let at = open.from + open.at;
    let n = match films::installed() {
        Some(f) if open.ours => f.read(open.archive, at, out, |at, out| theirs(open.archive, at, out)),
        _ => theirs(open.archive, at, out),
    }
    .expect("a read of the archive");
    open.at += n as u64;
    n as u64
}

unsafe extern "win64" fn file_seek(slot: *mut u64, at: u64) {
    // SAFETY: our handle.
    unsafe { (*(slot.read() as *mut Open)).at = at };
}

unsafe extern "win64" fn file_close(slot: *mut u64) {
    // SAFETY: our handle, which the library is done with.
    drop(unsafe { Box::from_raw(slot.read() as *mut Open) });
}

/// `BINKFRAMEBUFFERS`, with planes of our own behind it.
#[repr(C, align(16))]
pub struct Buffers {
    pub words: [u32; 128],
    planes: Vec<Vec<u8>>,
}

impl Buffers {
    fn put(&mut self, word: usize, value: u64) {
        self.words[word] = value as u32;
        self.words[word + 1] = (value >> 32) as u32;
    }

    /// Plane `i` of buffer `b` as (bytes, width, height); empty if the clip has none.
    pub fn plane(&self, b: u32, i: usize) -> (&[u8], usize, usize) {
        let w = &self.words;
        let at = 6 + 20 * b as usize + 4 * i;
        let address = w[at] as usize | (w[at + 1] as usize) << 32;
        let (width, height) = if i == 0 || i >= 3 { (w[1], w[2]) } else { (w[3], w[4]) };
        match self.planes.iter().find(|p| p.as_ptr() as usize == address) {
            Some(p) if address != 0 => (p, width as usize, height as usize),
            _ => (&[], 0, 0),
        }
    }
}

/// An open film, with the buffers the "title" registered for it.
pub struct Film<'a> {
    bink: &'a Bink,
    pub at: usize,
    pub buffers: Box<Buffers>,
    ours: bool,
}

impl Bink {
    pub fn load(library: &Path, archives: Vec<File>) -> Bink {
        let _ = ARCHIVES.set(archives);
        let name = CString::new(library.to_str().unwrap().replace('/', "\\")).unwrap();
        // SAFETY: the library the user names; what it needs lies beside it.
        let module = unsafe { LoadLibraryExA(name.as_ptr(), std::ptr::null_mut(), 0x8) } as usize;
        assert!(module != 0, "the film library does not load: {}", std::io::Error::last_os_error());
        let mut bink = Bink {
            module,
            library: Library { call, open: 0, close: 0, do_frame: 0, do_async: 0, wait_async: 0 },
        };
        bink.library = Library {
            call,
            open: bink.find("BinkOpenWithOptions"),
            close: bink.find("BinkClose"),
            do_frame: bink.find("BinkDoFrame"),
            do_async: bink.find("BinkDoFrameAsyncMulti"),
            wait_async: bink.find("BinkDoFrameAsyncWait"),
        };
        let files = [file_open as *const () as u64, file_read as *const () as u64, file_seek as *const () as u64, file_close as *const () as u64];
        bink.does("BinkSetOSFileCallbacks", &files);
        for i in 0..4 {
            bink.does("BinkStartAsyncThread", &[i, 0]);
        }
        bink
    }

    fn find(&self, name: &str) -> usize {
        let c = CString::new(name).unwrap();
        // SAFETY: the loaded library.
        let at = unsafe { GetProcAddress(self.module as *mut c_void, c.as_ptr()) } as usize;
        assert!(at != 0, "the library has no {name}");
        at
    }

    pub fn does(&self, name: &str, args: &[u64]) -> u64 {
        // SAFETY: a function of the library with the arguments it takes.
        unsafe { call(self.find(name), args) }
    }

    /// Opens the clip `[from, from + size)` of an archive with the flags the title uses.
    pub fn open(&self, archive: u32, from: u64, size: u64, ours: bool) -> Film<'_> {
        NEXT.set((archive, from, size, ours));
        let options = [0u64; 16];
        // (the title's flags are 0x4448 or, for a clip with a matte, 0x8204440 and the like)
        let args = [c"film".as_ptr() as u64, options.as_ptr() as u64, 0x4448];
        // SAFETY: as the title calls it.
        let at = unsafe {
            match films::installed() {
                Some(f) if ours => f.open(&args),
                _ => call(self.library.open, &args),
            }
        } as usize;
        assert!(at != 0, "the library does not open the clip");
        let mut film = Film {
            bink: self,
            at,
            buffers: Box::new(Buffers { words: [0; 128], planes: Vec::new() }),
            ours,
        };
        film.buffers();
        film
    }
}

impl Film<'_> {
    fn buffers(&mut self) {
        let words = self.buffers.words.as_mut_ptr() as u64;
        self.bink.does("BinkGetFrameBuffersInfo", &[self.at as u64, words]);
        for b in 0..self.buffers.words[0] as usize {
            for i in 0..5 {
                let at = 6 + 20 * b + 4 * i;
                if self.buffers.words[at + 2] == 0 {
                    continue;
                }
                let w = &self.buffers.words;
                let (width, height) = if i == 0 || i >= 3 { (w[1], w[2]) } else { (w[3], w[4]) };
                let plane = vec![0x55u8; (width * height) as usize + 64];
                self.buffers.put(at, plane.as_ptr() as u64);
                self.buffers.words[at + 3] = width;
                self.buffers.planes.push(plane);
            }
        }
    }

    pub fn register(&mut self) {
        let words = self.buffers.words.as_ptr() as u64;
        self.bink.does("BinkRegisterFrameBuffers", &[self.at as u64, words]);
    }

    pub fn word(&self, place: usize) -> u32 {
        // SAFETY: a field of the open handle.
        unsafe { ((self.at + place) as *const u32).read_volatile() }
    }

    pub fn does(&self, name: &str, args: &[u64]) -> u64 {
        let mut all = vec![self.at as u64];
        all.extend(args);
        self.bink.does(name, &all)
    }

    /// The frame as the title has it done: handed to the library's threads, and waited for.
    pub fn frame(&self) {
        let threads = [0u32, 1, 2, 3];
        let start = [self.at as u64, threads.as_ptr() as u64, 4];
        let wait = [self.at as u64, u64::from(u32::MAX)];
        // SAFETY: as the title calls them.
        unsafe {
            match films::installed() {
                Some(f) if self.ours => {
                    f.do_async(&start);
                    f.wait_async(&wait);
                }
                _ => {
                    call(self.bink.library.do_async, &start);
                    call(self.bink.library.wait_async, &wait);
                }
            }
        }
    }

    /// `BinkDoFrame`, which the title uses after a jump.
    pub fn frame_here(&self) -> u64 {
        let args = [self.at as u64];
        // SAFETY: as the title calls it.
        unsafe {
            match films::installed() {
                Some(f) if self.ours => f.do_frame(&args),
                _ => call(self.bink.library.do_frame, &args),
            }
        }
    }

    pub fn next(&self) {
        self.does("BinkNextFrame", &[]);
    }

    /// The title's jump: until the library is there, a frame is done each time.
    pub fn jump(&self, frame: u32) {
        for _ in 0..4 {
            self.does("BinkGoto", &[u64::from(frame), 0]);
            self.frame();
            if self.word(0x10) == frame {
                break;
            }
        }
    }

    /// Everything the title reads of a film that is playing.
    pub fn state(&self) -> [u32; 8] {
        [
            self.word(0x0c),
            self.word(0x10),
            self.buffers.words[5],
            self.word(0x1c),
            self.does("BinkGetKeyFrame", &[u64::from(self.word(0x0c)), 0]) as u32,
            self.does("BinkGetKeyFrame", &[u64::from(self.word(0x0c)), 1]) as u32,
            self.does("BinkGetKeyFrame", &[u64::from(self.word(0x0c)), 2]) as u32,
            self.word(0x11c),
        ]
    }

    /// Size, frames, rate, tracks and the measures of the buffers.
    pub fn shape(&self) -> Vec<u32> {
        let mut s: Vec<u32> = [0, 4, 8, 0x14, 0x18, 0x38].iter().map(|&p| self.word(p)).collect();
        s.extend(&self.buffers.words[..5]);
        for b in 0..self.buffers.words[0] as usize {
            s.extend((0..5).map(|i| self.buffers.words[6 + 20 * b + 4 * i + 2]));
        }
        s
    }
}

impl Drop for Film<'_> {
    fn drop(&mut self) {
        let args = [self.at as u64];
        // SAFETY: the handle, for the last time.
        unsafe {
            match films::installed() {
                Some(f) if self.ours => f.close(&args),
                _ => call(self.bink.library.close, &args),
            }
        };
    }
}
