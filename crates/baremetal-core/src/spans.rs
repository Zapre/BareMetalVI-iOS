//! A timeline written to a file: when each piece of work began and ended, by name. For a measurement that is put
//! beside another recording of the same clock on a PC (the phone's power readings, to see which passes take the
//! joules).
//!
//! Text, one record a line:
//! - `C <a> <b> ..`: several clocks read together, to turn one into the other;
//! - `K <n> <name>`: what number `n` stands for, before its first use;
//! - `S <begin> <end> <n>`: one piece of work.
//!
//! The file stops growing at its limit, and a write that fails ends it.

use std::collections::HashMap;
use std::io::Write;

pub struct Spans<W: Write> {
    out: W,
    names: HashMap<String, usize>,
    /// Bytes that may still be written.
    left: usize,
}

impl<W: Write> Spans<W> {
    pub fn new(out: W, limit: usize) -> Self {
        Self { out, names: HashMap::new(), left: limit }
    }

    /// Clocks read together.
    pub fn clocks(&mut self, readings: &[u64]) {
        let mut line = String::from("C");
        for r in readings {
            line.push_str(&format!(" {r}"));
        }
        self.line(line);
    }

    /// One piece of work named `name` from `begin` to `end`.
    pub fn span(&mut self, begin: u64, end: u64, name: &str) {
        let n = match self.names.get(name) {
            Some(&n) => n,
            None => {
                let n = self.names.len();
                // A name of several lines would be read as other records.
                if !self.line(format!("K {n} {}", name.replace(['\n', '\r'], " "))) {
                    return;
                }
                self.names.insert(name.to_string(), n);
                n
            }
        };
        self.line(format!("S {begin} {end} {n}"));
    }

    /// Hands what is written so far to the file.
    pub fn flush(&mut self) {
        let _ = self.out.flush();
    }

    /// Writes one whole line, or nothing once the limit is reached or a write failed.
    fn line(&mut self, mut line: String) -> bool {
        line.push('\n');
        if line.len() > self.left || self.out.write_all(line.as_bytes()).is_err() {
            self.left = 0;
            return false;
        }
        self.left -= line.len();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(limit: usize, write: impl Fn(&mut Spans<&mut Vec<u8>>)) -> String {
        let mut out = Vec::new();
        write(&mut Spans::new(&mut out, limit));
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn each_name_is_written_once_before_its_first_use() {
        let t = text(1000, |s| {
            s.clocks(&[100, 7]);
            s.span(10, 20, "render 3 draws ax3");
            s.span(20, 25, "blit 1 ops");
            s.span(30, 41, "render 3 draws ax3");
            s.span(50, 60, "two\nlines");
        });
        assert_eq!(
            t,
            "C 100 7\nK 0 render 3 draws ax3\nS 10 20 0\nK 1 blit 1 ops\nS 20 25 1\nS 30 41 0\nK 2 two lines\nS 50 60 2\n"
        );
    }

    #[test]
    fn the_file_ends_with_a_whole_line_at_its_limit_and_stays_ended() {
        let whole = |s: &mut Spans<&mut Vec<u8>>| (0..9).for_each(|i| s.span(i, i + 1, "a"));
        let all = text(1000, whole);
        for limit in 0..=all.len() {
            let t = text(limit, whole);
            assert!(t.len() <= limit && all.starts_with(&t), "{limit}: {t}");
            assert!(t.is_empty() || t.ends_with('\n'), "{limit}: {t}");
        }
        // a short line that would still fit must not follow one that was left out
        let t = text(10, |s| {
            s.span(1, 2, "a name that does not fit");
            s.span(1, 2, "b");
        });
        assert_eq!(t, "");
    }

    #[test]
    fn a_failed_write_ends_it() {
        struct Full(usize);
        impl Write for Full {
            fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
                self.0 += 1;
                if self.0 > 2 { Err(std::io::Error::other("full")) } else { Ok(b.len()) }
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let mut s = Spans::new(Full(0), 1000);
        (0..9).for_each(|i| s.span(i, i + 1, "a"));
        assert_eq!(s.out.0, 3, "nothing is tried after the write that failed");
    }
}
