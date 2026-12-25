//! What the program carries besides its code: the pictures behind its pages, if somebody has some, and what Windows
//! shows of a program: its icon, its name and version, and that it needs no special rights.

use std::fmt::Write as _;
use std::path::PathBuf;
use std::{env, fs};

/// The pictures the pages ask for (web/setup.js). They are not in the repository; `tools/pc/pack_setup.py` names the
/// folder. Without them the pages show two large letters instead.
const PICTURES: [&str; 8] = [
    "files-back.webp",
    "files-person.webp",
    "story-back.webp",
    "story-person.webp",
    "support-back.webp",
    "support-person.webp",
    "tour-1-back.webp",
    "tour-1-person.webp",
];

fn main() {
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("cargo names it"));
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=SETUP_PICTURES");
    println!("cargo:rerun-if-env-changed=SETUP_ICON");
    let folder = env::var_os("SETUP_PICTURES").map(PathBuf::from);
    // An .ico with all sizes for the file, and beside it the same picture as .png for the window.
    let ico = env::var_os("SETUP_ICON").map(PathBuf::from);
    let mut all = PICTURES
        .iter()
        .filter_map(|name| Some((*name, folder.as_ref()?.join(name))))
        .collect::<Vec<_>>();
    all.extend(
        ico.as_ref()
            .map(|ico| ("icon.png", ico.with_extension("png"))),
    );
    fs::write(out.join("pictures.rs"), pictures(&all)).expect("OUT_DIR can be written");

    let target = |name: &str| env::var(name).unwrap_or_default();
    if target("CARGO_CFG_TARGET_OS") == "windows" && target("CARGO_CFG_TARGET_ENV") == "msvc" {
        let file = out.join("setup.res");
        let icons = ico.map_or_else(drawn, |ico| {
            println!("cargo:rerun-if-changed={}", ico.display());
            read_ico(&fs::read(ico).expect("SETUP_ICON is a file"))
        });
        fs::write(&file, resources(&icons)).expect("OUT_DIR can be written");
        println!("cargo:rustc-link-arg-bins={}", file.display());
    }
}

fn pictures(all: &[(&str, PathBuf)]) -> String {
    let mut text = "const PICTURES: &[(&str, &[u8])] = &[\n".to_owned();
    for (name, path) in all.iter().filter(|(_, path)| path.is_file()) {
        println!("cargo:rerun-if-changed={}", path.display());
        _ = writeln!(
            text,
            "    ({name:?}, include_bytes!({:?})),",
            path.display().to_string()
        );
    }
    text + "];\n"
}

// ---- the resources of a Windows program, in the form the linker takes (.res)

const ICON: u16 = 3;
const GROUP_ICON: u16 = 14;
const VERSION: u16 = 16;
const MANIFEST: u16 = 24;
/// English (United Kingdom).
const LANGUAGE: u16 = 0x0809;

/// One size of the icon: what an .ico says of it in its first eight bytes (width, height, colours), and the image.
type Icon = ([u8; 8], Vec<u8>);

/// Our own drawing, where nobody named another one.
fn drawn() -> Vec<Icon> {
    let sizes = [16, 20, 24, 32, 40, 48, 64, 256];
    // 256 is written as 0.
    sizes
        .map(|size| ([size as u8, size as u8, 0, 0, 1, 0, 8, 0], icon(size)))
        .into()
}

/// The images of an .ico.
fn read_ico(data: &[u8]) -> Vec<Icon> {
    let number =
        |at: usize| u32::from_le_bytes(data[at..at + 4].try_into().expect("four")) as usize;
    assert_eq!(data[..4], [0, 0, 1, 0], "SETUP_ICON is an .ico");
    let count = usize::from(u16::from_le_bytes([data[4], data[5]]));
    (0..count)
        .map(|i| {
            let at = 6 + 16 * i;
            let (length, from) = (number(at + 8), number(at + 12));
            let head = data[at..at + 8].try_into().expect("eight");
            (head, data[from..from + length].to_vec())
        })
        .collect()
}

fn resources(icons: &[Icon]) -> Vec<u8> {
    // Every such file begins with an empty entry.
    let mut out = entry(0, 0, 0, &[]);
    let mut group = Vec::new();
    for word in [0u16, 1, icons.len() as u16] {
        group.extend(word.to_le_bytes());
    }
    for (i, (head, image)) in (1u16..).zip(icons) {
        out.extend(entry(ICON, i, LANGUAGE, image));
        group.extend(head);
        group.extend((image.len() as u32).to_le_bytes());
        group.extend(i.to_le_bytes());
    }
    out.extend(entry(GROUP_ICON, 1, LANGUAGE, &group));
    out.extend(entry(VERSION, 1, LANGUAGE, &version()));
    out.extend(entry(MANIFEST, 1, LANGUAGE, manifest().as_bytes()));
    out
}

fn entry(kind: u16, name: u16, language: u16, data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend((data.len() as u32).to_le_bytes());
    out.extend(32u32.to_le_bytes());
    for word in [0xFFFF, kind, 0xFFFF, name] {
        out.extend(word.to_le_bytes());
    }
    out.extend(0u32.to_le_bytes());
    out.extend(0x1030u16.to_le_bytes());
    out.extend(language.to_le_bytes());
    out.extend([0; 8]);
    out.extend(data);
    out.resize(out.len().next_multiple_of(4), 0);
    out
}

fn manifest() -> &'static str {
    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security><requestedPrivileges><requestedExecutionLevel level="asInvoker" uiAccess="false"/></requestedPrivileges></security>
  </trustInfo>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application><supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"/></application>
  </compatibility>
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings><longPathAware xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">true</longPathAware></windowsSettings>
  </application>
</assembly>
"#
}

/// What the properties of the file show.
fn version() -> Vec<u8> {
    let text = env::var("CARGO_PKG_VERSION").unwrap_or_default();
    let mut numbers = text.split('.').map(|n| n.parse::<u16>().unwrap_or(0));
    let numbers: [u16; 4] = std::array::from_fn(|_| numbers.next().unwrap_or(0));
    let mut fixed = Vec::new();
    let high = (u32::from(numbers[0]) << 16) | u32::from(numbers[1]);
    let low = (u32::from(numbers[2]) << 16) | u32::from(numbers[3]);
    for word in [
        0xFEEF_04BD,
        0x1_0000,
        high,
        low,
        high,
        low,
        0x3F,
        0,
        0x4_0004,
        1,
        0,
        0,
        0,
    ] {
        fixed.extend(word.to_le_bytes());
    }
    let wide = |text: &str| -> Vec<u8> {
        text.encode_utf16()
            .chain([0])
            .flat_map(u16::to_le_bytes)
            .collect()
    };
    // A block: its length, the length of its value, whether that is text, its name, its value, more blocks.
    let block = |name: &str, value: &[u8], text: bool, inner: &[Vec<u8>]| -> Vec<u8> {
        let mut out = vec![0; 2];
        let length = if text { value.len() / 2 } else { value.len() };
        out.extend((length as u16).to_le_bytes());
        out.extend(u16::from(text).to_le_bytes());
        out.extend(wide(name));
        out.resize(out.len().next_multiple_of(4), 0);
        out.extend(value);
        for block in inner {
            out.resize(out.len().next_multiple_of(4), 0);
            out.extend(block);
        }
        let length = (out.len() as u16).to_le_bytes();
        out[..2].copy_from_slice(&length);
        out
    };
    let strings = [
        ("CompanyName", "BareMetal VI"),
        ("FileDescription", "BareMetal VI Setup"),
        ("FileVersion", &text),
        ("InternalName", "baremetal-setup-pc"),
        ("OriginalFilename", "BareMetal VI Setup.exe"),
        ("ProductName", "BareMetal VI Setup"),
        ("ProductVersion", &text),
    ];
    let strings = strings.map(|(name, value)| block(name, &wide(value), true, &[]));
    let table = block("080904b0", &[], true, &strings);
    let translation = [LANGUAGE.to_le_bytes(), 1200u16.to_le_bytes()].concat();
    let table = [
        block("StringFileInfo", &[], true, &[table]),
        block(
            "VarFileInfo",
            &[],
            true,
            &[block("Translation", &translation, false, &[])],
        ),
    ];
    block("VS_VERSION_INFO", &fixed, false, &table)
}

// ---- the icon if nobody names one, drawn anew in every size: VI on the dark side of a slanted cut (the same as
// web/icon.svg)

type Shape = &'static [(f32, f32)];

const V: Shape = &[
    (2.56, 7.04),
    (5.46, 7.04),
    (7.12, 20.74),
    (8.78, 7.04),
    (11.68, 7.04),
    (9.04, 24.9),
    (5.2, 24.9),
];
const I: Shape = &[(13.28, 7.04), (16.0, 7.04), (16.0, 24.9), (13.28, 24.9)];
const BRIGHT: Shape = &[(22.0, 0.0), (32.0, 0.0), (32.0, 32.0), (16.24, 32.0)];
/// For the smallest sizes: larger letters, a narrower bright side.
const SMALL_V: Shape = &[
    (1.0, 4.0),
    (5.4, 4.0),
    (7.5, 20.0),
    (9.6, 4.0),
    (14.0, 4.0),
    (10.0, 28.0),
    (5.0, 28.0),
];
const SMALL_I: Shape = &[(16.0, 4.0), (20.0, 4.0), (20.0, 28.0), (16.0, 28.0)];
const SMALL_BRIGHT: Shape = &[(28.0, 0.0), (32.0, 0.0), (32.0, 32.0), (22.24, 32.0)];

const GROUND: [f32; 3] = [12.0, 10.0, 17.0];
const LETTERS: [f32; 3] = [243.0, 238.0, 230.0];
const ACCENT: [f32; 3] = [255.0, 122.0, 77.0];
/// Steps between two colours, along the edges of the shapes.
const STEPS: usize = 64;

fn is_in(shape: Shape, x: f32, y: f32) -> bool {
    let mut inside = false;
    let mut last = shape[shape.len() - 1];
    for &(px, py) in shape {
        if (py > y) != (last.1 > y) && x < (last.0 - px) * (y - py) / (last.1 - py) + px {
            inside = !inside;
        }
        last = (px, py);
    }
    inside
}

/// An image with a table of colours, as icons have them: lines from the lowest to the highest, then a mask.
fn icon(size: usize) -> Vec<u8> {
    let (v, i, bright) = match size {
        ..=24 => (SMALL_V, SMALL_I, SMALL_BRIGHT),
        _ => (V, I, BRIGHT),
    };
    let mut out = Vec::new();
    for word in [
        40,
        size as u32,
        2 * size as u32,
        1 | (8 << 16),
        0,
        0,
        0,
        0,
        0,
        0,
    ] {
        out.extend(word.to_le_bytes());
    }
    let mix = |to: [f32; 3], step: usize| {
        let part = step as f32 / (STEPS - 1) as f32;
        let one = |c: usize| (GROUND[c] + (to[c] - GROUND[c]) * part).round() as u8;
        [one(2), one(1), one(0), 0]
    };
    for color in [LETTERS, ACCENT] {
        out.extend((0..STEPS).flat_map(|step| mix(color, step)));
    }
    out.resize(40 + 4 * 256, 0);
    const FINE: usize = 8;
    let place = |at: usize| (at as f32 + 0.5) / (size * FINE) as f32 * 32.0;
    for y in (0..size).rev() {
        for x in 0..size {
            let count = |shapes: &[Shape]| {
                let all = (0..FINE * FINE).filter(|n| {
                    let (x, y) = (place(x * FINE + n % FINE), place(y * FINE + n / FINE));
                    shapes.iter().any(|s| is_in(s, x, y))
                });
                all.count() * (STEPS - 1) / (FINE * FINE)
            };
            let (letters, accent) = (count(&[v, i]), count(&[bright]));
            out.push(if accent > letters {
                STEPS + accent
            } else {
                letters
            } as u8);
        }
        out.resize(out.len().next_multiple_of(4), 0);
    }
    // Nothing of it can be seen through.
    out.resize(out.len() + size * size.div_ceil(32) * 4, 0);
    out
}
