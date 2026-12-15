//! The title's half of [`crate::native::texture_pages`]: which pool pages only sampled textures
//! lie on, counted from every texture the title described (made, not made yet, or sharing
//! another's copy), every 256 submissions, for the host's runs of pages. With the memory trace
//! on, the count is made and said (every ten seconds at most) whether or not the switch is on: it
//! says how much of what the GPU holds the switch would let go.

use super::super::host::DescriptorBackend;
use super::super::texture_pages::TexturePages;
use super::super::title::Title;
use super::TextureInfo;
use baremetal_backend::resources::PresentBackend;

/// Submissions between counts.
const EVERY: u64 = 256;

impl<B: PresentBackend + DescriptorBackend> Title<B> {
    /// Counts the pool pages only sampled textures lie on and gives the count to the host.
    pub(super) fn count_texture_pages(&mut self) {
        let switch = crate::native::texture_pages::on();
        if !switch && super::memory_period().is_none() {
            return;
        }
        if !self.budget.serial.is_multiple_of(EVERY) {
            return;
        }
        let pools = self.host.memory();
        // Sampled: not a target, depth or a texture viewed for unordered access. One the host
        // made must also hold only what title memory does (not GPU-written).
        let sampled = |key: usize, info: &TextureInfo| {
            !info.render_target() && info.flags & (super::UNORDERED_ACCESS | super::DEPTH_STENCIL) == 0 && !self.host.ever_unordered(key)
        };
        let mut ranges = Vec::new();
        for (&key, t) in self.textures.iter() {
            if self.holds_only_memory(key, t) {
                ranges.extend(pools.pool_ranges(t.info.memory as u64, t.info.size as u64));
            }
        }
        for (&key, info) in self.pending.iter().chain(self.copies_of.iter().map(|(k, (_, info))| (k, info))) {
            if sampled(key, info) && !self.textures.contains_key(&key) {
                ranges.extend(pools.pool_ranges(info.memory as u64, info.size as u64));
            }
        }
        let pages = TexturePages::build(ranges);
        static SAID: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
        let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
        if said.is_none_or(|t| t.elapsed().as_secs() >= 10) {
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
}
