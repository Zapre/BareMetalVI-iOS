//! Aggregate the gate's effective arguments during the existing completion read.
//! Counts do not say whether a shader produced visible output or why a count was zero.
//! The host must never use these observations to skip a future command.
use super::Label;

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
struct Class {
    total: u64,
    empty: u64,
}

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Counts {
    classes: [Class; 3],
    batches: u64,
    empty_batches: u64,
}

impl Counts {
    #[inline]
    pub(super) fn note(&mut self, kind: &Label, ran: &[u32]) {
        // Mesh and compute consume three dimensions. A draw consumes a vertex
        // or index count and an instance count. Its offsets can be zero.
        let (class, dimensions) = match kind {
            Label::Draw { mesh: false, .. } => (0, 2),
            Label::Draw { mesh: true, .. } => (1, 3),
            _ => (2, 3),
        };
        let counts = &mut self.classes[class];
        counts.total += 1;
        counts.empty += u64::from(ran[..dimensions].contains(&0));
    }

    fn total(&self) -> u64 {
        self.classes.iter().map(|c| c.total).sum()
    }

    fn merge(&mut self, batch: Self) -> bool {
        const PERIOD: u64 = 16_384;
        if batch.total() == 0 {
            return false;
        }
        let period = self.total() / PERIOD;
        self.batches += 1;
        self.empty_batches += u64::from(batch.classes.iter().all(|c| c.total == c.empty));
        for (c, delta) in self.classes.iter_mut().zip(batch.classes) {
            c.total += delta.total;
            c.empty += delta.empty;
        }
        self.total() / PERIOD != period
    }
}

#[cfg(target_vendor = "apple")]
pub(super) fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        baremetal_core::switches::TRACE_GPU_FAILS
            .var()
            .is_ok_and(|s| s.trim() == "counts")
    })
}

#[cfg(target_vendor = "apple")]
pub(super) fn publish(batch: Counts) {
    static TOTAL: std::sync::LazyLock<std::sync::Mutex<Counts>> =
        std::sync::LazyLock::new(Default::default);
    if batch.total() == 0 {
        return;
    }
    let snapshot = {
        let mut total = TOTAL.lock().unwrap_or_else(|e| e.into_inner());
        if !total.merge(batch) {
            return;
        }
        *total
    };
    let [draw, mesh, compute] = snapshot.classes;
    tracing::info!(
        batches = snapshot.batches,
        empty_batches = snapshot.empty_batches,
        draws = draw.total,
        empty_draws = draw.empty,
        meshes = mesh.total,
        empty_meshes = mesh.empty,
        computes = compute.total,
        empty_computes = compute.empty,
        "metal: cumulative indirect gate counts"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dimensions_ignore_ordinary_draw_offsets() {
        let draw = Label::Draw {
            mesh: false,
            index: 1,
            address: 0,
        };
        let mesh = Label::Draw {
            mesh: true,
            index: 1,
            address: 0,
        };
        let mut one = Counts::default();
        for words in [[3, 1, 0, 0, 0], [4, 0, 5, 7, 0], [0, 2, 3, 4, 5]] {
            one.note(&draw, &words);
        }
        for words in [[1, 1, 1], [0, 1, 1], [1, 0, 1], [1, 1, 0]] {
            one.note(&mesh, &words);
            one.note(&Label::from("compute"), &words);
            one.note(&Label::Pipeline(5), &words);
        }
        assert_eq!(
            one.classes,
            [
                Class { total: 3, empty: 2 },
                Class { total: 4, empty: 3 },
                Class { total: 8, empty: 6 },
            ]
        );
    }

    #[test]
    fn ignore_empty_reports_and_flush_only_at_batch_boundaries() {
        let mut s = Counts::default();
        assert!(!s.merge(Counts::default()));
        let mut a = Counts::default();
        a.classes[0] = Class {
            total: 16_383,
            empty: 16_383,
        };
        assert!(!s.merge(a));
        let mut b = Counts::default();
        b.note(&Label::Pipeline(5), &[1, 1, 0]);
        b.note(&Label::Pipeline(5), &[1, 1, 1]);
        assert!(s.merge(b));
        assert!(!s.merge(b));
        assert_eq!((s.batches, s.empty_batches, s.total()), (3, 1, 16_387));
    }
}
