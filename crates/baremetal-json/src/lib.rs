//! JSON, read and written, without another library.
//!
//! The app keeps a handful of small files of its own in this form (the player's settings, the
//! controls' layout, the description of a set of game files) and talks to its page in it. An object
//! keeps the order of its names, so a file that is read and written again looks as it did.
//!
//! Reading never panics, whatever the text is: how deep lists and objects may lie in each other is
//! limited, a name that comes twice counts as it was given last, and numbers are `f64`, which holds
//! every whole number up to 2^53 (a file of nine million gigabytes) exactly.

use std::fmt::{self, Write as _};

/// How many lists and objects may lie in each other.
const DEEPEST: usize = 64;

/// One JSON value.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Json {
    #[default]
    Null,
    Bool(bool),
    Number(f64),
    Text(String),
    List(Vec<Json>),
    Object(Vec<(String, Json)>),
}

/// Why a text is not JSON, and at which byte of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error {
    pub at: usize,
    pub what: &'static str,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "not JSON at byte {}: {}", self.at, self.what)
    }
}

impl std::error::Error for Error {}

/// An object of these names and values, in this order.
pub fn object<const N: usize>(items: [(&str, Json); N]) -> Json {
    Json::Object(
        items
            .into_iter()
            .map(|(name, value)| (name.to_owned(), value))
            .collect(),
    )
}

impl Json {
    /// The value `text` stands for: one value, with nothing but white space around it.
    pub fn parse(text: &str) -> Result<Json, Error> {
        // Some editors on Windows put a byte order mark in front.
        let start = if text.starts_with('\u{feff}') { 3 } else { 0 };
        let mut reader = Reader { text, at: start };
        let value = reader.value(0)?;
        reader.space();
        if reader.at < text.len() {
            Err(reader.error("more after the end"))
        } else {
            Ok(value)
        }
    }

    /// The value under `name`, if this is an object that has it.
    pub fn get(&self, name: &str) -> Option<&Json> {
        match self {
            Json::Object(items) => items.iter().find(|(key, _)| key == name).map(|(_, v)| v),
            _ => None,
        }
    }

    /// The value at the end of `path`: names parted by dots, as `stick.deadzone`.
    pub fn at(&self, path: &str) -> Option<&Json> {
        path.split('.').try_fold(self, |json, name| json.get(name))
    }

    /// Puts `value` under `name`, in the old place if the name is there. Something that is not an
    /// object becomes one.
    pub fn set(&mut self, name: &str, value: Json) {
        if !matches!(self, Json::Object(_)) {
            *self = Json::Object(Vec::new());
        }
        let Json::Object(items) = self else { return };
        match items.iter_mut().find(|(key, _)| key == name) {
            Some((_, old)) => *old = value,
            None => items.push((name.to_owned(), value)),
        }
    }

    /// Puts `value` at the end of `path` (as [`Json::at`]); objects that are missing on the way are
    /// made.
    pub fn set_at(&mut self, path: &str, value: Json) {
        match path.split_once('.') {
            None => self.set(path, value),
            Some((name, rest)) => {
                if self.get(name).is_none() {
                    self.set(name, Json::Object(Vec::new()));
                }
                let Json::Object(items) = self else { return };
                if let Some((_, inner)) = items.iter_mut().find(|(key, _)| key == name) {
                    inner.set_at(rest, value);
                }
            }
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Json::Text(text) => Some(text),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Json::Bool(on) => Some(*on),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Json::Number(number) => Some(*number),
            _ => None,
        }
    }

    /// The number if it is whole, not negative and small enough to be exact.
    pub fn as_u64(&self) -> Option<u64> {
        self.as_f64()
            .filter(|v| (0.0..=9_007_199_254_740_992.0).contains(v) && v.fract() == 0.0)
            .map(|v| v as u64)
    }

    pub fn as_list(&self) -> Option<&[Json]> {
        match self {
            Json::List(items) => Some(items),
            _ => None,
        }
    }

    pub fn as_object(&self) -> Option<&[(String, Json)]> {
        match self {
            Json::Object(items) => Some(items),
            _ => None,
        }
    }

    /// The text for a person to read: a name a line, two spaces deeper for each level. Short lists
    /// of numbers stay on their line.
    pub fn pretty(&self) -> String {
        let mut out = String::new();
        self.write(&mut out, Some(0));
        out.push('\n');
        out
    }

    fn write(&self, out: &mut String, deep: Option<usize>) {
        let line = |out: &mut String, deep: usize| {
            out.push('\n');
            out.extend(std::iter::repeat_n("  ", deep));
        };
        match self {
            Json::Null => out.push_str("null"),
            Json::Bool(on) => out.push_str(if *on { "true" } else { "false" }),
            // JSON has no word for these two.
            Json::Number(number) if !number.is_finite() => out.push_str("null"),
            Json::Number(number) => _ = write!(out, "{number}"),
            Json::Text(text) => write_text(out, text),
            Json::List(items) => {
                let flat = items
                    .iter()
                    .all(|v| !matches!(v, Json::List(_) | Json::Object(_)));
                let deep = deep.filter(|_| !(flat && items.len() <= 8));
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    if let Some(deep) = deep {
                        line(out, deep + 1);
                    }
                    item.write(out, deep.map(|d| d + 1));
                }
                if let Some(deep) = deep.filter(|_| !items.is_empty()) {
                    line(out, deep);
                }
                out.push(']');
            }
            Json::Object(items) => {
                out.push('{');
                for (i, (name, value)) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    if let Some(deep) = deep {
                        line(out, deep + 1);
                    }
                    write_text(out, name);
                    out.push(':');
                    if deep.is_some() {
                        out.push(' ');
                    }
                    value.write(out, deep.map(|d| d + 1));
                }
                if let Some(deep) = deep.filter(|_| !items.is_empty()) {
                    line(out, deep);
                }
                out.push('}');
            }
        }
    }
}

/// The value in one line, as it goes to the page.
impl fmt::Display for Json {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut out = String::new();
        self.write(&mut out, None);
        f.write_str(&out)
    }
}

fn write_text(out: &mut String, text: &str) {
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            // The last two end a line in a script, and the text may be put into one.
            c if (c as u32) < 0x20 || matches!(c, '\u{2028}' | '\u{2029}') => {
                _ = write!(out, "\\u{:04x}", c as u32);
            }
            // Never the end of a script or the start of a comment in a page.
            '<' => out.push_str("\\u003c"),
            c => out.push(c),
        }
    }
    out.push('"');
}

impl From<bool> for Json {
    fn from(on: bool) -> Json {
        Json::Bool(on)
    }
}

impl From<f64> for Json {
    fn from(number: f64) -> Json {
        Json::Number(number)
    }
}

impl From<u64> for Json {
    fn from(number: u64) -> Json {
        Json::Number(number as f64)
    }
}

impl From<usize> for Json {
    fn from(number: usize) -> Json {
        Json::Number(number as f64)
    }
}

impl From<&str> for Json {
    fn from(text: &str) -> Json {
        Json::Text(text.to_owned())
    }
}

impl From<String> for Json {
    fn from(text: String) -> Json {
        Json::Text(text)
    }
}

impl From<Vec<Json>> for Json {
    fn from(items: Vec<Json>) -> Json {
        Json::List(items)
    }
}

struct Reader<'a> {
    text: &'a str,
    at: usize,
}

impl Reader<'_> {
    fn error(&self, what: &'static str) -> Error {
        Error { at: self.at, what }
    }

    fn peek(&self) -> Option<u8> {
        self.text.as_bytes().get(self.at).copied()
    }

    fn space(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\r' | b'\n')) {
            self.at += 1;
        }
    }

    fn take(&mut self, byte: u8, what: &'static str) -> Result<(), Error> {
        if self.peek() != Some(byte) {
            return Err(self.error(what));
        }
        self.at += 1;
        Ok(())
    }

    fn word(&mut self, word: &str, value: Json) -> Result<Json, Error> {
        if !self.text.as_bytes()[self.at..].starts_with(word.as_bytes()) {
            return Err(self.error("a word that is none"));
        }
        self.at += word.len();
        Ok(value)
    }

    fn value(&mut self, deep: usize) -> Result<Json, Error> {
        if deep > DEEPEST {
            return Err(self.error("too deep"));
        }
        self.space();
        match self.peek() {
            None => Err(self.error("it ends too early")),
            Some(b'n') => self.word("null", Json::Null),
            Some(b't') => self.word("true", Json::Bool(true)),
            Some(b'f') => self.word("false", Json::Bool(false)),
            Some(b'"') => self.string().map(Json::Text),
            Some(b'[') => self.list(deep),
            Some(b'{') => self.object(deep),
            Some(b'-' | b'0'..=b'9') => self.number(),
            Some(_) => Err(self.error("no value starts like this")),
        }
    }

    fn list(&mut self, deep: usize) -> Result<Json, Error> {
        self.at += 1;
        let mut items = Vec::new();
        self.space();
        if self.peek() == Some(b']') {
            self.at += 1;
            return Ok(Json::List(items));
        }
        loop {
            items.push(self.value(deep + 1)?);
            self.space();
            if self.peek() == Some(b']') {
                self.at += 1;
                return Ok(Json::List(items));
            }
            self.take(b',', "a comma or the end of the list is missing")?;
        }
    }

    fn object(&mut self, deep: usize) -> Result<Json, Error> {
        self.at += 1;
        let mut items: Vec<(String, Json)> = Vec::new();
        // Names are looked for one by one, which is quick for the few an object has; one with very
        // many (a damaged or a hostile file) must not take a square of that.
        let mut seen: std::collections::HashMap<String, usize> = Default::default();
        self.space();
        if self.peek() == Some(b'}') {
            self.at += 1;
            return Ok(Json::Object(items));
        }
        loop {
            self.space();
            if self.peek() != Some(b'"') {
                return Err(self.error("a name in quotes is missing"));
            }
            let name = self.string()?;
            self.space();
            self.take(b':', "a colon is missing")?;
            let value = self.value(deep + 1)?;
            match seen.entry(name.clone()) {
                std::collections::hash_map::Entry::Occupied(old) => items[*old.get()].1 = value,
                std::collections::hash_map::Entry::Vacant(new) => {
                    new.insert(items.len());
                    items.push((name, value));
                }
            }
            self.space();
            if self.peek() == Some(b'}') {
                self.at += 1;
                return Ok(Json::Object(items));
            }
            self.take(b',', "a comma or the end of the object is missing")?;
        }
    }

    fn number(&mut self) -> Result<Json, Error> {
        let start = self.at;
        let digits = |r: &mut Self| {
            let from = r.at;
            while matches!(r.peek(), Some(b'0'..=b'9')) {
                r.at += 1;
            }
            r.at - from
        };
        if self.peek() == Some(b'-') {
            self.at += 1;
        }
        let leading_zero = self.peek() == Some(b'0');
        let whole = digits(self);
        if whole == 0 || (leading_zero && whole > 1) {
            return Err(self.error("not a number"));
        }
        if self.peek() == Some(b'.') {
            self.at += 1;
            if digits(self) == 0 {
                return Err(self.error("not a number"));
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.at += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.at += 1;
            }
            if digits(self) == 0 {
                return Err(self.error("not a number"));
            }
        }
        let number: f64 = self.text[start..self.at]
            .parse()
            .map_err(|_| self.error("not a number"))?;
        if !number.is_finite() {
            return Err(self.error("too large a number"));
        }
        Ok(Json::Number(number))
    }

    fn string(&mut self) -> Result<String, Error> {
        self.at += 1;
        let mut out = String::new();
        loop {
            let rest = &self.text[self.at..];
            let stop = rest
                .find(|c: char| matches!(c, '"' | '\\') || (c as u32) < 0x20)
                .ok_or(Error {
                    at: self.text.len(),
                    what: "a text without its end",
                })?;
            out.push_str(&rest[..stop]);
            self.at += stop;
            match self.peek() {
                Some(b'"') => {
                    self.at += 1;
                    return Ok(out);
                }
                Some(b'\\') => {
                    self.at += 1;
                    out.push(self.escaped()?);
                }
                _ => return Err(self.error("a line end or control character in a text")),
            }
        }
    }

    fn escaped(&mut self) -> Result<char, Error> {
        let byte = self.peek().ok_or(self.error("a text without its end"))?;
        self.at += 1;
        Ok(match byte {
            b'"' => '"',
            b'\\' => '\\',
            b'/' => '/',
            b'b' => '\u{8}',
            b'f' => '\u{c}',
            b'n' => '\n',
            b'r' => '\r',
            b't' => '\t',
            b'u' => {
                let first = self.four_digits()?;
                match first {
                    0xD800..0xDC00 if self.text.as_bytes()[self.at..].starts_with(b"\\u") => {
                        let back = self.at;
                        self.at += 2;
                        let second = self.four_digits()?;
                        if (0xDC00..0xE000).contains(&second) {
                            let code = 0x10000 + ((first - 0xD800) << 10) + (second - 0xDC00);
                            char::from_u32(code).unwrap_or(char::REPLACEMENT_CHARACTER)
                        } else {
                            self.at = back;
                            char::REPLACEMENT_CHARACTER
                        }
                    }
                    code => char::from_u32(code).unwrap_or(char::REPLACEMENT_CHARACTER),
                }
            }
            _ => {
                return Err(Error {
                    at: self.at - 1,
                    what: "an unknown escape",
                });
            }
        })
    }

    fn four_digits(&mut self) -> Result<u32, Error> {
        let digits = self
            .text
            .as_bytes()
            .get(self.at..self.at + 4)
            .filter(|d| d.iter().all(u8::is_ascii_hexdigit))
            .and_then(|d| std::str::from_utf8(d).ok())
            .ok_or(self.error("four hex digits are missing"))?;
        self.at += 4;
        u32::from_str_radix(digits, 16).map_err(|_| self.error("four hex digits are missing"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_comes_back_as_it_was() {
        let text = r#"{"b":[1,-2.5,1e3,0],"a":{"yes":true,"no":false,"none":null},"t":"q\"\\/\n\u00e4 \ud83d\ude00"}"#;
        let json = Json::parse(text).unwrap();
        assert_eq!(json.get("b").unwrap().as_list().unwrap().len(), 4);
        assert_eq!(json.at("a.yes").and_then(Json::as_bool), Some(true));
        assert_eq!(
            json.get("t").and_then(Json::as_str),
            Some("q\"\\/\n\u{e4} \u{1f600}")
        );
        // Order kept, and both ways of writing read back to the same value.
        assert_eq!(Json::parse(&json.to_string()).unwrap(), json);
        assert_eq!(Json::parse(&json.pretty()).unwrap(), json);
        assert!(json.to_string().starts_with(r#"{"b":[1,-2.5,1000,0],"a":"#));
    }

    #[test]
    fn large_sizes_stay_exact() {
        let json = Json::from(108_440_000_001_u64);
        assert_eq!(json.to_string(), "108440000001");
        assert_eq!(
            Json::parse("108440000001").unwrap().as_u64(),
            Some(108_440_000_001)
        );
        for no in ["-1", "1.5", "1e300"] {
            assert_eq!(Json::parse(no).unwrap().as_u64(), None, "{no}");
        }
        assert_eq!(Json::Number(f64::NAN).to_string(), "null");
    }

    #[test]
    fn broken_texts_are_refused_and_never_panic() {
        for bad in [
            "",
            " ",
            "{",
            "[1,",
            "[1 2]",
            "{\"a\"}",
            "{\"a\":}",
            "{a:1}",
            "\"open",
            "tru",
            "nul",
            "01",
            "1.",
            "1e",
            "--1",
            "\"\\x\"",
            "\"\\u12\"",
            "\"\\ud83d",
            "[1]]",
            "\"a\nb\"",
            "1e999",
            "\u{feff}",
            "{\"a\":1,}",
            "[,]",
            "+1",
            ".5",
        ] {
            assert!(Json::parse(bad).is_err(), "{bad:?}");
        }
        let deep = "[".repeat(100_000);
        assert_eq!(Json::parse(&deep).unwrap_err().what, "too deep");
        // Any cut of a good text is refused or read, and never ends in a panic.
        let good = r#"{"ä":["\u00e4",{"x":[1.5e-3,true,null]}],"z":"\ud83d\ude00"}"#;
        for cut in 0..good.len() {
            if let Some(part) = good.get(..cut) {
                assert!(Json::parse(part).is_err(), "{part:?}");
            }
        }
        assert_eq!(
            Json::parse(r#""\ud83d""#).unwrap().as_str(),
            Some("\u{fffd}")
        );
        assert_eq!(
            Json::parse(r#""\ud83d\u0041""#).unwrap().as_str(),
            Some("\u{fffd}A")
        );
    }

    #[test]
    fn a_name_given_twice_counts_as_it_was_given_last() {
        let json = Json::parse(r#"{"a":1,"b":2,"a":3}"#).unwrap();
        assert_eq!(json.to_string(), r#"{"a":3,"b":2}"#);
    }

    #[test]
    fn values_are_put_at_the_end_of_a_path() {
        let mut json = Json::parse(r#"{"options":{"stick":{"mode":"fixed"},"scale":1}}"#).unwrap();
        json.set_at("options.stick.deadzone", Json::from(0.2));
        json.set_at("options.look.gyro", Json::from(true));
        json.set_at("options.scale.odd", Json::from("x"));
        assert_eq!(
            json.to_string(),
            r#"{"options":{"stick":{"mode":"fixed","deadzone":0.2},"scale":{"odd":"x"},"look":{"gyro":true}}}"#
        );
    }

    #[test]
    fn a_text_for_the_page_cannot_end_its_script() {
        let json = Json::from("</script>\u{2028}\u{1}");
        assert_eq!(json.to_string(), r#""\u003c/script>\u2028\u0001""#);
        assert_eq!(Json::parse(&json.to_string()).unwrap(), json);
    }
}
