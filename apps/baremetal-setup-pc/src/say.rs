//! Numbers and times as a person reads them, in the same words as the app's own pages (`ui.js`).

/// 115 GB, 68.1 GB, 4 GB, 640 MB: one figure after the point where it says something.
pub fn gb(bytes: u64) -> String {
    match bytes as f64 / 1e9 {
        gb if gb >= 99.95 => format!("{} GB", thousands(gb.round() as u64)),
        gb if gb >= 0.995 => format!("{gb:.1} GB").replace(".0 GB", " GB"),
        _ if bytes == 0 => "0 MB".to_owned(),
        gb => format!("{:.0} MB", (gb * 1000.0).max(1.0)),
    }
}

/// What a file of the set is, in a player's words. `path` is its key in the list, or its name in the app's folder on
/// the iPhone, where a `+` stands for each folder and the packs' own folder is left out.
pub fn what(path: &str) -> String {
    if path == crate::list::LIST {
        return "List of the set".to_owned();
    }
    let key = path.replace('+', "/");
    let homes = ["bootpack/", "game/", "library-cache/", "translations/"];
    match homes.iter().any(|home| key.starts_with(home)) {
        true => baremetal_setup::words(&key),
        false => baremetal_setup::words(&format!("bootpack/{key}")),
    }
}

/// 71.1 of 115 GB
pub fn gb_of(done: u64, of: u64) -> String {
    let (done, of) = (done as f64 / 1e9, of as f64 / 1e9);
    match of {
        of if of >= 99.95 => format!("{done:.1} of {of:.0} GB"),
        of if of >= 0.995 => format!("{done:.1} of {of:.1} GB"),
        of => format!("{:.0} of {:.0} MB", done * 1000.0, (of * 1000.0).max(1.0)),
    }
}

/// 420 MB/s
pub fn speed(bytes: u64) -> String {
    match bytes as f64 / 1e6 {
        mb if mb >= 999.5 => format!("{:.1} GB/s", mb / 1000.0),
        mb => format!("{:.0} MB/s", mb.max(1.0)),
    }
}

/// `about 40 minutes`, `about 1 hour 10 minutes`
pub fn time(seconds: u64) -> String {
    if seconds < 50 {
        return "less than a minute".to_owned();
    }
    let minutes = (seconds + 30) / 60;
    if minutes < 60 {
        return format!("about {}", count(minutes, "minute", "minutes"));
    }
    let fives = (minutes + 2) / 5 * 5;
    let hours = count(fives / 60, "hour", "hours");
    match fives % 60 {
        0 => format!("about {hours}"),
        rest => format!("about {hours} {rest} minutes"),
    }
}

/// 1 film, 791 films, 62,059 programs
pub fn count(n: u64, one: &str, many: &str) -> String {
    format!("{} {}", thousands(n), if n == 1 { one } else { many })
}

fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// `23 December, 16:05` of `2026-12-23T16:05+01:00`; nothing if it is something else.
pub fn day(made: &str) -> Option<String> {
    const MONTHS: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    let number = |at: std::ops::Range<usize>| made.get(at)?.parse::<usize>().ok();
    let (month, day) = (number(5..7)?, number(8..10)?);
    let month = MONTHS.get(month.checked_sub(1)?)?;
    let clock = made.get(11..16).filter(|c| c.as_bytes()[2] == b':')?;
    Some(format!("{day} {month}, {clock}"))
}

/// `a`, `a and b`, `a, b and c`, `a, b, c and 4 more`
pub fn list(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [first @ .., last] if names.len() <= 4 => format!("{} and {last}", first.join(", ")),
        _ => format!("{} and {} more", names[..3].join(", "), names.len() - 3),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_read_as_in_the_app() {
        assert_eq!(gb(115_020_000_000), "115 GB");
        assert_eq!(gb(68_140_000_000), "68.1 GB");
        assert_eq!(gb(4_000_000_000), "4 GB");
        assert_eq!(gb(640_200_000), "640 MB");
        assert_eq!(gb(12), "1 MB");
        assert_eq!(gb_of(71_100_000_000, 115_020_000_000), "71.1 of 115 GB");
        assert_eq!(gb_of(500_000_000, 2_540_000_000), "0.5 of 2.5 GB");
        assert_eq!(gb_of(1 << 20, 30 << 20), "1 of 31 MB");
        assert_eq!(
            (speed(420_400_000), speed(1_240_000_000)),
            ("420 MB/s".into(), "1.2 GB/s".into())
        );
        assert_eq!(count(62_059, "program", "programs"), "62,059 programs");
        assert_eq!(count(1, "film", "films"), "1 film");
        assert_eq!(count(1_000_000, "x", "x"), "1,000,000 x");
    }

    #[test]
    fn a_file_on_the_iphone_is_named_by_what_it_is() {
        for (path, what_it_is) in [
            ("levels.rpf.gpk", "Streets, buildings and land"),
            ("bootpack/levels.rpf.gpk", "Streets, buildings and land"),
            ("data+ttdb+peds+a.rpf.gpk", "People and clothes"),
            ("game+Any.exe", "Game program"),
            ("translations+a.bin", "Prepared graphics"),
            (crate::list::LIST, "List of the set"),
        ] {
            assert_eq!(what(path), what_it_is);
        }
    }

    #[test]
    fn times_are_rounded_to_what_can_be_known() {
        assert_eq!(time(12), "less than a minute");
        assert_eq!(time(61), "about 1 minute");
        assert_eq!(time(59 * 60), "about 59 minutes");
        assert_eq!(time(71 * 60), "about 1 hour 10 minutes");
        assert_eq!(time(119 * 60), "about 2 hours");
        assert_eq!(
            day("2026-12-23T16:05+01:00").as_deref(),
            Some("23 December, 16:05")
        );
        assert_eq!(day("yesterday"), None);
        assert_eq!(day("2026-13-23T16:05"), None);
    }

    #[test]
    fn a_long_list_is_cut() {
        let names = |n: usize| (0..n).map(|i| format!("{i}")).collect::<Vec<_>>();
        assert_eq!(list(&names(1)), "0");
        assert_eq!(list(&names(2)), "0 and 1");
        assert_eq!(list(&names(4)), "0, 1, 2 and 3");
        assert_eq!(list(&names(9)), "0, 1, 2 and 6 more");
    }
}
