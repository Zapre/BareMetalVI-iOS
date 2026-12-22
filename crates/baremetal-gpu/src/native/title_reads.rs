//! Reading title memory without a kernel call (#704). MetricKit samples of phone runs put
//! `safe_read`'s `mach_vm_read_overwrite` (a Mach message; for more than a few pages the kernel
//! builds a VM copy of the range and moves it into the destination) at 22 to 37% of every sample
//! the host took, from the texture scanner's rounds, the probes at submission and the reads before
//! an upload; the scanner's thread showed 75 to 95% of a core in stall reports. Title memory a
//! pool shows can be copied from the pool's own mapping instead
//! ([`super::memory::PoolTable::read_mapped_plain`]): the same bytes, no kernel call.
//!
//! `BAREMETAL_PLAIN_READS` (on on iOS, else off; `0` or `off` turns it off) chooses those copies
//! for every read that pools show; and the scanner's thread runs at the utility class (the
//! efficiency cores) while `BAREMETAL_THREAD_CLASSES` is on, as the system layer's watchers do.

use super::memory::PoolTable;

/// An on/off switch whose unset (or empty) value is `ios`, and `0` or `off` is off: the rule of
/// `BAREMETAL_THREAD_CLASSES` (`baremetal_hle::thread_class`), which `BAREMETAL_PLAIN_READS` follows.
pub(super) fn on_unless_off(raw: Option<&str>, ios: bool) -> bool {
    match raw.map(str::trim) {
        None | Some("") => ios,
        Some(v) => v != "0" && !v.eq_ignore_ascii_case("off"),
    }
}

/// `BAREMETAL_PLAIN_READS` as the process starts.
pub(super) fn plain_reads_at_launch() -> bool {
    on_unless_off(baremetal_core::switches::PLAIN_READS.var().ok().as_deref(), cfg!(target_os = "ios"))
}

/// Reads `[at, at + out.len())` by copies from the pools' own mappings when plain reads are on and
/// a pool shows some of it (`memory`, else the host's table): what
/// [`PoolTable::read_mapped_with`] answers, with `fallback` for a pool without its own mapping.
/// `None`: the caller reads as it did before.
pub(super) fn read_pooled(
    memory: Option<&PoolTable>,
    at: usize,
    out: &mut [u8],
    fallback: impl FnMut(usize, &mut [u8]) -> bool,
) -> Option<bool> {
    if !super::plain_reads() {
        return None;
    }
    let read = memory.unwrap_or_else(|| super::glue::pools().as_ref()).read_mapped_plain(at, out, fallback);
    if read.is_some() {
        baremetal_metal::frame_time::count(baremetal_metal::frame_time::Metric::PlainReads, 1);
    }
    read
}

/// Run by the texture scanner's thread as it starts: the utility class while
/// `BAREMETAL_THREAD_CLASSES` is on (a round then takes longer when the cores are busy; the
/// round's reads and the probes at submission are unchanged), and one line saying how it reads.
pub(super) fn scanner_thread() {
    use baremetal_platform::thread as t;
    let raw = baremetal_core::switches::THREAD_CLASSES.var().ok();
    let classes = on_unless_off(raw.as_deref(), cfg!(target_os = "ios"));
    // `io` (`baremetal_hle::thread_class::io_of`): the default class at -15, whose page-ins are not
    // throttled as utility's are. The scanner faults pool pages in, and it stood among the
    // threads the kernel held at the world-entry freezes (1797640295).
    let io = raw.as_deref().is_some_and(|v| baremetal_core::switches::has_word(v, "io"));
    let utility = classes && !io && t::set_qos(t::QOS_CLASS_UTILITY, 0);
    let unthrottled = classes && io && t::set_qos(t::QOS_CLASS_DEFAULT, -15);
    tracing::info!(
        plain_reads = super::plain_reads(),
        utility,
        unthrottled,
        "texture scanner: reads pool memory by plain copies (BAREMETAL_PLAIN_READS), runs at the utility class, or the default class at -15 with io (BAREMETAL_THREAD_CLASSES)"
    );
}

/// Run by a thread of ours that nothing waits for as it starts: with `path` among the words of
/// `BAREMETAL_THREAD_CLASSES`, the texture scanner's class; else it keeps the default class.
pub(super) fn background_thread() {
    use baremetal_core::switches::THREAD_CLASSES;
    use baremetal_platform::thread as t;
    if THREAD_CLASSES.names("path") {
        let (qos, relative) = if THREAD_CLASSES.names("io") { (t::QOS_CLASS_DEFAULT, -15) } else { (t::QOS_CLASS_UTILITY, 0) };
        t::set_qos(qos, relative);
    }
}

#[cfg(test)]
mod tests {
    use super::on_unless_off;

    #[test]
    fn unset_follows_the_platform_and_zero_or_off_turns_it_off() {
        assert!(on_unless_off(None, true));
        assert!(!on_unless_off(None, false));
        assert!(on_unless_off(Some(" "), true));
        assert!(!on_unless_off(Some(""), false));
        for off in ["0", "off", "OFF", " 0 "] {
            assert!(!on_unless_off(Some(off), true), "{off:?}");
        }
        for on in ["1", "on", "yes"] {
            assert!(on_unless_off(Some(on), false), "{on:?}");
        }
    }
}
