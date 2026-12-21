//! Presentation feedback from Metal. The queue can accept work long before a drawable
//! reaches the screen. A hidden, abandoned or failed drawable must never raise the rate.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

#[derive(Default)]
pub(crate) struct Display {
    shown: AtomicU64,
    discarded: AtomicU64,
    last_ns: AtomicU64,
    late: AtomicU64,
    stalled: AtomicU64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Totals {
    pub shown: u64,
    pub discarded: u64,
    pub over_50_ms: u64,
    pub over_100_ms: u64,
}

impl Display {
    pub(crate) fn note(&self, seconds: f64) {
        if !seconds.is_finite() || seconds <= 0.0 {
            self.discarded.fetch_add(1, Relaxed);
            return;
        }
        let ns = (seconds * 1e9).round() as u64;
        let prev = self.last_ns.fetch_max(ns, Relaxed);
        // A callback may arrive late. It still reports a presented drawable, but its
        // timestamp must not move the reference point backwards.
        if prev != 0 && ns.saturating_sub(prev) > 50_000_000 {
            self.late.fetch_add(1, Relaxed);
            if ns - prev > 100_000_000 {
                self.stalled.fetch_add(1, Relaxed);
            }
        }
        self.shown.fetch_add(1, Relaxed);
    }

    fn totals(&self) -> Totals {
        Totals {
            shown: self.shown.load(Relaxed),
            discarded: self.discarded.load(Relaxed),
            over_50_ms: self.late.load(Relaxed),
            over_100_ms: self.stalled.load(Relaxed),
        }
    }
}

#[cfg(target_os = "ios")]
pub(crate) static DISPLAY: Display = Display {
    shown: AtomicU64::new(0),
    discarded: AtomicU64::new(0),
    last_ns: AtomicU64::new(0),
    late: AtomicU64::new(0),
    stalled: AtomicU64::new(0),
};

#[cfg(target_os = "ios")]
pub fn totals() -> Totals {
    DISPLAY.totals()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discard_and_callback_order_do_not_inflate_stalls() {
        let d = Display::default();
        for t in [30.0, 0.0, 30.05, 30.04, 30.10, f64::NAN, 30.17, 30.38, -1.0] {
            d.note(t);
        }
        assert_eq!(d.totals(), Totals { shown: 6, discarded: 3, over_50_ms: 2, over_100_ms: 1 });
    }
}
