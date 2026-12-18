//! The title's memory writes on a queue the host does not order (no residency sets: the phone).
//!
//! A bottom-of-pipe value write (`Write64`, `WriteBufferImmediate`) lands on the console only
//! after all of the queue's earlier work, and the title reads such values to learn that the GPU
//! is done with something: it then frees what that work used, and hands out the pages under it at
//! another address. Here the write is a byte fill in a blit pass (so is `FillMemoryX`). Metal
//! orders a pass after the earlier passes of its command buffer only where they share a tracked
//! resource, and after earlier command buffers of the queue not at all. So before a pass with
//! fills the command buffer raises an event once its earlier passes are done and waits for it
//! (the passes after wait too), and waits for the queue's done event (`Queue`'s `.4`) to reach the
//! command buffer before it. On an ordered queue the order event and fences already do this.
//! `BAREMETAL_ORDER_FILLS=0` turns it off.
//!
//! The wait for the queue's earlier command buffers (here and before the fence signals) is off
//! unless `BAREMETAL_QUEUE_DONE_WAITS=1` ([`chained`]).

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_metal::{MTLCommandBuffer, MTLDevice, MTLEvent};

use crate::metal::Queue;

/// One submission's state: its event for waits on its own earlier passes (one event per
/// submission, whose pieces run one after the other), and whether it already waits for the
/// queue's earlier command buffers.
pub(crate) struct FillOrder {
    event: Option<Retained<ProtocolObject<dyn MTLEvent>>>,
    raised: u64,
    after_earlier: bool,
}

#[cfg(test)]
std::thread_local! {
    /// Tests: the waits on their own earlier passes that this thread's submissions encoded.
    pub(crate) static OWN_WAITS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    /// Tests: the waits on the queue's earlier command buffers.
    pub(crate) static EARLIER_WAITS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Whether an unordered queue's command buffers wait on the GPU for the one before them (before
/// their fence signals and value writes) and raise the queue's done event for the next.
/// `BAREMETAL_QUEUE_DONE_WAITS=1`; off by default. The phone's Metal already runs a queue's
/// command buffers one after another (build 2217: six queued behind a 1.15 s one had no GPU time
/// and ended just after it, signal-only ones included), so the waits ordered nothing there. And
/// its GPU watchdog counts a command buffer parked on an event wait: behind one that ran 10.4 s
/// (build 2314), the command buffers parked on these waits were failed as having caused a GPU
/// timeout (a signal-only one among them), which stops the GPU; queued without a wait, they
/// would have waited unblamed.
pub(crate) fn chained() -> bool {
    #[cfg(test)]
    if let Some(on) = CHAINED.with(|c| c.get()) {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| baremetal_core::switches::QUEUE_DONE_WAITS.on())
}

#[cfg(test)]
std::thread_local! {
    /// Tests: [`chained`] on this thread, else the switch.
    pub(crate) static CHAINED: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

impl FillOrder {
    /// `None` with `BAREMETAL_ORDER_FILLS=0`.
    pub(crate) fn new() -> Option<Self> {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let on = *ON.get_or_init(|| baremetal_core::switches::ORDER_FILLS.on());
        on.then_some(Self { event: None, raised: 0, after_earlier: false })
    }

    /// Before a pass with fills (or the re-encoded fills of refused passes). `after_passes`: the
    /// command buffer has encoded a pass before this one.
    pub(crate) fn before_fills(
        &mut self,
        dev: &ProtocolObject<dyn MTLDevice>,
        cb: &ProtocolObject<dyn MTLCommandBuffer>,
        queue: &Queue,
        after_passes: bool,
    ) {
        if after_passes {
            if self.event.is_none() {
                self.event = dev.newEvent();
                if self.event.is_none() {
                    static ONCE: std::sync::Once = std::sync::Once::new();
                    ONCE.call_once(|| {
                        tracing::warn!("metal: no event for a value write's wait on its command buffer's earlier passes; it goes unordered")
                    });
                }
            }
            if let Some(event) = &self.event {
                self.raised += 1;
                cb.encodeSignalEvent_value(event, self.raised);
                cb.encodeWaitForEvent_value(event, self.raised);
                #[cfg(test)]
                OWN_WAITS.with(|n| n.set(n.get() + 1));
            }
        }
        if !self.after_earlier && chained() {
            self.after_earlier = true;
            let before = queue.5.get();
            if before > 0 {
                cb.encodeWaitForEvent_value(ProtocolObject::from_ref(&*queue.4), before);
                crate::unaccepted::waits_on(ProtocolObject::from_ref(&*queue.4), before);
                #[cfg(test)]
                EARLIER_WAITS.with(|n| n.set(n.get() + 1));
            }
        }
    }
}
