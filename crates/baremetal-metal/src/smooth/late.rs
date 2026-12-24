//! The late turn of `BAREMETAL_SMOOTH=<rate>:<behind>:turn` on the GPU: the draw that puts a picture
//! on the screen reads it through three rows ([`baremetal_backend::smooth::turn`], which has the
//! reasons and the mathematics). No pass of its own, and the interface is not turned.

use super::late_shader::{SOURCE, words};
use super::*;
use baremetal_backend::smooth::board::Next;
use baremetal_backend::smooth::turn::{self, Late as Asked};
use std::time::Duration;

/// A line for the log this often.
const SAY: Duration = Duration::from_secs(5);

type Drawing = Retained<ProtocolObject<dyn MTLRenderPipelineState>>;

/// What turns the pictures as they are drawn.
pub(super) struct Turner {
    library: Library,
    drawings: Vec<(MTLPixelFormat, Drawing)>,
    said: Instant,
}

/// No picture is turned from now on, and none is drawn again for the stick: the smoothing goes on as
/// without the switch's third word.
fn give_up(error: &str) {
    turn::stop();
    tracing::error!(%error, "smooth: turn: off, pictures are shown as without it");
}

impl Turner {
    /// `None`: not asked for, or the device does not take the source or a drawing into `format`
    /// (said in the log): pictures are shown as without it. All of it is made now, not with the
    /// first picture turned.
    pub(super) fn new(
        dev: &ProtocolObject<dyn MTLDevice>,
        asked: Asked,
        format: MTLPixelFormat,
    ) -> Option<Turner> {
        if asked == Asked::Off {
            return None;
        }
        let library = dev.newLibraryWithSource_options_error(&NSString::from_str(SOURCE), None);
        let made = library.map_err(|e| e.localizedDescription().to_string());
        let made = made.and_then(|library| {
            let mut turner = Turner {
                library,
                drawings: Vec::new(),
                said: Instant::now(),
            };
            turner.drawing(dev, format).map(|_| turner)
        });
        match made {
            Ok(turner) => {
                tracing::info!(?asked, "smooth: turn: ready (Watch turns nothing)");
                Some(turner)
            }
            Err(error) => {
                give_up(&error);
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
                give_up(&error);
                return false;
            }
        };
        let words = words(planes, &lead.rows);
        e.setRenderPipelineState(&state);
        // SAFETY: the 64 bytes of `words`, copied before the call returns.
        unsafe {
            let bytes = NonNull::from(&words).cast();
            e.setFragmentBytes_length_atIndex(bytes, size_of_val(&words), 0);
        }
        true
    }
}
