//! `BAREMETAL_SMOOTH`: the title's depth and motion planes, copied where its upscaler has just read
//! them, in the order of its queue (`crate::smooth` carries the finished picture with them).

use super::*;

impl Metal {
    /// Encodes the copies into `cb` (no encoder open on it).
    pub(super) fn encode_planes(
        &self,
        cb: &ProtocolObject<dyn MTLCommandBuffer>,
        pass: &PlanesPass<Rc<Texture>>,
        order: Option<&Order<'_>>,
    ) {
        let Some((hub, e)) = crate::smooth::hub().zip(cb.blitCommandEncoder()) else {
            return;
        };
        let e = Encoding::new(e);
        if let Some(order) = order {
            order.wait_blit(&e);
        }
        hub.keep_planes(
            &self.dev,
            &e,
            pass.number,
            [&pass.motion.tex, &pass.depth.tex],
            pass.size,
        );
        if let Some(order) = order {
            order.update_blit(&e);
        }
        e.end();
    }
}
