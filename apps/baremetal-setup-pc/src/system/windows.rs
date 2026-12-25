use std::ffi::{OsStr, c_void};
use std::fs::OpenOptions;
use std::os::windows::ffi::OsStrExt as _;
use std::os::windows::fs::OpenOptionsExt as _;
use std::os::windows::io::AsRawHandle as _;
use std::os::windows::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{ERROR_SUCCESS, FILETIME, HWND};
use windows_sys::Win32::Security::Cryptography::{
    BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom,
};
use windows_sys::Win32::Storage::FileSystem::{
    BusTypeMmc, BusTypeSd, BusTypeUsb, FileTimeToLocalFileTime, GetDiskFreeSpaceExW, GetDriveTypeW,
    GetLogicalDrives, GetVolumeInformationW,
};
use windows_sys::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
use windows_sys::Win32::System::Diagnostics::Debug::{SEM_FAILCRITICALERRORS, SetThreadErrorMode};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::{
    DEVICE_SEEK_PENALTY_DESCRIPTOR, IOCTL_STORAGE_QUERY_PROPERTY, PropertyStandardQuery,
    STORAGE_DEVICE_DESCRIPTOR, STORAGE_PROPERTY_QUERY, StorageDeviceProperty,
    StorageDeviceSeekPenaltyProperty,
};
use windows_sys::Win32::System::Power::{
    ES_CONTINUOUS, ES_SYSTEM_REQUIRED, SetThreadExecutionState,
};
use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
use windows_sys::Win32::System::Threading::{
    BELOW_NORMAL_PRIORITY_CLASS, GetCurrentProcess, NORMAL_PRIORITY_CLASS, SetPriorityClass,
};
use windows_sys::Win32::System::WindowsProgramming::{DRIVE_FIXED, DRIVE_REMOTE, DRIVE_REMOVABLE};
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    FindWindowW, IsIconic, MB_ICONWARNING, MB_OK, MB_SETFOREGROUND, MessageBoxW, PostMessageW,
    SW_RESTORE, SW_SHOWNORMAL, SetForegroundWindow, ShowWindow, WM_CLOSE,
};

use super::{Drive, Far, Plugged};

/// Text as Windows takes it.
fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain([0]).collect()
}

/// Text as Windows gave it.
fn narrow(text: &[u16]) -> String {
    let end = text.iter().position(|c| *c == 0).unwrap_or(text.len());
    String::from_utf16_lossy(&text[..end])
}

/// Everything else on this computer comes first.
pub fn polite() {
    // SAFETY: a call without pointers, for this process.
    unsafe { SetPriorityClass(GetCurrentProcess(), BELOW_NORMAL_PRIORITY_CLASS) };
}

/// As long as this lives the computer does not go to sleep by itself. Its screen may.
pub struct Awake {
    /// The system remembers it for the thread that asked, so this must not go to another one.
    _here: std::marker::PhantomData<*const ()>,
}

impl Awake {
    pub fn new() -> Awake {
        // SAFETY: a call without pointers.
        unsafe { SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED) };
        Awake {
            _here: std::marker::PhantomData,
        }
    }
}

impl Drop for Awake {
    fn drop(&mut self) {
        // SAFETY: as above.
        unsafe { SetThreadExecutionState(ES_CONTINUOUS) };
    }
}

/// 16 bytes nobody can guess.
pub fn random() -> [u8; 16] {
    let mut out = [0; 16];
    // SAFETY: the buffer has the length that is given with it.
    let status = unsafe {
        BCryptGenRandom(
            null_mut(),
            out.as_mut_ptr(),
            out.len() as u32,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    assert!(status >= 0, "Windows gives no random numbers");
    out
}

/// How many seconds the clock on the wall is ahead of `seconds` since 1970.
pub fn clock_is_ahead_by(seconds: i64) -> i64 {
    const SINCE_1601: i64 = 11_644_473_600;
    let ticks = (seconds + SINCE_1601) * 10_000_000;
    let time = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    let mut local = FILETIME::default();
    // SAFETY: both are ours and live through the call.
    if unsafe { FileTimeToLocalFileTime(&raw const time, &raw mut local) } == 0 {
        return 0;
    }
    let there = (i64::from(local.dwHighDateTime) << 32) | i64::from(local.dwLowDateTime);
    (there - ticks) / 10_000_000
}

/// Started from a console, the program writes into it.
pub fn console() {
    // SAFETY: a call without pointers. Without a console to take it does nothing.
    unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
}

/// Starts a program that is not to wait behind everything else, as this one does.
pub fn start(command: &mut Command) -> bool {
    command
        .creation_flags(NORMAL_PRIORITY_CLASS)
        .spawn()
        .is_ok()
}

/// A message where there is no page to show it on.
pub fn message(title: &str, text: &str) {
    let (title, text) = (wide(title), wide(text));
    let kind = MB_OK | MB_ICONWARNING | MB_SETFOREGROUND;
    // SAFETY: both texts end with a zero and live through the call.
    unsafe { MessageBoxW(null_mut(), text.as_ptr(), title.as_ptr(), kind) };
}

/// The window [`super::show`] opened, by its title. A browser's usual window has the browser's name after the title
/// of the page, so it is never this one.
fn window(title: &str) -> Option<HWND> {
    // The windows of Edge and Chrome are called so. A folder with the same title is not meant.
    let (class, title) = (wide("Chrome_WidgetWin_1"), wide(title));
    // SAFETY: both texts end with a zero and live through the call.
    let window = unsafe { FindWindowW(class.as_ptr(), title.as_ptr()) };
    (!window.is_null()).then_some(window)
}

/// Asks the window of the program to close, as a click on its cross does.
pub fn close_window(title: &str) {
    if let Some(window) = window(title) {
        // SAFETY: no pointers; a window that is gone by then makes the call do nothing.
        unsafe { PostMessageW(window, WM_CLOSE, 0, 0) };
    }
}

/// Brings the window of the program to the front.
pub fn bring_forward(title: &str) -> bool {
    let Some(window) = window(title) else {
        return false;
    };
    // SAFETY: no pointers; a window that is gone by then makes the calls do nothing.
    unsafe {
        if IsIconic(window) != 0 {
            ShowWindow(window, SW_RESTORE);
        }
        SetForegroundWindow(window) != 0
    }
}

/// Hands an address or a folder to the program that is there for it.
pub fn open(what: &str) -> bool {
    let (verb, what) = (wide("open"), wide(what));
    // SAFETY: both texts end with a zero and live through the call.
    let answer = unsafe {
        ShellExecuteW(
            null_mut(),
            verb.as_ptr(),
            what.as_ptr(),
            null(),
            null(),
            SW_SHOWNORMAL,
        )
    };
    // Anything above 32 means that it worked.
    answer as usize > 32
}

/// Where a program is installed, by its file's name.
pub fn setting_of_app(name: &str) -> Option<String> {
    let key = format!("SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\App Paths\\{name}");
    let key = wide(key);
    let mut text = [0u16; 1024];
    let mut bytes = size_of_val(&text) as u32;
    // SAFETY: the buffer has the length that is given with it; the key ends with a zero.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            null(),
            RRF_RT_REG_SZ,
            null_mut(),
            text.as_mut_ptr().cast(),
            &raw mut bytes,
        )
    };
    let path = narrow(&text);
    (status == ERROR_SUCCESS && !path.is_empty()).then(|| path.trim_matches('"').to_owned())
}

/// What is free at `path`, for this person.
pub fn free(path: &Path) -> Option<u64> {
    // The folder may not be there yet: then the one it will be in.
    let there = path.ancestors().find(|p| p.is_dir())?;
    room(there).map(|(free, _)| free)
}

fn room(folder: &Path) -> Option<(u64, u64)> {
    let folder = wide(folder);
    let (mut free, mut total) = (0, 0);
    // SAFETY: the path ends with a zero; the numbers are ours and live through the call.
    let good =
        unsafe { GetDiskFreeSpaceExW(folder.as_ptr(), &raw mut free, &raw mut total, null_mut()) };
    (good != 0).then_some((free, total))
}

/// The drives with something in them.
pub fn drives() -> Vec<Drive> {
    // An empty card reader is no reason for a message on the screen.
    // SAFETY: a call for this thread; what was set before is not needed.
    unsafe { SetThreadErrorMode(SEM_FAILCRITICALERRORS, null_mut()) };
    // SAFETY: a call without pointers.
    let there = unsafe { GetLogicalDrives() };
    (0..26u8)
        .filter(|i| there & (1 << i) != 0)
        .filter_map(|i| {
            let letter = char::from(b'A' + i);
            let name = wide(root(letter));
            // This is known without a look at the drive itself.
            // SAFETY: the text ends with a zero.
            match unsafe { GetDriveTypeW(name.as_ptr()) } {
                DRIVE_REMOTE => FAR.drive(letter, move || drive(letter, DRIVE_REMOTE)),
                kind @ (DRIVE_FIXED | DRIVE_REMOVABLE) => drive(letter, kind),
                _ => None,
            }
        })
        .collect()
}

static FAR: Far = Far::new();

fn root(letter: char) -> PathBuf {
    PathBuf::from(format!("{letter}:\\"))
}

fn drive(letter: char, kind: u32) -> Option<Drive> {
    let root = root(letter);
    let name = wide(&root);
    let (free, total) = room(&root)?;
    let (mut label, mut format) = ([0u16; 261], [0u16; 261]);
    // SAFETY: both buffers have the length that is given with them; what is not wanted is null.
    let good = unsafe {
        GetVolumeInformationW(
            name.as_ptr(),
            label.as_mut_ptr(),
            label.len() as u32,
            null_mut(),
            null_mut(),
            null_mut(),
            format.as_mut_ptr(),
            format.len() as u32,
        )
    };
    let format = narrow(&format);
    if good == 0 || total == 0 {
        return None;
    }
    let (usb, turns) = match kind {
        DRIVE_REMOTE => (false, false),
        _ => about(letter),
    };
    Some(Drive {
        root,
        label: narrow(&label),
        format,
        total,
        free,
        plugged: match kind {
            DRIVE_REMOTE => Plugged::Network,
            _ if usb || kind == DRIVE_REMOVABLE => Plugged::Usb,
            _ => Plugged::Inside,
        },
        turns,
    })
}

/// Whether the drive is on a USB port or a card, and whether it has a head that moves.
fn about(letter: char) -> (bool, bool) {
    // No access asked for, so no rights needed: only questions.
    let device = OpenOptions::new()
        .access_mode(0)
        .share_mode(7)
        .open(format!("\\\\.\\{letter}:"));
    let Ok(device) = device else {
        return (false, false);
    };
    let ask = |property, answer: *mut c_void, size: usize| {
        let query = STORAGE_PROPERTY_QUERY {
            PropertyId: property,
            QueryType: PropertyStandardQuery,
            AdditionalParameters: [0],
        };
        let mut got = 0;
        // SAFETY: `answer` points to `size` bytes of our own; the rest is ours and lives through the call.
        let good = unsafe {
            DeviceIoControl(
                device.as_raw_handle(),
                IOCTL_STORAGE_QUERY_PROPERTY,
                (&raw const query).cast(),
                size_of_val(&query) as u32,
                answer,
                size as u32,
                &raw mut got,
                null_mut(),
            )
        };
        good != 0 && got as usize >= size.min(12)
    };
    let mut told = [0u64; 128];
    let bus = ask(
        StorageDeviceProperty,
        told.as_mut_ptr().cast(),
        size_of_val(&told),
    )
    .then(|| {
        // SAFETY: the buffer is larger than the structure, begins at a multiple of 8, and any bytes will do.
        unsafe { (*told.as_ptr().cast::<STORAGE_DEVICE_DESCRIPTOR>()).BusType }
    });
    let mut penalty = [0u32; 3];
    debug_assert_eq!(
        size_of::<DEVICE_SEEK_PENALTY_DESCRIPTOR>(),
        size_of_val(&penalty)
    );
    let turns = ask(
        StorageDeviceSeekPenaltyProperty,
        penalty.as_mut_ptr().cast(),
        size_of_val(&penalty),
    ) && penalty[2] & 0xFF != 0;
    let usb = bus.is_some_and(|b| b == BusTypeUsb || b == BusTypeSd || b == BusTypeMmc);
    (usb, turns)
}
