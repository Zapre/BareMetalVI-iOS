//! The list of a set (`set.json`): its text, letter for letter in the form of `tools/ios/make_set.py`. The app
//! reads it with `baremetal_setup::Set`, and so does this program.

use std::path::Path;

use baremetal_json::Json;
use baremetal_setup::{Home, Set, SetFile, hex};

use crate::sha::{Digest, sha256};

pub use baremetal_setup::LIST;

/// Where the app keeps the list of the set it uses, in its `Documents`.
pub const LIST_TAKEN: &str = "bootpack/set.json";
/// The name of the set, and of the folder it is made in.
pub const NAME: &str = "BareMetal VI game set";
/// How much of a file's beginning and end the app looks at when it starts.
pub const END: usize = 4096;

/// What the list says of a file, without the words for the player.
pub fn row(file: &SetFile) -> String {
    let mut out = format!(
        "\"path\": {}, \"bytes\": {}",
        quoted(&file.path),
        file.bytes
    );
    if file.home != Home::Bootpack {
        out += &format!(", \"in\": \"{}\"", file.home.folder());
    }
    out += &format!(", \"sha256\": \"{}\"", hex(&file.sha256));
    if let Some(ends) = &file.ends {
        out += &format!(", \"ends\": \"{}\"", hex(ends));
    }
    if file.parts.len() > 1 {
        let parts: Vec<String> = file
            .parts
            .iter()
            .map(|p| format!("\"{}\"", hex(p)))
            .collect();
        out += &format!(
            ", \"parts\": {{\"mib\": {}, \"sha256\": [{}]}}",
            file.part >> 20,
            parts.join(", ")
        );
    }
    format!("{{{out}}}")
}

/// Reads one row back.
pub fn read_row(row: &Json) -> Option<SetFile> {
    let bytes = row.get("bytes")?.as_u64()?;
    let text = format!("{{\"version\": 1, \"bytes\": {bytes}, \"files\": [{row}]}}");
    Set::read(&text).ok()?.files.pop()
}

/// The whole list, a line for each file.
pub fn text(files: &[SetFile], name: &str, made: &str) -> String {
    let bytes: u64 = files.iter().map(|f| f.bytes).sum();
    let rows: Vec<String> = files
        .iter()
        .map(|file| {
            let row = row(file);
            let what = quoted(&file.what);
            format!("{}, \"what\": {what}}}", &row[..row.len() - 1])
        })
        .collect();
    format!(
        "{{\"version\": 1, \"name\": {}, \"made\": {}, \"bytes\": {bytes}, \"sum\": \"{}\", \"files\": [\n{}\n]}}\n",
        quoted(name),
        quoted(made),
        hex(&sum(files)),
        rows.join(",\n")
    )
}

/// The list's own sum: a line for each file, in the order of the list.
fn sum(files: &[SetFile]) -> Digest {
    let mut lines = String::new();
    for file in files {
        let parts: Vec<String> = match file.parts.len() {
            0 | 1 => Vec::new(),
            _ => file.parts.iter().map(|p| hex(p)).collect(),
        };
        let mib = if parts.is_empty() { 0 } else { file.part >> 20 };
        lines += &format!(
            "{} {} {} {mib} {}\n",
            file.key(),
            file.bytes,
            hex(&file.sha256),
            parts.join(",")
        );
    }
    sha256(lines.as_bytes())
}

/// The set whose list is `folder`/set.json; `None`: there is none, or it is damaged.
pub fn read(folder: &Path) -> Option<(Set, String)> {
    let text = crate::files::read_text(&folder.join(LIST)).ok()?;
    let set = Set::read(&text).ok()?;
    Some((set, text))
}

fn quoted(text: &str) -> String {
    Json::from(text).to_string()
}

/// `2026-12-23T16:05+01:00`, from seconds since 1970 and how far the clock on the wall is ahead of them.
pub fn when(seconds: i64, ahead: i64) -> String {
    let local = seconds + ahead;
    let (days, rest) = (local.div_euclid(86_400), local.rem_euclid(86_400));
    let (year, month, day) = date(days);
    let sign = if ahead < 0 { '-' } else { '+' };
    let ahead = ahead.abs() / 60;
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}{sign}{:02}:{:02}",
        rest / 3600,
        rest / 60 % 60,
        ahead / 60,
        ahead % 60
    )
}

/// Year, month and day of a day counted from 1 January 1970.
pub fn date(days: i64) -> (i64, i64, i64) {
    // Counted from 1 March of the year 0, so that the leap day is the last of its year. 146,097 days are 400 years.
    let days = days + 719_468;
    let era = days.div_euclid(146_097);
    let day = days.rem_euclid(146_097);
    let year = (day - day / 1460 + day / 36_524 - day / 146_096) / 365;
    let day = day - (365 * year + year / 4 - year / 100);
    let month = (5 * day + 2) / 153;
    let first = (153 * month + 2) / 5;
    let (month_now, over) = if month < 10 {
        (month + 3, 0)
    } else {
        (month - 9, 1)
    };
    (year + era * 400 + over, month_now, day - first + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(home: Home, path: &str, parts: usize) -> SetFile {
        let part = 1u64 << 20;
        let digests: Vec<Digest> = (0..parts).map(|i| sha256(&[i as u8])).collect();
        let bytes = if parts > 1 {
            part * parts as u64 - 5
        } else {
            77
        };
        SetFile {
            home,
            path: path.to_owned(),
            bytes,
            what: baremetal_setup::words(&format!("{}/{path}", home.folder())),
            sha256: if parts > 1 {
                sha256(b"all")
            } else {
                digests[0]
            },
            part: if parts > 1 { part } else { bytes },
            parts: digests,
            ends: Some(sha256(b"ends")),
        }
    }

    #[test]
    fn what_is_written_is_what_the_app_reads() {
        let files = [
            file(Home::Bootpack, "levels.rpf.gpk", 3),
            file(Home::Game, "a 'name' é.dll", 1),
            file(Home::Bootpack, "levels.rpf.gpk.done", 1),
        ];
        let set = Set::read(&text(&files, NAME, "2026-12-23T16:05+01:00")).unwrap();
        assert_eq!(set.files, files);
        assert_eq!(set.name, NAME);
        assert_eq!(set.made, "2026-12-23T16:05+01:00");
        for file in &files {
            let json = Json::parse(&row(file)).unwrap();
            assert_eq!(read_row(&json).as_ref(), Some(file));
        }
    }

    #[test]
    fn a_changed_letter_is_noticed() {
        let files = [file(Home::Bootpack, "levels.rpf.gpk", 3)];
        let good = text(&files, NAME, "");
        let digest = hex(&files[0].parts[1]);
        assert!(Set::read(&good.replace(&digest, &hex(&sha256(b"other")))).is_err());
    }

    #[test]
    fn days_are_the_calendar() {
        for (days, want) in [
            (0, (1970, 1, 1)),
            (59, (1970, 3, 1)),
            (789, (1972, 2, 29)),
            (11_016, (2000, 2, 29)),
            (20_810, (2026, 12, 23)),
            (20_819, (2027, 1, 1)),
            (-1, (1969, 12, 31)),
        ] {
            assert_eq!(date(days), want, "{days}");
        }
        assert_eq!(when(1_798_038_300, 3600), "2026-12-23T16:05+01:00");
        assert_eq!(when(1_798_038_300, -12_600), "2026-12-23T11:35-03:30");
    }
}
