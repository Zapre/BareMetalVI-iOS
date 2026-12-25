//! Property lists, the form of every message but the file service's. Written as XML; read as XML or in the
//! binary form, which a pairing can have on the disk.

/// Nested deeper than this is no message.
const DEEPEST: usize = 32;
/// More values than this in the binary form is none either: there one value can be named by many others.
const MOST: usize = 200_000;

#[derive(Clone, PartialEq)]
#[cfg_attr(test, derive(Debug))]
pub(crate) enum Value {
    Bool(bool),
    Int(i128),
    Real(f64),
    Text(String),
    Data(Vec<u8>),
    /// As it is written; nothing here needs one.
    Date(String),
    List(Vec<Value>),
    Dict(Vec<(String, Value)>),
}

/// A dictionary, in the order given.
pub(crate) fn dict<const N: usize>(items: [(&str, Value); N]) -> Value {
    Value::Dict(items.map(|(k, v)| (k.to_owned(), v)).into())
}

impl From<&str> for Value {
    fn from(v: &str) -> Value {
        Value::Text(v.to_owned())
    }
}

impl From<String> for Value {
    fn from(v: String) -> Value {
        Value::Text(v)
    }
}

impl From<bool> for Value {
    fn from(v: bool) -> Value {
        Value::Bool(v)
    }
}

impl From<u64> for Value {
    fn from(v: u64) -> Value {
        Value::Int(v.into())
    }
}

impl From<Vec<Value>> for Value {
    fn from(v: Vec<Value>) -> Value {
        Value::List(v)
    }
}

impl Value {
    /// The value called `key` in a dictionary.
    pub fn get(&self, key: &str) -> Option<&Value> {
        match self {
            Value::Dict(items) => items.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    /// Adds to a dictionary.
    pub fn with(mut self, key: &str, value: impl Into<Value>) -> Value {
        if let Value::Dict(items) = &mut self {
            items.push((key.to_owned(), value.into()));
        }
        self
    }

    pub fn text(&self) -> Option<&str> {
        match self {
            Value::Text(v) => Some(v),
            _ => None,
        }
    }

    pub fn data(&self) -> Option<&[u8]> {
        match self {
            Value::Data(v) => Some(v),
            _ => None,
        }
    }

    pub fn number(&self) -> Option<u64> {
        match self {
            Value::Int(v) => u64::try_from(*v).ok(),
            _ => None,
        }
    }

    pub fn yes(&self) -> bool {
        *self == Value::Bool(true)
    }

    pub fn list(&self) -> &[Value] {
        match self {
            Value::List(v) => v,
            _ => &[],
        }
    }

    /// Text called `key` in a dictionary.
    pub fn word(&self, key: &str) -> Option<&str> {
        self.get(key).and_then(Value::text)
    }

    /// Reads either form. `None`: it is neither.
    pub fn read(bytes: &[u8]) -> Option<Value> {
        if bytes.starts_with(b"bplist00") {
            return Binary::open(bytes)?.top();
        }
        let mut xml = Xml {
            rest: std::str::from_utf8(bytes)
                .ok()?
                .trim_start_matches('\u{feff}'),
        };
        let first = match xml.tag()? {
            Tag::Open("plist") => xml.tag()?,
            other => other,
        };
        xml.value(first, 0)
    }

    pub fn xml(&self) -> Vec<u8> {
        let mut out = String::from(concat!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n",
            "<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" ",
            "\"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n",
            "<plist version=\"1.0\">\n"
        ));
        self.write(&mut out);
        out += "</plist>\n";
        out.into_bytes()
    }

    fn write(&self, out: &mut String) {
        let mut tagged = |name: &str, text: &str| {
            for part in ["<", name, ">", text, "</", name, ">\n"] {
                out.push_str(part);
            }
        };
        match self {
            Value::Bool(v) => *out += if *v { "<true/>\n" } else { "<false/>\n" },
            Value::Int(v) => tagged("integer", &v.to_string()),
            Value::Real(v) => tagged("real", &v.to_string()),
            Value::Text(v) => tagged("string", &escaped(v)),
            Value::Date(v) => tagged("date", &escaped(v)),
            Value::Data(v) => tagged("data", &base64(v)),
            Value::List(items) => {
                *out += "<array>\n";
                items.iter().for_each(|v| v.write(out));
                *out += "</array>\n";
            }
            Value::Dict(items) => {
                *out += "<dict>\n";
                for (key, value) in items {
                    *out += &format!("<key>{}</key>\n", escaped(key));
                    value.write(out);
                }
                *out += "</dict>\n";
            }
        }
    }
}

fn escaped(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

enum Tag<'a> {
    Open(&'a str),
    Close(&'a str),
    /// `<true/>`
    Empty(&'a str),
}

struct Xml<'a> {
    rest: &'a str,
}

impl<'a> Xml<'a> {
    /// What stands before `end`; goes on behind it.
    fn until(&mut self, end: &str) -> Option<&'a str> {
        let (before, after) = self.rest.split_once(end)?;
        self.rest = after;
        Some(before)
    }

    /// The next tag. Between two tags there may be white space, remarks and headers, nothing else.
    fn tag(&mut self) -> Option<Tag<'a>> {
        loop {
            self.rest = self.rest.trim_start().strip_prefix('<')?;
            if self.rest.starts_with("!--") {
                self.until("-->")?;
            } else if self.rest.starts_with(['?', '!']) {
                self.until(">")?;
            } else {
                break;
            }
        }
        let inside = self.until(">")?;
        let name = |s: &'a str| s.split_whitespace().next().unwrap_or_default();
        Some(match (inside.strip_prefix('/'), inside.strip_suffix('/')) {
            (Some(closed), _) => Tag::Close(name(closed)),
            (None, Some(empty)) => Tag::Empty(name(empty)),
            (None, None) => Tag::Open(name(inside)),
        })
    }

    /// The text of an element that has begun, up to its end.
    fn text(&mut self, name: &str) -> Option<String> {
        let mut out = String::new();
        loop {
            let piece = self.until("<")?;
            out += &unescaped(piece)?;
            if let Some(cdata) = self.rest.strip_prefix("![CDATA[") {
                self.rest = cdata;
                out += self.until("]]>")?;
            } else {
                let end = self.until(">")?.strip_prefix('/')?;
                return (end.trim_end() == name).then_some(out);
            }
        }
    }

    fn value(&mut self, tag: Tag<'a>, depth: usize) -> Option<Value> {
        if depth > DEEPEST {
            return None;
        }
        let name = match tag {
            Tag::Close(_) => return None,
            Tag::Empty(name) => {
                return Some(match name {
                    "true" => Value::Bool(true),
                    "false" => Value::Bool(false),
                    "string" => Value::Text(String::new()),
                    "data" => Value::Data(Vec::new()),
                    "array" => Value::List(Vec::new()),
                    "dict" => Value::Dict(Vec::new()),
                    _ => return None,
                });
            }
            Tag::Open(name) => name,
        };
        Some(match name {
            "dict" => {
                let mut items = Vec::new();
                loop {
                    let key = match self.tag()? {
                        Tag::Close("dict") => return Some(Value::Dict(items)),
                        Tag::Open("key") => self.text("key")?,
                        Tag::Empty("key") => String::new(),
                        _ => return None,
                    };
                    let tag = self.tag()?;
                    items.push((key, self.value(tag, depth + 1)?));
                }
            }
            "array" => {
                let mut items = Vec::new();
                loop {
                    match self.tag()? {
                        Tag::Close("array") => return Some(Value::List(items)),
                        tag => items.push(self.value(tag, depth + 1)?),
                    }
                }
            }
            "true" | "false" => {
                self.text(name)?;
                Value::Bool(name == "true")
            }
            "string" => Value::Text(self.text(name)?),
            "date" => Value::Date(self.text(name)?),
            "data" => Value::Data(from_base64(&self.text(name)?)?),
            "real" => Value::Real(self.text(name)?.trim().parse().ok()?),
            "integer" => Value::Int(integer(self.text(name)?.trim())?),
            _ => return None,
        })
    }
}

fn integer(text: &str) -> Option<i128> {
    match text.strip_prefix("0x").or(text.strip_prefix("0X")) {
        Some(hex) => i128::from_str_radix(hex, 16).ok(),
        None => text.parse().ok(),
    }
}

fn unescaped(text: &str) -> Option<String> {
    let mut parts = text.split('&');
    let mut out = parts.next()?.to_owned();
    for part in parts {
        let (name, after) = part.split_once(';')?;
        out.push(match name {
            "amp" => '&',
            "lt" => '<',
            "gt" => '>',
            "quot" => '"',
            "apos" => '\'',
            _ => {
                let number = name.strip_prefix('#')?;
                let code = match number.strip_prefix('x') {
                    Some(hex) => u32::from_str_radix(hex, 16),
                    None => number.parse(),
                };
                char::from_u32(code.ok()?)?
            }
        });
        out += after;
    }
    Some(out)
}

const LETTERS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn base64(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for three in data.chunks(3) {
        let all = [0, 1, 2].map(|i| u32::from(*three.get(i).unwrap_or(&0)));
        let bits = all[0] << 16 | all[1] << 8 | all[2];
        for i in 0..4 {
            let letter = LETTERS[(bits >> (18 - 6 * i)) as usize & 63];
            out.push(if i <= three.len() { letter.into() } else { '=' });
        }
    }
    out
}

fn from_base64(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let (mut bits, mut held, mut ended) = (0u32, 0, false);
    for letter in text.bytes().filter(|b| !b.is_ascii_whitespace()) {
        if letter == b'=' {
            ended = true;
            continue;
        }
        let six = LETTERS.iter().position(|l| *l == letter)?;
        if ended {
            return None;
        }
        bits = bits << 6 | six as u32;
        held += 6;
        if held >= 8 {
            held -= 8;
            out.push((bits >> held) as u8);
        }
    }
    Some(out)
}

/// The binary form: a table of offsets at the end says where each value begins; lists and dictionaries name
/// theirs by number.
struct Binary<'a> {
    bytes: &'a [u8],
    offsets: &'a [u8],
    offset_size: usize,
    number_size: usize,
    top: usize,
    left: usize,
}

fn number(bytes: &[u8]) -> Option<u64> {
    (bytes.len() <= 8).then(|| bytes.iter().fold(0, |n, b| n << 8 | u64::from(*b)))
}

impl<'a> Binary<'a> {
    fn open(bytes: &'a [u8]) -> Option<Binary<'a>> {
        let end = bytes.split_last_chunk::<32>()?.1;
        let (offset_size, number_size) = (usize::from(end[6]), usize::from(end[7]));
        if offset_size == 0 || number_size == 0 {
            return None;
        }
        let field = |at: usize| usize::try_from(number(&end[at..at + 8])?).ok();
        let (count, top, table) = (field(8)?, field(16)?, field(24)?);
        let size = count.checked_mul(offset_size)?;
        Some(Binary {
            bytes,
            offsets: bytes.get(table..table.checked_add(size)?)?,
            offset_size,
            number_size,
            top,
            left: MOST,
        })
    }

    fn top(mut self) -> Option<Value> {
        self.object(self.top, 0)
    }

    fn object(&mut self, index: usize, depth: usize) -> Option<Value> {
        self.left = self.left.checked_sub(1)?;
        if depth > DEEPEST {
            return None;
        }
        let entry = index.checked_mul(self.offset_size)?;
        let entry = self.offsets.get(entry..entry + self.offset_size)?;
        let at = usize::try_from(number(entry)?).ok()?;
        let (mark, mut rest) = self.bytes.get(at..)?.split_first()?;
        let (kind, low) = (mark >> 4, usize::from(mark & 15));
        // Longer than 14: the length follows as a number of its own.
        let mut length = low;
        if low == 15 && matches!(kind, 4..=6 | 10 | 13) {
            let (mark, after) = rest.split_first()?;
            let size = 1usize << (mark & 15).min(4);
            length = usize::try_from(number(after.get(..size)?)?).ok()?;
            rest = &after[size..];
        }
        Some(match (kind, low) {
            (0, 8) => Value::Bool(false),
            (0, 9) => Value::Bool(true),
            (1, 0..=4) => {
                let bytes = rest.get(..1 << low)?;
                let whole = bytes.iter().fold(0i128, |n, b| n << 8 | i128::from(*b));
                // Only the eight bytes long ones have a sign.
                Value::Int(if low == 3 {
                    (whole as u64 as i64).into()
                } else {
                    whole
                })
            }
            (2, 2) => Value::Real(f32::from_be_bytes(*rest.first_chunk()?).into()),
            (2, 3) => Value::Real(f64::from_be_bytes(*rest.first_chunk()?)),
            (3, 3) => Value::Date(f64::from_be_bytes(*rest.first_chunk()?).to_string()),
            (4, _) => Value::Data(rest.get(..length)?.to_vec()),
            (5, _) => {
                let bytes = rest.get(..length)?;
                Value::Text(bytes.iter().map(|b| char::from(*b)).collect())
            }
            (6, _) => {
                let bytes = rest.get(..length.checked_mul(2)?)?;
                let units = bytes.as_chunks().0.iter().map(|b| u16::from_be_bytes(*b));
                Value::Text(String::from_utf16(&units.collect::<Vec<_>>()).ok()?)
            }
            (10, _) => Value::List(self.objects(rest, length, depth)?),
            (13, _) => {
                let mut all = self.objects(rest, length.checked_mul(2)?, depth)?;
                let values = all.split_off(length);
                let named = all.into_iter().zip(values).map(|(key, value)| match key {
                    Value::Text(key) => Some((key, value)),
                    _ => None,
                });
                Value::Dict(named.collect::<Option<_>>()?)
            }
            _ => return None,
        })
    }

    fn objects(&mut self, numbers: &[u8], count: usize, depth: usize) -> Option<Vec<Value>> {
        let numbers = numbers.get(..count.checked_mul(self.number_size)?)?;
        let mut out = Vec::new();
        for one in numbers.chunks(self.number_size) {
            out.push(self.object(usize::try_from(number(one)?).ok()?, depth + 1)?);
        }
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Value {
        dict([
            ("Yes", true.into()),
            ("No", false.into()),
            ("Port", 62078u64.into()),
            ("Big", u64::MAX.into()),
            ("Less", Value::Int(-5)),
            ("Half", Value::Real(0.5)),
            ("Name", "B\u{fc}cher & <Regal> \u{65e5}\u{672c}".into()),
            ("Empty", "".into()),
            ("Key", Value::Data(vec![0, 1, 2, 253])),
            ("List", vec!["a".into(), 1u64.into(), dict([])].into()),
        ])
    }

    #[test]
    fn what_is_written_is_read_again() {
        assert_eq!(Value::read(&sample().xml()), Some(sample()));
        for n in 0..5usize {
            let data = Value::Data((0..n as u8).collect());
            assert_eq!(Value::read(&data.xml()), Some(data));
        }
    }

    #[test]
    fn xml_in_other_forms_is_understood() {
        let text = "<?xml version='1.0'?><!DOCTYPE plist><!-- <no> --><plist version='1.0'>\r\n<dict>\
            <key>a&#38;b</key><string>x<![CDATA[<&>]]>y&#x41;</string><key>t</key><true></true>\
            <key>d</key><data>\n\tAAEC\n\t/Q==\n</data><key>n</key><integer> 0x10 </integer>\
            <key>e</key><array/></dict></plist>";
        let expected = dict([
            ("a&b", "x<&>yA".into()),
            ("t", true.into()),
            ("d", Value::Data(vec![0, 1, 2, 253])),
            ("n", 16u64.into()),
            ("e", Vec::new().into()),
        ]);
        assert_eq!(Value::read(text.as_bytes()), Some(expected));
    }

    /// Written by Python's `plistlib` from the values below.
    const BINARY: [&str; 6] = [
        "62706c6973743030d90102030405060708090a0b0c0d0e0f13141556486f73744944516e526f6b54",
        "636572745477696465546c697374546c6f6e67547768656e52696e5541422d313211012c09440001",
        "02fd6265e5672ca3101112100113ffffffffffffffff233fe00000000000005f1010303132333435",
        "363738396162636465663341c86da340000000d116175161140000000000000000ffffffffffffff",
        "ff081b2224272c31363b4043494c4d52575b5d666f828b8e90000000000000010100000000000000",
        "18000000000000000000000000000000a1",
    ];

    #[test]
    fn the_binary_form_is_read_too() {
        let hex = BINARY.concat();
        let byte = |i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap();
        let bytes: Vec<u8> = (0..hex.len()).step_by(2).map(byte).collect();
        let list = vec![1u64.into(), Value::Int(-1), Value::Real(0.5)];
        let expected = dict([
            ("HostID", "AB-12".into()),
            ("n", 300u64.into()),
            ("ok", true.into()),
            ("cert", Value::Data(vec![0, 1, 2, 253])),
            ("wide", "\u{65e5}\u{672c}".into()),
            ("list", list.into()),
            ("long", "0123456789abcdef".into()),
            ("when", Value::Date("819676800".into())),
            ("in", dict([("a", u64::MAX.into())])),
        ]);
        assert_eq!(Value::read(&bytes), Some(expected));
        for cut in 0..bytes.len() {
            assert!(Value::read(&bytes[..cut]).is_none(), "cut at {cut}");
        }
    }

    /// Puts values one behind the other and the table of their offsets behind them.
    fn binary(values: &[&[u8]]) -> Vec<u8> {
        let (mut out, mut offsets) = (b"bplist00".to_vec(), Vec::new());
        for value in values {
            offsets.push(out.len() as u8);
            out.extend_from_slice(value);
        }
        let table = out.len() as u64;
        out.extend(offsets);
        out.extend([0, 0, 0, 0, 0, 0, 1, 1]);
        for n in [values.len() as u64, 0, table] {
            out.extend(n.to_be_bytes());
        }
        out
    }

    #[test]
    fn nonsense_is_refused_and_ends() {
        let whole = sample().xml();
        for cut in 0..whole.len() - 10 {
            assert!(Value::read(&whole[..cut]).is_none(), "cut at {cut}");
        }
        let deep = format!("<plist>{}", "<array>".repeat(5000));
        assert!(Value::read(deep.as_bytes()).is_none());
        // A list that holds itself, and one that names everything twice, again and again.
        assert!(Value::read(&binary(&[&[0xa1, 0]])).is_none());
        let twice: Vec<_> = (1..31u8).map(|n| [0xa2, n, n]).collect();
        let twice: Vec<_> = twice.iter().map(|v| v.as_slice()).collect();
        assert!(Value::read(&binary(&twice)).is_none());
        for cut in 0..40 {
            let _ = Value::read(&[b"bplist00", vec![255u8; cut].as_slice()].concat());
        }
    }
}
