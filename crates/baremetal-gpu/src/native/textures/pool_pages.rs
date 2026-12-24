//! The title's half of [`crate::native::texture_pages`]: which pool pages only sampled textures
//! lie on, counted from every texture the title described (made, not made yet, or sharing
//! another's copy), every 256 submissions, for the host's runs of pages. With the memory trace
//! on and the switch off, the count is made only to be said, with that trace's period: it says how
//! much of what the GPU holds the switch would let go. (It goes through every texture on the submit
//! thread: 45 ms in one piece in town on the phone, made every 256 submissions also when the trace's
//! period was a day.)

use super::super::host::DescriptorBackend;
use super::super::texture_pages::{self, TexturePages};
use super::super::title::Title;
use super::TextureInfo;
use baremetal_backend::resources::PresentBackend;
use std::time::Duration;

/// Submissions between counts.
const EVERY: u64 = 256;
/// The least time between two lines of the log.
const SAY: Duration = Duration::from_secs(10);

/// Whether to count now, and whether to say it: `trace` is the memory trace's period, `since` the time since the
/// count was last said.
fn due(switch: bool, trace: Option<Duration>, since: Option<Duration>) -> (bool, bool) {
    let every = if switch { Some(SAY) } else { trace.map(|p| p.max(SAY)) };
    let say = every.is_some_and(|every| since.is_none_or(|t| t >= every));
    (switch || say, say)
}

impl<B: PresentBackend + DescriptorBackend> Title<B> {
    /// Counts the pool pages only sampled textures lie on and gives the count to the host.
    pub(super) fn count_texture_pages(&mut self) {
        let switch = texture_pages::on();
        let trace = baremetal_core::trace_counters::memory_trace_period();
        if !switch && trace.is_none() {
            return;
        }
        if !self.budget.serial.is_multiple_of(EVERY) {
            return;
        }
        static SAID: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
        let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
        let (count, say) = due(switch, trace, said.map(|t| t.elapsed()));
        if !count {
            return;
        }
        let pages = self.texture_pages_now(texture_pages::owned());
        if say {
            *said = Some(std::time::Instant::now());
            let (_, runs) = self.host.texture_pages_bytes();
            tracing::info!(
                texture_mib = pages.bytes >> 20,
                runs_mib = runs >> 20,
                switch,
                "memory by kind: pool pages under sampled textures only, which the GPU reads through host copies, and the bytes of the runs of pages the GPU holds (BAREMETAL_POOL_TEXTURE_PAGES=1 gives the first no view)"
            );
        }
        self.host.set_texture_pages(pages);
    }

    /// The count; `owned`: without the textures whose memory the title gave to something else
    /// ([`texture_pages::Owners`]).
    fn texture_pages_now(&mut self, owned: bool) -> TexturePages {
        let pools = self.host.memory();
        // Sampled: not a target, depth or a texture viewed for unordered access. One the host
        // made must also hold only what title memory does (not GPU-written).
        let sampled = |key: usize, info: &TextureInfo| {
            !info.render_target() && info.flags & (super::UNORDERED_ACCESS | super::DEPTH_STENCIL) == 0 && !self.host.ever_unordered(key)
        };
        let mut owners = std::mem::take(&mut self.texture_owners);
        owners.begin();
        let mut ranges = Vec::new();
        let mut add = |key: usize, info: &TextureInfo, named: (u64, u64)| {
            let memory = (info.memory as u64, info.size as u64);
            let under = pools.pool_ranges(memory.0, memory.1);
            let owns = owners.owns(key, memory, &under, named);
            if owns || !owned {
                ranges.extend(under);
            }
        };
        for (&key, t) in self.textures.iter() {
            if self.holds_only_memory(key, t) {
                add(key, &t.info, (t.used, t.last_named_epoch));
            }
        }
        // One that shares another's copy is named with it; one not made yet was never named.
        let shared = self.copies_of.iter().map(|(k, (owner, info))| (k, info, self.textures.get(owner).map_or((0, 0), |t| (t.used, t.last_named_epoch))));
        for (&key, info, named) in self.pending.iter().map(|(k, info)| (k, info, (0, 0))).chain(shared) {
            if sampled(key, info) && !self.textures.contains_key(&key) {
                add(key, info, named);
            }
        }
        owners.end();
        self.texture_owners = owners;
        TexturePages::build(ranges)
    }
}

#[cfg(test)]
mod tests {
    use super::super::*;
    use super::due;
    use crate::native::host::mirror_tests::Recording;
    use crate::native::memory::{PoolInfo, PoolObserver};
    use baremetal_formats::texture::{Desc, Swizzle};

    const PAGE: usize = 65536;
    const VA: usize = 0x75_0000_0000;

    /// With the switch off the count is only for the log, so it is not made when nothing is said.
    #[test]
    fn a_count_only_for_the_log_is_made_when_it_is_said() {
        let s = |n| Some(std::time::Duration::from_secs(n));
        assert_eq!(due(false, None, None), (false, false), "no trace");
        assert_eq!(due(false, s(86400), None), (true, true), "once at the start");
        assert_eq!(due(false, s(86400), s(3600)), (false, false), "a day is a day");
        assert_eq!(due(false, s(60), s(60)), (true, true));
        assert_eq!(due(false, s(1), s(9)), (false, false), "ten seconds at the least");
        assert_eq!(due(true, None, s(1)), (true, false), "the switch needs every count");
        assert_eq!(due(true, s(86400), s(10)), (true, true));
    }

    /// The title lets a texture go without a word and maps a model at the same addresses: the
    /// model's pages are not the texture's. With them counted, shaders that look the model up by
    /// address read zeros for as long as the texture's copy is kept (walls missing on the phone).
    #[test]
    fn a_model_in_a_gone_textures_addresses_is_not_counted_as_the_texture() {
        let layout = Layout::new(&Desc {
            dimension: Dimension::Tex2d, width: 1024, height: 1024, depth: 1, mips: 1, element_bytes: 16,
            block: 4, samples: 1, swizzle: Swizzle::SW_64KB_S,
        }).unwrap();
        let info = TextureInfo {
            dimension: Dimension::Tex2d, format: 78, width: 1024, height: 1024, depth_or_layers: 1,
            flags: 0, memory: VA as *const _, size: layout.size as usize, layout,
        };
        let size = info.size;
        let pages = (size / PAGE) as u64;
        assert!(pages >= 8);
        let pool = PoolInfo { id: 20, base: 0x40_0000_0000, len: 1024 * PAGE, memory_entry: None };
        let pools = Arc::new(PoolTable::default());
        pools.pool_created(&pool);
        pools.mapped(VA, size, &pool, 0);
        let mut t = Title::new(Recording::default(), pools.clone());
        const KEY: usize = 1 << 63 | 0x51f00;
        t.texture_created(KEY, info);
        assert!(t.realize(KEY));
        let texture = t.texture_pages_now(true);
        assert_eq!(texture.bytes, pages * PAGE as u64);
        assert!(texture.has(20, 0));

        pools.unmapped(VA, size);
        pools.mapped(VA, size, &pool, 512 * PAGE);
        assert!(t.texture_pages_now(false).has(20, 512), "the switch off: as before, the model's page is taken for the texture's");
        for _ in 0..3 {
            assert_eq!(t.texture_pages_now(true).bytes, 0, "the model's pages have a view");
        }
        // A texture that only moved counts again once work names it.
        t.budget.serial += 1;
        t.texture_of(KEY).unwrap();
        assert!(t.texture_pages_now(true).has(20, 512));
    }
}
