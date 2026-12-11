//! `BAREMETAL_TRACE_SPLIT_DRAWS`: each draw of a named shader runs in a render pass of its own.
//!
//! When the GPU faults in a command buffer, Metal says which encoder (pass) faulted, and the
//! failure trace prints each pass with its state and its shaders. A pass holds many draws of
//! several pipelines, so the line names the pass and not the draw. With this switch a draw
//! whose pipeline has one of the listed shaders (16-digit hashes, comma separated; `mesh` for
//! every mesh pipeline) ends the pass before it and after it: the pass that faults then holds
//! that draw alone, and the Metal backend numbers it and logs its arguments
//! (`baremetal_metal::split_trace`). Needs `BAREMETAL_TRACE_GPU_FAILS=1` for the failure line.
//!
//! The picture is the same; a frame has that many passes more, each loading and storing its
//! targets, so it is slower.

/// What the switch names.
#[derive(Debug, PartialEq, Eq, Default)]
pub(crate) struct Split {
    /// Every mesh pipeline.
    mesh: bool,
    hashes: Vec<String>,
}

impl Split {
    /// The switch's value: 16-digit hashes and `mesh`, comma separated; anything else is
    /// ignored. `None` when it names nothing.
    pub(crate) fn parse(value: &str) -> Option<Split> {
        let mut split = Split::default();
        for part in value.split(',').map(str::trim) {
            if part == "mesh" {
                split.mesh = true;
            } else if part.len() == 16 && part.bytes().all(|b| b.is_ascii_hexdigit()) {
                split.hashes.push(part.to_ascii_lowercase());
            }
        }
        (split.mesh || !split.hashes.is_empty()).then_some(split)
    }

    /// Whether a pipeline of this name (`mesh <hash>`, `vertex <hash> pixel <hash>`) is one
    /// whose draws run alone.
    pub(crate) fn names(&self, pipeline: &str) -> bool {
        self.mesh && pipeline.starts_with("mesh ") || self.hashes.iter().any(|h| pipeline.contains(h.as_str()))
    }

    /// Cuts the passes of commands `named` (whether command `k` is a draw of a named pipeline):
    /// `cut[k]`, a pass ends before command `k`, is set for each such draw and for the command
    /// after it. Returns how many draws run alone.
    pub(crate) fn cut(cut: &mut [bool], named: impl Fn(usize) -> bool) -> usize {
        let mut alone = 0;
        for k in 0..cut.len() {
            if named(k) {
                alone += 1;
                cut[k] = true;
                if let Some(next) = cut.get_mut(k + 1) {
                    *next = true;
                }
            }
        }
        alone
    }
}

/// What the switch names (read once).
#[cfg(target_vendor = "apple")]
pub(super) fn asked() -> Option<&'static Split> {
    static SPLIT: std::sync::OnceLock<Option<Split>> = std::sync::OnceLock::new();
    SPLIT
        .get_or_init(|| {
            let split = Split::parse(&baremetal_core::switches::TRACE_SPLIT_DRAWS.var().ok()?);
            if let Some(s) = &split {
                tracing::info!(every_mesh_pipeline = s.mesh, shaders = ?s.hashes, "BAREMETAL_TRACE_SPLIT_DRAWS: each draw of these runs in a render pass of its own");
            }
            split
        })
        .as_ref()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch_names_shaders_or_every_mesh_pipeline() {
        let split = Split::parse(" 321D411B20A35EF9, mesh ,nonsense,1234").unwrap();
        assert!(split.names("mesh 910b4be059bfb28f"));
        assert!(split.names("vertex 321d411b20a35ef9 pixel 4a399c417a239bc8"));
        assert!(!split.names("vertex 5d627391703fcb4c pixel 4a399c417a239bc8"));
        let one = Split::parse("fe660f2d6d57de76").unwrap();
        assert!(one.names("mesh fe660f2d6d57de76") && !one.names("mesh 903776ba469c8bac"));
        assert_eq!(Split::parse(""), None);
        assert_eq!(Split::parse("meshes,123"), None);
    }

    #[test]
    fn a_named_draw_gets_a_pass_of_its_own() {
        // Six commands in one pass; the second and the last are draws of a named pipeline.
        let mut cut = [false; 6];
        assert_eq!(Split::cut(&mut cut, |k| k == 1 || k == 5), 2);
        // Passes: [0], [1], [2, 3, 4], [5].
        assert_eq!(cut, [false, true, true, false, false, true]);
        // Two named draws in a row are two passes; cuts already there stay.
        let mut cut = [true, false, false, false];
        assert_eq!(Split::cut(&mut cut, |k| k == 1 || k == 2), 2);
        assert_eq!(cut, [true, true, true, true]);
        let mut cut = [false; 3];
        assert_eq!(Split::cut(&mut cut, |_| false), 0);
        assert_eq!(cut, [false; 3]);
    }
}
