//! What `bake.rs` takes from `baremetal_metal::frame_time`, where only tests build it: nothing is
//! timed or counted.

#[allow(dead_code)]
pub(super) enum Metric {
    BakeHeldChanged,
    BakeHeldMissedSegs,
    BakeHeldRace,
    BakeHeldRevalidated,
    BakeHeldScanned,
    BakeHeldSkipped,
    BakeHeldTwiceDiffers,
    BakeHeldTwiceMissed,
    BakeMemoHits,
    BakeMemoMissed,
    BakeScanFastBufs,
    BakeScanFastMismatch,
    BakeScanRawViewHits,
    BakeSkipMissed,
    EnsureFastHits,
    EnsureFastMismatch,
    EnsureFastNegHits,
    EnsureFastNonVvie,
    EnsureFastRefreshed,
    HeldHashBufferDisagreements,
    HeldHashRecordDisagreements,
    HeldRevalBufs,
    HeldRevalBytes,
    HeldRevalRecordCount,
    HeldRevalRecords,
    HeldRevalWords,
    SyncNamedEnsure,
    SyncNamedListScan,
    SyncNamedScanBufs,
    SyncNamedScanHeld,
    SyncNamedScanTables,
    SyncNamedScanTexIdx,
}

pub(super) struct Timer;

impl Timer {
    pub(super) fn new(_: Metric) -> Self {
        Self
    }
}

pub(super) fn count(_: Metric, _: u64) {}
