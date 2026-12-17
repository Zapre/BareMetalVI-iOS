//! What the host gives up under memory pressure (`baremetal_metal::pressure`): the system's
//! memory warning, or a command buffer the GPU failed for want of memory. Called from
//! `Title::keep_to_budget`, on the thread that syncs a submission, with the title locked.
//!
//! A phone ends the app when the system as a whole runs short, whatever the app's own limit, and
//! what the GPU holds for it is memory the system cannot take back. The budget keeps texture
//! copies under a ceiling; pressure asks for everything that can be made again.

use super::super::host::DescriptorBackend;
use super::super::title::Title;
use baremetal_backend::resources::PresentBackend;

impl<B: PresentBackend + DescriptorBackend> Title<B> {
    /// Gives up every texture copy that may be given up (a sampled copy filled from title memory
    /// that nothing shows or names: [`Title::evictable`]), whatever the budget, and the wraps of
    /// title pages no heap entry shows. Each is made again when a view names it next. Targets,
    /// depth and GPU-written textures hold what title memory does not and stay.
    pub(in crate::native) fn release_under_pressure(&mut self, pressure: baremetal_metal::pressure::Pressure) {
        let keys: Vec<usize> = self.textures.keys().copied().collect();
        let (mut copies, mut bytes) = (0u64, 0u64);
        for key in keys {
            let t = &self.textures[&key];
            if self.is_named(key) || !self.evictable(key, t) {
                continue;
            }
            let (host, info) = (t.host_bytes, t.info.clone());
            self.host.evict_texture(key);
            self.texture_released(key);
            // Made again when a view names it next (`Title::realize`).
            self.pending.insert(key, info);
            copies += 1;
            bytes += host;
        }
        // Textures heap entries show, idle or not, as their mip tails (`shrink.rs`): their entries
        // keep showing a texture. Those a draw or table names are made whole again then.
        let shown: Vec<(usize, u64, u64)> = self
            .textures
            .iter()
            .filter(|&(&k, _)| self.host.texture_in_use(k) && self.shrinkable(k, 0))
            .map(|(&k, t)| (k, t.host_bytes, t.used))
            .collect();
        let before = self.shrunk.len();
        let shrunk_bytes = self.shrink_to(shown, u64::MAX);
        let shrunk = self.shrunk.len().saturating_sub(before);
        let (wraps, wrap_bytes) = self.host.trim_under_pressure();
        tracing::warn!(
            "memory pressure ({} warnings from the system, {} command buffers the GPU had no memory for, {} host allocations refused): gave up {copies} texture copies ({} MiB), shrank {shrunk} shown textures to their mip tails ({} MiB) and gave up {wraps} wraps of title pages ({} MiB); {} MiB of copies stay (targets, depth, GPU-written, shown or named)",
            pressure.warnings,
            pressure.gpu_failures,
            pressure.refused_allocations,
            bytes >> 20,
            shrunk_bytes >> 20,
            wrap_bytes >> 20,
            self.budget.live >> 20,
        );
    }
}
