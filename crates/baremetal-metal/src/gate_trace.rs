//! Gate readback for GPU diagnostics. Keep warnings for oversized records even
//! when a successful command buffer needs no description.
use std::collections::BTreeMap;
use std::fmt::Write;
use std::sync::Mutex;

#[cfg(any(target_vendor = "apple", test))]
mod counts;

/// Each gate writes at most five words twice, first the arguments it ran,
/// then the ones the title requested.
pub(crate) const GATE_STRIDE: usize = 40;
// Keep the metadata needed to print an indirect command. A successful
// command buffer normally has no report. Avoid allocating its draw labels
// or copying short compute names into separate heap allocations.
pub(crate) enum Label {
    Draw {
        mesh: bool,
        index: usize,
        address: usize,
    },
    Pipeline(usize),
    Inline {
        bytes: [u8; 30],
        len: u8,
    },
    Text(Box<str>),
}

impl From<&str> for Label {
    fn from(s: &str) -> Self {
        let mut bytes = [0; 30];
        if s.len() > bytes.len() {
            return Self::Text(s.into());
        }
        bytes[..s.len()].copy_from_slice(s.as_bytes());
        Self::Inline {
            bytes,
            len: s.len() as u8,
        }
    }
}

impl std::fmt::Display for Label {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Draw {
                mesh,
                index,
                address,
            } => {
                let kind = if *mesh { "mesh draw" } else { "draw" };
                write!(f, "{kind} {index} (record at {address:#x})")
            }
            Self::Pipeline(key) => write!(f, "{key:#x}"),
            Self::Inline { bytes, len } => {
                let s =
                    std::str::from_utf8(&bytes[..*len as usize]).map_err(|_| std::fmt::Error)?;
                f.write_str(s)
            }
            Self::Text(s) => f.write_str(s),
        }
    }
}

pub(crate) type Records = Vec<(Label, usize, usize)>;

pub(crate) enum Status {
    InFlight,
    Complete { details: bool },
}

pub(crate) struct Gates {
    pending: Mutex<BTreeMap<u64, Records>>,
    seen: Mutex<Vec<String>>,
}

impl Gates {
    pub(crate) const fn new() -> Self {
        Self {
            pending: Mutex::new(BTreeMap::new()),
            seen: Mutex::new(Vec::new()),
        }
    }

    pub(crate) fn insert(&self, serial: u64, records: Records) {
        self.pending.lock().unwrap().insert(serial, records);
    }

    pub(crate) fn report(
        &self,
        serial: u64,
        status: Status,
        read: impl FnMut(usize, &mut [u32]),
        warn: impl FnMut(&str, &[u32]),
    ) -> String {
        #[cfg(target_vendor = "apple")]
        if matches!(status, Status::Complete { details: false }) && counts::enabled() {
            let mut batch = counts::Counts::default();
            let report = self.report_with(serial, status, read, warn, |label, ran| batch.note(label, ran));
            counts::publish(batch);
            return report;
        }
        self.report_with(serial, status, read, warn, |_, _| {})
    }

    fn report_with(
        &self,
        serial: u64,
        status: Status,
        mut read: impl FnMut(usize, &mut [u32]),
        mut warn: impl FnMut(&str, &[u32]),
        mut observe: impl FnMut(&Label, &[u32]),
    ) -> String {
        let mut out = String::new();
        let mut scan = |records: &Records, details: bool| {
            for (name, at, words) in records {
                let mut buf = [0; GATE_STRIDE / 4];
                let data = &mut buf[..2 * words];
                read(*at, data);
                let (ran, asked) = data.split_at(*words);
                if details {
                    let _ = write!(out, " | gpu read {name} {asked:?}");
                } else {
                    observe(name, ran);
                }
                if oversized(asked) && ran.iter().all(|&v| v == 0) {
                    let name = name.to_string();
                    let mut seen = self.seen.lock().unwrap();
                    if seen.iter().filter(|n| **n == name).count() < 4 {
                        seen.push(name.clone());
                        warn(&name, asked);
                    }
                }
            }
        };
        match status {
            Status::Complete { details } => {
                // The completion handler still owns the gate buffers. Let other
                // submissions insert their records before we start the scan.
                let records = self.pending.lock().unwrap().remove(&serial);
                if let Some(records) = records {
                    scan(&records, details);
                }
            }
            Status::InFlight => {
                // Keep the lock across all reads. Completion must remove these
                // records before it can return and Metal can free the buffers.
                let pending = self.pending.lock().unwrap();
                if let Some(records) = pending.get(&serial) {
                    scan(records, true);
                }
            }
        }
        out
    }
}

fn oversized(asked: &[u32]) -> bool {
    if asked.len() == 3 {
        u128::from(asked[0]) * u128::from(asked[1]) * u128::from(asked[2]) > 1 << 22
    } else {
        asked[1] > 1 << 20 || u64::from(asked[0]) * u64::from(asked[1]) > 1 << 26
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aggregate_only_the_effective_words_of_ordinary_completions_once() {
        let gates = Gates::new();
        let mut seen = Vec::new();
        let mut reads = 0;
        for serial in [7, 8] {
            gates.insert(serial, vec![(Label::Pipeline(4), 0, 3)]);
            for status in [
                Status::InFlight,
                Status::Complete { details: serial == 8 },
                Status::Complete { details: false },
            ] {
                let _ = gates.report_with(
                    serial,
                    status,
                    |_, data| {
                        reads += 1;
                        data.copy_from_slice(&[0, 0, 0, 12, 2, 1]);
                    },
                    |_, _| panic!("small request must not warn"),
                    |_, ran| seen.push(ran.to_vec()),
                );
            }
        }
        assert_eq!(reads, 4);
        assert_eq!(seen, [vec![0, 0, 0]]);
    }

    #[test]
    fn deferred_labels_keep_exact_names_and_survive_pipeline_reuse() {
        for n in [
            "",
            "compute 0123456789abcdef",
            &"a".repeat(30),
            &"b".repeat(31),
            &"🎬".repeat(7),
            &"🍎".repeat(9),
            "inside\0text",
        ] {
            let mut source = n.to_owned();
            let label = Label::from(source.as_str());
            source.clear();
            assert_eq!(label.to_string(), n);
        }
        let gates = Gates::new();
        let addr = usize::MAX;
        gates.insert(
            7,
            vec![
                (
                    Label::Draw {
                        mesh: true,
                        index: 12,
                        address: addr,
                    },
                    0,
                    3,
                ),
                (
                    Label::Draw {
                        mesh: false,
                        index: 6,
                        address: 0,
                    },
                    1,
                    4,
                ),
                (Label::Pipeline(15), 2, 3),
            ],
        );
        let mut seen = Vec::new();
        let text = gates.report(
            7,
            Status::Complete { details: true },
            |i, buf| {
                let n = buf.len() / 2;
                buf[..n].fill(0);
                buf[n..].fill(if i == 1 { u32::MAX } else { 1 });
            },
            |name, _| seen.push(name.to_owned()),
        );
        assert_eq!(seen, ["draw 6 (record at 0x0)"]);
        let wide = [u32::MAX; 4];
        assert_eq!(
            text,
            format!(
                " | gpu read mesh draw 12 (record at {addr:#x}) [1, 1, 1] | gpu read draw 6 (record at 0x0) {wide:?} | gpu read 0xf [1, 1, 1]"
            )
        );
    }

    #[test]
    fn reads_only_the_requested_words_with_the_required_lifetime() {
        let gates = Gates::new();
        let data = [
            [1, 2, 3, 4, 5, 6, 0, 0, 0, 0],
            [1, 2, 3, 4, 5, 6, 7, 8, 0, 0],
            [1, 2, 3, 4, 5, 6, 7, 8, 9, 10],
        ];
        let expected =
            " | gpu read a [4, 5, 6] | gpu read b [5, 6, 7, 8] | gpu read c [6, 7, 8, 9, 10]";
        for details in [true, false] {
            gates.insert(
                5,
                vec![("a".into(), 0, 3), ("b".into(), 1, 4), ("c".into(), 2, 5)],
            );
            let check = |status, held| {
                let mut count = 0;
                let text = gates.report(
                    5,
                    status,
                    |index, dst| {
                        assert_eq!(gates.pending.try_lock().is_err(), held);
                        assert_eq!(dst.len(), (index + 3) * 2);
                        dst.copy_from_slice(&data[index][..dst.len()]);
                        count += 1;
                    },
                    |_, _| panic!("unexpected warning"),
                );
                (text, count)
            };
            assert_eq!(check(Status::InFlight, true), (expected.into(), 3));
            let wanted = if details { expected } else { "" };
            let (text, count) = check(Status::Complete { details }, false);
            assert_eq!((text.as_str(), count), (wanted, 3));
            if !details {
                assert_eq!(text.capacity(), 0);
            }
            assert_eq!(check(Status::InFlight, true), (String::new(), 0));
            assert_eq!(
                check(Status::Complete { details }, false),
                (String::new(), 0)
            );
        }
    }

    #[test]
    fn completed_gates_preserve_the_warning_rule_for_every_width() {
        let max = u32::MAX;
        let mut cases = vec![
            (vec![1 << 21, 2, 1], false),
            (vec![(1 << 22) + 1, 1, 1], true),
            (vec![1 << 10, 1 << 10, 5], true),
            (vec![max, max, 0], false),
            (vec![max, max, max], true),
        ];
        for width in [4, 5] {
            for (x, y, past) in [
                (0, 1 << 20, false),
                (0, (1 << 20) + 1, true),
                (64, 1 << 20, false),
                (65, 1 << 20, true),
                (1 << 26, 1, false),
                ((1 << 26) + 1, 1, true),
                (max, 0, false),
                (max, max, true),
            ] {
                let mut args = vec![max; width];
                args[..2].copy_from_slice(&[x, y]);
                cases.push((args, past));
            }
        }
        for (asked, past) in cases {
            let n = asked.len();
            for ran in 0..=n {
                for details in [false, true] {
                    let gates = Gates::new();
                    gates.insert(1, vec![("pipe".into(), 0, n)]);
                    let mut warns = 0;
                    let out = gates.report(
                        1,
                        Status::Complete { details },
                        |_, dst| {
                            dst[..n].fill(0);
                            if ran < n {
                                dst[ran] = 1;
                            }
                            dst[n..].copy_from_slice(&asked);
                        },
                        |name, got| {
                            assert_eq!(name, "pipe");
                            assert_eq!(got, asked);
                            warns += 1;
                        },
                    );
                    assert_eq!(warns, usize::from(past && ran == n));
                    assert_eq!(!out.is_empty(), details);
                }
            }
        }
    }

    #[test]
    fn four_warnings_per_name_are_shared_across_all_reports() {
        let gates = Gates::new();
        let mut warnings = Vec::new();
        for id in 0..4 {
            gates.insert(id, vec![("a".into(), 0, 3), ("b".into(), 0, 5)]);
            for status in [
                Status::InFlight,
                Status::Complete {
                    details: id % 2 == 0,
                },
            ] {
                gates.report(
                    id,
                    status,
                    |_, dst| {
                        let n = dst.len() / 2;
                        dst[..n].fill(0);
                        dst[n..].fill(u32::MAX);
                    },
                    |name, _| warnings.push(name.to_owned()),
                );
            }
        }
        assert_eq!(warnings, ["a", "b", "a", "b", "a", "b", "a", "b"]);
    }
}
