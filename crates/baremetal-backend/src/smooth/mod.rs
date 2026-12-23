//! Pictures between the title's own frames (`BAREMETAL_SMOOTH`): the parts that need no GPU.

pub mod board;
pub mod judge;
pub mod pace;
pub mod view;
pub mod warp;

/// What `BAREMETAL_SMOOTH` asks for: `<pictures a second>[:<steps behind>]`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Settings {
    pub per_second: f64,
    /// How many of the title's steps the moment shown is behind a picture when that comes
    /// ([`pace::Timeline::new`]).
    pub behind: f64,
}

/// The title's camera follows its player from about this far (metres), until its pictures tell
/// ([`judge::Fit::follow`]). A guess of ours: it only matters for what goes along with a camera while
/// its turn changes.
pub const FOLLOW: f32 = 4.0;

impl Settings {
    /// `Ok(None)`: not asked for.
    pub fn parse(text: &str) -> Result<Option<Settings>, String> {
        let text = text.trim();
        if matches!(text, "" | "0" | "off") {
            return Ok(None);
        }
        let mut parts = text.splitn(2, ':');
        let number = |part: Option<&str>, or: f64, from: f64, to: f64| match part.map(str::parse) {
            None => Ok(or),
            Some(Ok(v)) if (from..=to).contains(&v) => Ok(v),
            Some(_) => Err(format!("BAREMETAL_SMOOTH={text}: want <10-120>[:<0-1>]")),
        };
        Ok(Some(Settings {
            per_second: number(parts.next(), 30.0, 10.0, 120.0)?,
            behind: number(parts.next(), 1.0, 0.0, 1.0)?,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::Settings;

    #[test]
    fn the_switch_names_a_rate_and_how_far_behind() {
        let some = |per_second, behind| Ok(Some(Settings { per_second, behind }));
        // Alone, a rate shows moments between two pictures only.
        assert_eq!(Settings::parse("30"), some(30.0, 1.0));
        assert_eq!(Settings::parse(" 60:0.25 "), some(60.0, 0.25));
        assert_eq!(Settings::parse("30:0.5"), some(30.0, 0.5));
        for off in ["", "0", "off"] {
            assert_eq!(Settings::parse(off), Ok(None));
        }
        for bad in ["yes", "5", "30:2", "30:", "NaN", "30:0.5:4"] {
            assert!(Settings::parse(bad).is_err(), "{bad}");
        }
    }
}
