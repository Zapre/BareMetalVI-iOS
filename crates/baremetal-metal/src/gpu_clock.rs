//! Asks the graphics driver to hold a lower clock (`BAREMETAL_GPU_CLOCK`).
//!
//! A phone's power limit decides the frame rate, and the graphics chip needs less energy for the
//! same work at a lower clock. Under this title its controller asks for the top clock nearly all
//! the time, although the chip rests for more than half of a picture. There is no public call for
//! it. The Apple driver has a private one, `newPerformanceStateAssertion:error:`, that takes the
//! levels 0 to 2 and leaves the decision to the kernel. An app without the right entitlement is
//! expected to be refused; then nothing changes and the log says so once.

/// The driver's levels. That they rise with the clock is read from the order of the names the
/// system's own tools give them, not measured.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Level {
    Low = 0,
    Mid = 1,
}

/// `BAREMETAL_GPU_CLOCK`: `low` or `mid`. Nothing, `0`, `off` or a value it does not know: the
/// driver's own choice. The top level is left out on purpose, as it can only cost energy.
pub(crate) fn asked(value: Option<&str>) -> Option<Level> {
    match value.map(str::trim) {
        Some("low") => Some(Level::Low),
        Some("mid") => Some(Level::Mid),
        _ => None,
    }
}

/// Asks once in the life of the process and holds what it gets until the process ends.
#[cfg(target_vendor = "apple")]
pub(crate) fn hold(dev: &objc2::runtime::ProtocolObject<dyn objc2_metal::MTLDevice>) {
    use objc2::rc::Retained;
    use objc2::runtime::{AnyObject, NSObjectProtocol};
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let Some(level) = asked(baremetal_core::switches::GPU_CLOCK.var().ok().as_deref()) else { return };
        if !dev.respondsToSelector(objc2::sel!(newPerformanceStateAssertion:error:)) {
            tracing::warn!(?level, "graphics clock: this driver has no such request (BAREMETAL_GPU_CLOCK)");
            return;
        }
        let mut error: Option<Retained<objc2_foundation::NSError>> = None;
        // SAFETY: the driver answers this selector. It takes a signed word and the address of an
        // error object, and returns a new object or nil, as its method signature on iOS 27 says.
        let held: Option<Retained<AnyObject>> =
            unsafe { objc2::msg_send![dev, newPerformanceStateAssertion: level as isize, error: &mut error] };
        match held {
            Some(held) => {
                // Its end gives the clock back, so it is never let go.
                let _ = Retained::into_raw(held);
                tracing::info!(?level, "graphics clock: held by the driver (BAREMETAL_GPU_CLOCK)");
            }
            None => {
                let why = error.map(|e| e.localizedDescription().to_string()).unwrap_or_default();
                tracing::warn!(?level, why, "graphics clock: refused, the driver keeps its own choice (BAREMETAL_GPU_CLOCK)");
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_two_names_ask_for_a_clock() {
        assert_eq!(asked(Some("low")), Some(Level::Low));
        assert_eq!(asked(Some(" mid ")), Some(Level::Mid));
        for off in [None, Some(""), Some("0"), Some("off"), Some("1"), Some("max"), Some("high"), Some("MID")] {
            assert_eq!(asked(off), None, "{off:?}");
        }
    }

    #[test]
    fn the_levels_are_the_ones_the_driver_takes() {
        assert_eq!((Level::Low as isize, Level::Mid as isize), (0, 1));
    }
}
