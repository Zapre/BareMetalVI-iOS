//! Preserve the complete commit trace when requested. In the usual GPU failure
//! mode only the first 600 bytes are shown or retained for each encoder.
use std::collections::HashMap;
use std::fmt::Write;

pub(crate) const LIMIT: usize = 600;

pub(crate) enum Size {
    Direct([usize; 3]),
    Indirect([u32; 3]),
}

pub(crate) fn compute<F: FnOnce() -> Size>(
    names: &HashMap<usize, String>,
    items: impl IntoIterator<Item = (usize, F)>,
    full: bool,
) -> String {
    let mut label = String::from("compute: ");
    for (key, read) in items {
        if let Some(n) = names.get(&key) {
            label.push_str(n);
        } else {
            let _ = write!(label, "{key:#x}");
        }
        // The rest cannot contribute even one byte to the visible prefix.
        // In particular, avoid touching indirect memory just to throw it away.
        if !full && label.len() >= LIMIT {
            break;
        }
        match read() {
            Size::Indirect(words) => {
                let _ = write!(label, " indirect{words:?}; ");
            }
            Size::Direct([x, y, z]) => {
                let _ = write!(label, " {x}x{y}x{z}; ");
            }
        }
        if !full && label.len() >= LIMIT {
            break;
        }
    }
    label
}

pub(crate) fn render(
    names: &HashMap<usize, String>,
    keys: impl ExactSizeIterator<Item = usize>,
    full: bool,
) -> String {
    let mut label = format!("render: {} draws", keys.len());
    // Count every draw of every visible pipeline, including late repeats of
    // the first pipeline. Preserve first-use order without a quadratic search
    // on passes containing many different pipelines.
    let mut counts: Vec<(usize, usize)> = Vec::new();
    let mut index = HashMap::<usize, usize>::new();
    let mut minimum = label.len();
    const SMALL: usize = 16;
    for key in keys {
        let found = if counts.len() < SMALL {
            counts.iter().position(|&(k, _)| k == key)
        } else {
            index.get(&key).copied()
        };
        if let Some(i) = found {
            counts[i].1 += 1;
        } else if full || minimum < LIMIT {
            // Each new pipeline contributes at least "; NAME x1" or "; 0x0 x1".
            // More digits in the final count only move later names farther out.
            minimum += 5 + names.get(&key).map_or(3, String::len);
            let i = counts.len();
            counts.push((key, 1));
            if counts.len() == SMALL {
                index.extend(counts.iter().enumerate().map(|(i, &(k, _))| (k, i)));
            } else if counts.len() > SMALL {
                index.insert(key, i);
            }
        }
    }
    for (key, count) in counts {
        if !full && label.len() >= LIMIT {
            break;
        }
        if let Some(n) = names.get(&key) {
            let _ = write!(label, "; {n} x{count}");
        } else {
            let _ = write!(label, "; {key:#x} x{count}");
        }
    }
    label
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn capped(s: &str) -> &str {
        &s[..s.floor_char_boundary(LIMIT)]
    }

    #[test]
    fn compute_reads_only_visible_records_but_keeps_full_commit_lines() {
        for width in [0, 6, 15, 587, 588, 589, 590, 591, 592, 600, 601] {
            let names = HashMap::from([(0, format!("{}雪", "x".repeat(width)))]);
            let mut old = String::from("compute: ");
            for i in 0..1241 {
                old.push_str(&names.get(&i).cloned().unwrap_or_else(|| format!("{i:#x}")));
                if i % 2 == 0 {
                    old.push_str(&format!(" indirect{:?}; ", [u32::MAX, i as u32, 2]));
                } else {
                    old.push_str(&format!(" {i}x1x2; "));
                }
            }
            for full in [true, false] {
                let reads = &Cell::new(0);
                let label = compute(
                    &names,
                    (0..1241).map(|i| {
                        (i, move || {
                            reads.set(reads.get() + 1);
                            if i % 2 == 0 {
                                Size::Indirect([u32::MAX, i as u32, 2])
                            } else {
                                Size::Direct([i, 1, 2])
                            }
                        })
                    }),
                    full,
                );
                assert_eq!(capped(&label), capped(&old));
                if full {
                    assert_eq!(label, old);
                    assert_eq!(reads.get(), 1241);
                } else {
                    assert!(reads.get() < 50);
                    if width >= 588 {
                        assert_eq!(reads.get(), 0);
                    }
                }
            }
        }
    }

    #[test]
    fn render_preserves_late_repeats_unknown_names_and_full_labels() {
        for width in [0, 1, 17, 580, 800] {
            let names: HashMap<_, _> = (0..80)
                .map(|i| (i * 3, format!("{}雪", "x".repeat(width))))
                .collect();
            for n in [0, 1, 15, 16, 17, 99, 500] {
                let mut keys: Vec<_> = (0..n).chain((0..n).rev()).collect();
                if n != 0 {
                    keys.extend(std::iter::repeat_n(0, 2000));
                }
                let mut old = format!("render: {} draws", keys.len());
                for i in 0..n {
                    let k = names.get(&i).cloned().unwrap_or_else(|| format!("{i:#x}"));
                    old.push_str(&format!("; {k} x{}", if i == 0 { 2002 } else { 2 }));
                }
                let compact = render(&names, keys.iter().copied(), false);
                assert_eq!(capped(&compact), capped(&old));
                assert_eq!(render(&names, keys.into_iter(), true), old);
            }
        }
    }
}
