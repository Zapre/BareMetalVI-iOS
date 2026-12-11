//! The Metal backend's half of `BAREMETAL_TRACE_SPLIT_DRAWS` (the host cuts the passes:
//! `baremetal_gpu::native::split_draws`): a render pass that holds one draw is numbered in its
//! label, and a line with the same number says what the draw was called with, so that a
//! `[Faulted]` pass in the failure line names one draw and its arguments.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

static ON: AtomicBool = AtomicBool::new(false);
static DRAWS: AtomicU64 = AtomicU64::new(0);
/// Lines printed at most: a frame can have hundreds of such draws.
const LINES: u64 = 20_000;

/// Whether the switch is set (read once).
pub(crate) fn on() -> bool {
    static READ: std::sync::Once = std::sync::Once::new();
    READ.call_once(|| ON.store(baremetal_core::switches::TRACE_SPLIT_DRAWS.var().is_ok_and(|v| !v.trim().is_empty()), Ordering::Relaxed));
    ON.load(Ordering::Relaxed)
}

/// The first `most` dwords of an argument block, as hex.
pub(crate) fn words(bytes: &[u8], most: usize) -> String {
    let (words, _) = bytes.as_chunks::<4>();
    let mut text: Vec<String> = words.iter().take(most).map(|w| format!("{:08x}", u32::from_le_bytes(*w))).collect();
    if words.len() > most {
        text.push(format!("(+{} more)", words.len() - most));
    }
    text.join(" ")
}

/// A pass of one draw of pipeline `name`: its number, for the pass's label, and a line with
/// the call, where its indirect arguments are (a title address the GPU reads), and its root
/// arguments as the host laid them out.
pub(crate) fn single(name: &str, call: &dyn std::fmt::Debug, indirect: Option<usize>, root: &[u8]) -> u64 {
    let n = DRAWS.fetch_add(1, Ordering::Relaxed) + 1;
    if n <= LINES {
        let indirect = indirect.map_or_else(|| "direct".to_owned(), |at| format!("indirect, arguments at {at:#x}"));
        tracing::info!("split draw #{n}: {name}; {call:?}; {indirect}; root {}", words(root, 48));
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_argument_block_prints_as_dwords() {
        let bytes: Vec<u8> = (0u32..5).flat_map(|w| (w + 0x10).to_le_bytes()).collect();
        assert_eq!(words(&bytes, 8), "00000010 00000011 00000012 00000013 00000014");
        assert_eq!(words(&bytes, 2), "00000010 00000011 (+3 more)");
        // Bytes past the last whole dword are left out.
        assert_eq!(words(&bytes[..6], 8), "00000010");
        assert_eq!(words(&[], 8), "");
    }
}
