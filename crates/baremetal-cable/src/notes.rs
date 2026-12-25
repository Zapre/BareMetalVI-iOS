//! What happened on the cable, line by line, for whoever has to find out later why it did not work. No names of
//! phones or people, no serial numbers, no app ids: whoever writes a note leaves them out.

use std::collections::VecDeque;
use std::sync::{Mutex, PoisonError};
use std::time::Instant;

/// The oldest lines go when there are more.
const MOST: usize = 400;

struct Line {
    /// Seconds since the first line.
    at: f64,
    text: String,
    /// How often it was said in a row.
    times: u32,
}

static LINES: Mutex<(Option<Instant>, VecDeque<Line>)> = Mutex::new((None, VecDeque::new()));

pub(crate) fn note(text: impl Into<String>) {
    let text = text.into();
    let mut lines = LINES.lock().unwrap_or_else(PoisonError::into_inner);
    let at = lines
        .0
        .get_or_insert_with(Instant::now)
        .elapsed()
        .as_secs_f64();
    if let Some(last) = lines.1.back_mut()
        && last.text == text
    {
        last.times += 1;
        return;
    }
    if lines.1.len() == MOST {
        lines.1.pop_front();
    }
    lines.1.push_back(Line { at, text, times: 1 });
}

/// The last lines, oldest first, each with the seconds since the first one.
pub fn notes() -> Vec<String> {
    let lines = LINES.lock().unwrap_or_else(PoisonError::into_inner);
    let line = |l: &Line| match l.times {
        1 => format!("{:9.2} s  {}", l.at, l.text),
        n => format!("{:9.2} s  {} ({n} times)", l.at, l.text),
    };
    lines.1.iter().map(line).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_said_again_and_again_stays_one_line_and_old_ones_go() {
        for _ in 0..3 {
            note("the same");
        }
        assert!(notes().last().unwrap().ends_with("the same (3 times)"));
        for n in 0..MOST + 5 {
            note(format!("line {n}"));
        }
        let all = notes();
        assert_eq!(all.len(), MOST);
        assert!(all[0].ends_with("line 5"));
    }
}
