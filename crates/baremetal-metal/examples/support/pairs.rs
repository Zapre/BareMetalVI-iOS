//! What a pipeline asks to be converted beyond each of its shaders' plain translation: its vertex
//! shader for rectangle lists, and its vertex shader widened to write what its pixel shader reads
//! (`baremetal_gpu`'s `native::glue::guess`, which this mirrors). A phone finds these one at a
//! time, each at the first draw that needs it; from the pairs a log names they are made ahead.

use std::collections::{BTreeSet, HashMap};

use baremetal_shader::emit::{HostShader, Options, translate_fitted, translate_with};
use baremetal_shader::{Container, FourCC};

/// The indices of the parameters named `want` in a translated shader's `ISG1` or `OSG1`, as a
/// mask (`baremetal_gpu`'s `native::state::named`).
fn named(dxil: &[u8], fourcc: FourCC, want: &[u8]) -> u64 {
    let Some(part) = Container::parse(dxil).ok().and_then(|c| c.part(fourcc).map(|p| p.data.to_vec())) else {
        return 0;
    };
    let word = |at: usize| part.get(at..at + 4).map_or(0, |w| u32::from_le_bytes(w.try_into().unwrap()));
    let mut mask = 0;
    for i in 0..word(0) as usize {
        let at = 8 + 32 * i;
        let name = part.get(word(at + 4) as usize..).and_then(|t| t.split(|&b| b == 0).next()).unwrap_or(&[]);
        if name == want && word(at + 12) == 0 && word(at + 8) < 64 {
            mask |= 1u64 << word(at + 8);
        }
    }
    mask
}

fn is_hash(word: &str) -> bool {
    word.len() == 16 && word.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The `(vertex, pixel)` container hashes a run log names: a refusal's
/// `vertex <hash> pixel <hash>`, and the two `first bind` lines of one pipeline. A file of
/// `vertex <hash> pixel <hash>` lines reads the same way.
pub fn pairs(log: &str) -> BTreeSet<(String, String)> {
    let mut out = BTreeSet::new();
    let mut bound: HashMap<String, String> = HashMap::new();
    for line in log.lines() {
        let words: Vec<&str> =
            line.split(|c: char| c.is_whitespace() || c == '"' || c == '=').filter(|w| !w.is_empty()).collect();
        let after = |key: &str| words.iter().position(|w| *w == key).and_then(|i| words.get(i + 1)).copied();
        if let Some(i) = words.iter().position(|w| *w == "vertex")
            && let [v, "pixel", p, ..] = words[i + 1..]
            && is_hash(v)
            && is_hash(p)
        {
            out.insert((v.to_owned(), p.to_owned()));
        }
        if !line.contains("first bind") {
            continue;
        }
        let (Some(pipeline), Some(stage), Some(hash)) = (after("pipeline"), after("stage"), after("hash")) else { continue };
        if !is_hash(hash) {
            continue;
        }
        match stage {
            "vertex" => drop(bound.insert(pipeline.to_owned(), hash.to_owned())),
            "pixel" => {
                if let Some(vertex) = bound.get(pipeline) {
                    out.insert((vertex.clone(), hash.to_owned()));
                }
            }
            _ => {}
        }
    }
    out
}

/// The `(mesh, pixel)` container hashes of the mesh pipelines a run log names: the `first bind`
/// lines of one pipeline, its mesh program then its pixel program.
pub fn mesh_pairs(log: &str) -> BTreeSet<(String, String)> {
    let mut out = BTreeSet::new();
    let mut bound: HashMap<String, String> = HashMap::new();
    for line in log.lines().filter(|l| l.contains("first bind")) {
        let words: Vec<&str> =
            line.split(|c: char| c.is_whitespace() || c == '"' || c == '=').filter(|w| !w.is_empty()).collect();
        let after = |key: &str| words.iter().position(|w| *w == key).and_then(|i| words.get(i + 1)).copied();
        let (Some(pipeline), Some(stage), Some(hash)) = (after("pipeline"), after("stage"), after("hash")) else { continue };
        if !is_hash(hash) {
            continue;
        }
        match stage {
            "mesh" => drop(bound.insert(pipeline.to_owned(), hash.to_owned())),
            "pixel" => {
                if let Some(mesh) = bound.remove(pipeline) {
                    out.insert((mesh, hash.to_owned()));
                }
            }
            // An address a pipeline of another kind takes over.
            _ => drop(bound.remove(pipeline)),
        }
    }
    out
}

/// What a mesh pipeline of `mesh` and `pixel` asks for: the two linked and fitted as the native
/// host makes them (`baremetal_gpu`'s `pipeline::link_fitted`, with `BAREMETAL_MESH_FIT` on, its
/// default): the mesh program, or each pass it is drawn in, and the pixel program.
pub fn mesh_translations(mesh: &[u8], pixel: &[u8], o: &Options) -> Vec<(String, Result<HostShader, String>)> {
    match translate_fitted(mesh, Some(pixel), o.clone()) {
        Err(e) => vec![("linked mesh".to_owned(), Err(e.to_string()))],
        Ok(f) => {
            let many = f.passes.len() > 1;
            let mut out: Vec<_> = f
                .passes
                .into_iter()
                .enumerate()
                .map(|(i, p)| (if many { format!("linked mesh pass {i}") } else { "linked mesh".to_owned() }, Ok(p)))
                .collect();
            out.extend(f.pixel.map(|p| ("linked pixel".to_owned(), Ok(p))));
            out
        }
    }
}

/// Every translation a pipeline of `vertex` and `pixel` can ask for, each with what it is: the
/// two as they are, the vertex shader for rectangle lists, and for each of those two the vertex
/// shader widened where the pixel shader reads parameters or halves it does not write.
pub fn translations(vertex: &[u8], pixel: &[u8], o: &Options) -> Vec<(String, Result<HostShader, String>)> {
    let translate = |c: &[u8], o: Options| translate_with(c, o).map_err(|e| e.to_string());
    let ps = translate(pixel, o.clone());
    let plain = translate(vertex, o.clone());
    let rect = translate(vertex, Options { rect_list: true, ..o.clone() });
    let mut out = Vec::new();
    for (is_rect, vs) in [(false, &plain), (true, &rect)] {
        let (Ok(vs), Ok(ps)) = (vs, &ps) else { continue };
        let texcoords = |dxil: &[u8], part| named(dxil, part, b"TEXCOORD") as u32;
        let extra = texcoords(&ps.dxil, FourCC::ISG1) & !texcoords(&vs.dxil, FourCC::OSG1);
        let halves = named(&ps.dxil, FourCC::ISG1, b"HALF");
        let reads = (halves & !named(&vs.dxil, FourCC::OSG1, b"HALF") != 0).then(|| (texcoords(&ps.dxil, FourCC::ISG1), halves));
        if extra == 0 && reads.is_none() {
            continue;
        }
        let mut copy = [0u8; 32];
        for &(orig, new) in &ps.splits {
            if orig < 32 && new < 32 {
                copy[new as usize] = orig as u8 + 1;
            }
        }
        let o = Options { rect_list: is_rect, extra_params: extra, copy_params: copy, pixel_reads: reads, ..o.clone() };
        let what = if is_rect { "vertex widened for its pixel shader, for rectangle lists" } else { "vertex widened for its pixel shader" };
        out.push((what.to_owned(), translate(vertex, o)));
    }
    out.push(("vertex".to_owned(), plain));
    out.push(("vertex for rectangle lists".to_owned(), rect));
    out.push(("pixel".to_owned(), ps));
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_logs_refusals_and_first_binds_name_the_pairs() {
        let log = concat!(
            " INFO first bind pipeline=0x7c81841d40 frame=3 stage=\"vertex\" size=1100 hash=58d926085fca4999\n",
            " INFO first bind pipeline=0x7c81841d40 frame=3 stage=\"pixel\" size=1180 hash=edc1cad8ffb79bc9\n",
            " WARN title shader refused; its work is dropped shader=\"vertex f272259e344bd8d9 pixel 87141c47c3443436\" reason=x\n",
            " INFO first bind pipeline=0x10 frame=3 stage=\"pixel\" size=1 hash=0000000000000001\n",
            " INFO first bind pipeline=0x20 frame=3 stage=\"compute\" size=1 hash=0000000000000002\n",
        );
        let pairs: Vec<_> = super::pairs(log).into_iter().collect();
        assert_eq!(
            pairs,
            [
                ("58d926085fca4999".to_owned(), "edc1cad8ffb79bc9".to_owned()),
                ("f272259e344bd8d9".to_owned(), "87141c47c3443436".to_owned()),
            ]
        );
    }
}
