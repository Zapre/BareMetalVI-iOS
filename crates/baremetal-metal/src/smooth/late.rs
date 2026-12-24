//! The late turn of `BAREMETAL_SMOOTH=<rate>:<behind>:turn` on the GPU: the draw that puts a picture
//! on the screen reads it through three rows ([`baremetal_backend::smooth::turn`], which has the
//! reasons and the mathematics). No pass of its own, and the interface is not turned.

use super::*;
use baremetal_backend::smooth::board::Next;
use baremetal_backend::smooth::turn::{self, Late as Asked, Lead};
use std::time::Duration;

/// Metal source: `turn::read_at` and `turn::taps`, step by step the same.
pub const SOURCE: &str = r#"
#include <metal_stdlib>
using namespace metal;

struct LateCorner {
    float4 position [[position]];
    float2 uv;
};

struct Late {
    float4 planes;
    float4 rows[3];
};

constant int TAPS = 5;
constant float SPREAD = 0.35;

vertex LateCorner late_vertex(uint i [[vertex_id]]) {
    float2 p = float2(float((i << 1) & 2), float(i & 2));
    LateCorner o;
    o.position = float4(p.x * 2.0 - 1.0, p.y * 2.0 - 1.0, 0.0, 1.0);
    o.uv = float2(p.x, 1.0 - p.y);
    return o;
}

static float late_fold(float x) {
    x = x < 0.0 ? -x : x;
    x = x > 1.0 ? 2.0 - x : x;
    return clamp(x, 0.0f, 1.0f);
}

static float late_row(float4 row, float2 uv) {
    return row.x * uv.x + row.y * uv.y + row.z;
}

/// The title's picture as a camera turned by `late.rows` sees it, and the title's interface over
/// it as it is (`late.planes.x`: there is one).
fragment float4 late_fragment(LateCorner in [[stage_in]],
                              texture2d<float> picture [[texture(0)]],
                              texture2d<float> overlay [[texture(1)]],
                              constant Late &late [[buffer(0)]]) {
    constexpr sampler mixed(filter::linear, address::clamp_to_edge);
    float2 uv = in.uv;
    float w = late_row(late.rows[2], uv);
    float2 q = uv;
    if (w > 1.0e-4) {
        q = float2(late_row(late.rows[0], uv) / w, late_row(late.rows[1], uv) / w);
    }
    float2 beyond = float2(max(max(-q.x, q.x - 1.0f), 0.0f), max(max(-q.y, q.y - 1.0f), 0.0f));
    float4 colour;
    if (beyond.x + beyond.y <= 0.0) {
        colour = picture.sample(mixed, q);
    } else {
        colour = float4(0.0);
        for (int i = 0; i < TAPS; i++) {
            float step = (float(i) - float(TAPS / 2)) * SPREAD;
            float2 at = float2(late_fold(q.x + step * beyond.x), late_fold(q.y + step * beyond.y));
            colour += picture.sample(mixed, at);
        }
        colour = colour / float(TAPS);
    }
    if (late.planes.x > 0.5) {
        float4 over = overlay.sample(mixed, uv);
        colour = colour + (over - colour) * over.w;
    }
    return float4(colour.x, colour.y, colour.z, 1.0);
}
"#;

/// A line for the log this often.
const SAY: Duration = Duration::from_secs(5);

type Drawing = Retained<ProtocolObject<dyn MTLRenderPipelineState>>;

/// What turns the pictures as they are drawn.
pub(super) struct Turner {
    library: Library,
    drawings: Vec<(MTLPixelFormat, Drawing)>,
    said: Instant,
    complained: bool,
}

/// What the fragment function is given: `Late` of the source.
fn words(planes: [f32; 4], lead: &Lead) -> [f32; 16] {
    let mut words = [0.0; 16];
    words[..4].copy_from_slice(&planes);
    for (to, row) in words[4..].chunks_exact_mut(4).zip(lead.rows) {
        to[..3].copy_from_slice(&row);
    }
    words
}

impl Turner {
    /// `None`: not asked for, or the device does not take the source (said in the log): pictures
    /// are drawn as without it.
    pub(super) fn new(dev: &ProtocolObject<dyn MTLDevice>, asked: Asked) -> Option<Turner> {
        if asked == Asked::Off {
            return None;
        }
        let library = dev.newLibraryWithSource_options_error(&NSString::from_str(SOURCE), None);
        match library {
            Ok(library) => {
                tracing::info!(?asked, "smooth: turn: pictures follow the stick");
                Some(Turner {
                    library,
                    drawings: Vec::new(),
                    said: Instant::now(),
                    complained: false,
                })
            }
            Err(e) => {
                let error = e.localizedDescription().to_string();
                tracing::error!(%error, "smooth: turn: off");
                None
            }
        }
    }

    fn drawing(
        &mut self,
        dev: &ProtocolObject<dyn MTLDevice>,
        format: MTLPixelFormat,
    ) -> Result<Drawing, String> {
        if let Some((_, made)) = self.drawings.iter().find(|d| d.0 == format) {
            return Ok(made.clone());
        }
        let function = |name: &str| {
            self.library
                .newFunctionWithName(&NSString::from_str(name))
                .ok_or_else(|| format!("no {name}"))
        };
        let d = MTLRenderPipelineDescriptor::new();
        d.setVertexFunction(Some(&*function("late_vertex")?));
        d.setFragmentFunction(Some(&*function("late_fragment")?));
        // SAFETY: colour attachment 0 always exists.
        unsafe { d.colorAttachments().objectAtIndexedSubscript(0) }.setPixelFormat(format);
        let made = dev.newRenderPipelineStateWithDescriptor_error(&d);
        let made = made.map_err(|e| e.localizedDescription().to_string())?;
        self.drawings.push((format, made.clone()));
        Ok(made)
    }

    /// Sets `e` up to draw `next` turned, with the textures the presenter has bound and its
    /// `planes`. `false`: this picture is drawn as it is, and nothing of `e` was changed.
    pub(super) fn set<S>(
        &mut self,
        dev: &ProtocolObject<dyn MTLDevice>,
        e: &ProtocolObject<dyn MTLRenderCommandEncoder>,
        format: MTLPixelFormat,
        next: &Next<S>,
        planes: [f32; 4],
    ) -> bool {
        if self.said.elapsed() >= SAY {
            self.said = Instant::now();
            if let Some(s) = turn::said() {
                tracing::info!(
                    believed = s.believed,
                    explained = s.explains,
                    read_before_ms = s.read_before_ms,
                    full_deg_s = s.full_deg_s,
                    pictures = s.pictures,
                    turned = s.turned,
                    mean_deg = s.mean_deg,
                    most_deg = s.most_deg,
                    title_ahead_deg = s.ahead_deg,
                    off_deg = s.off_deg,
                    beyond = s.beyond,
                    "smooth: turn"
                );
            }
        }
        let Some(lead) = turn::lead(next.shown.number, next.shown.ahead) else {
            return false;
        };
        let state = match self.drawing(dev, format) {
            Ok(state) => state,
            Err(error) => {
                if !std::mem::replace(&mut self.complained, true) {
                    tracing::error!(%error, "smooth: turn: a picture was not turned (said once)");
                }
                return false;
            }
        };
        let words = words(planes, &lead);
        e.setRenderPipelineState(&state);
        // SAFETY: the 64 bytes of `words`, copied before the call returns.
        unsafe {
            let bytes = NonNull::from(&words).cast();
            e.setFragmentBytes_length_atIndex(bytes, size_of_val(&words), 0);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The numbers go where the source's `Late` has them.
    #[test]
    fn the_rows_follow_the_planes_four_by_four() {
        let lead = Lead {
            rows: [[1.0, 2.0, 3.0], [4.0, 5.0, 6.0], [7.0, 8.0, 9.0]],
            by: [0.0; 2],
        };
        let w = words([1.0, 0.0, 0.0, 0.0], &lead);
        assert_eq!(w[..4], [1.0, 0.0, 0.0, 0.0]);
        assert_eq!(w[4..8], [1.0, 2.0, 3.0, 0.0]);
        assert_eq!(w[12..], [7.0, 8.0, 9.0, 0.0]);
    }
}
