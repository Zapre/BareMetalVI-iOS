use super::*;
use baremetal_backend::own_light::Plan;

const SOURCE: &str = "#include <metal_stdlib>
using namespace metal;
kernel void fill(texture2d<float, access::write> out [[texture(0)]], constant float4 &color [[buffer(0)]],
                 device const float *more [[buffer(1)]], uint2 at [[thread_position_in_grid]]) {
    out.write(color + more[0], at);
}
fragment float4 half_it(texture2d<float> from [[texture(0)]], float2 uv [[user(uv)]]) {
    constexpr sampler s(coord::normalized, filter::nearest);
    return float4(from.sample(s, uv).rgb * 0.5, uv.y);
}
kernel void wrong_kind(texture2d<uint, access::write> out [[texture(0)]], uint2 at [[thread_position_in_grid]]) { out.write(1, at); }
";

fn plan(lines: &str) -> &'static Plan {
    let head = "source light.metal\npass p\nbefore 0011223344556677\n";
    let mut plan = Plan::parse(&format!("{head}{lines}")).unwrap();
    plan.text = SOURCE.into();
    Box::leak(Box::new(plan))
}

fn texture(metal: &Metal, format: Format) -> Rc<Texture> {
    let mut desc = TextureDesc::d2(format, 8, 8);
    (desc.unordered_access, desc.render_target) = (true, true);
    Rc::new(metal.create_texture(&desc).unwrap())
}

/// Asks until nothing is being compiled any more.
fn checked(metal: &Metal, pass: &OwnPass<Metal>) -> Result<(), String> {
    for _ in 0..1000 {
        match metal.check_own(pass) {
            Err(e) if e.contains("being") => std::thread::sleep(std::time::Duration::from_millis(10)),
            done => return done,
        }
    }
    panic!("never compiled");
}

#[test]
fn a_kernel_and_a_draw_of_a_plan_run_in_order() {
    let metal = Metal::new().unwrap().with_residency_sets(true);
    let (lit, shown) = (texture(&metal, Format::Rgba8Unorm), texture(&metal, Format::Rgba8Unorm));
    let (more, at) = metal.host_buffer(256).unwrap();
    let more = Rc::new(more);
    // SAFETY: inside the buffer just made.
    unsafe { at.add(128).cast::<f32>().write(0.25) };
    let fill = plan("kernel fill\ntexture 0 write 0011223344556677 r0.0\nbuffer 1 0011223344556677 r1 4\nnumber 0 0.25 0.5 0 0.75");
    let fill = OwnPass {
        plan: fill,
        pass: 0,
        textures: vec![Some(lit.clone())],
        targets: vec![],
        buffers: vec![(more, at.wrapping_add(128).cast_const())],
        words: fill.passes[0].words.clone(),
    };
    let half = plan("draw half_it\ntexture 0 read 0011223344556677 r0.0\ntarget 0 0011223344556677 o0 any");
    let half = OwnPass { plan: half, pass: 0, textures: vec![Some(lit)], targets: vec![Some(shown.clone())], buffers: vec![], words: vec![] };
    checked(&metal, &fill).unwrap();
    checked(&metal, &half).unwrap();
    let (queue, fence) = (metal.create_queue().unwrap(), metal.create_fence(0).unwrap());
    let work = PassSubmission { waits: &[], passes: &[Pass::Own(&fill), Pass::Own(&half)], signals: &[(&fence, 1)] };
    metal.submit_passes(&queue, &work).unwrap();
    assert!(metal.wait(&fence, 1, 5000));
    let mut bytes = vec![0; 8 * 8 * 4];
    metal.read_texture(&shown, 0, 0, &mut bytes, 32, 256);
    assert!(bytes[0].abs_diff(64) <= 1 && bytes[1].abs_diff(96) <= 1 && bytes[2].abs_diff(32) <= 1, "{:?}", &bytes[..4]);
    assert!(bytes[3] < 20 && bytes[7 * 32 + 3] > 230, "uv is 0 at the top");
}

#[test]
fn what_a_function_expects_is_compared_with_the_plan() {
    let metal = Metal::new().unwrap();
    let float = texture(&metal, Format::Rgba8Unorm);
    let refused = |lines: &str| {
        let plan = plan(lines);
        let given = plan.passes[0].textures.iter().map(|_| Some(float.clone())).collect();
        let targets = plan.passes[0].targets.iter().map(|_| Some(float.clone())).collect();
        let words = plan.passes[0].words.clone();
        checked(&metal, &OwnPass { plan, pass: 0, textures: given, targets, buffers: vec![], words }).unwrap_err()
    };
    let to = "texture 0 write 0011223344556677 r0.0";
    assert!(refused(&format!("kernel none\n{to}")).contains("no function none"));
    assert!(refused(&format!("kernel half_it\n{to}")).contains("no kernel"));
    assert!(refused(&format!("kernel fill\n{to}")).contains("in buffer"));
    assert!(refused("kernel fill\ntexture 1 write 0011223344556677 r0.0\nnumber 0 0 0 0 0\nbuffer 1 0011223344556677 r1 4").contains("texture at 0"));
    assert!(refused(&format!("kernel wrong_kind\n{to}")).contains("Uint"));
    let own = "draw half_it\ntexture 0 read 0011223344556677 r0.0\ntarget 0 0011223344556677 o0";
    assert!(refused(own).contains("its own target"));
}

#[test]
fn a_source_that_does_not_compile_is_said() {
    let metal = Metal::new().unwrap();
    let mut bad = plan("kernel fill\ntexture 0 write 0011223344556677 r0.0").clone();
    bad.text = "not metal".into();
    let plan = Box::leak(Box::new(bad));
    let pass = OwnPass { plan, pass: 0, textures: vec![Some(texture(&metal, Format::Rgba8Unorm))], targets: vec![], buffers: vec![], words: vec![] };
    assert!(checked(&metal, &pass).unwrap_err().contains("does not compile"));
}

/// `tools/own-upscale` with the kinds of texture the title gives it, first with floats kept and nothing bound
/// for the packed form, then the other way round.
#[test]
fn the_upscale_takes_what_the_title_binds_in_either_form() {
    let metal = Metal::new().unwrap();
    let mut upscale = Plan::parse(include_str!("../../../../tools/own-upscale/plan.txt")).unwrap();
    upscale.text = include_str!("../../../../tools/own-upscale/upscale.metal.txt").into();
    let plan: &'static Plan = Box::leak(Box::new(upscale));
    let depth = Rc::new(metal.create_texture(&TextureDesc { render_target: true, ..TextureDesc::d2(Format::D32Float, 8, 8) }).unwrap());
    let pass = |kept: Option<Format>, packed: Option<Format>| {
        let given = plan.passes[0].textures.iter().map(|t| match t.index {
            1 => kept.map(|f| texture(&metal, f)),
            2 => packed.map(|f| texture(&metal, f)),
            7 => Some(depth.clone()),
            10 | 11 => None,
            _ => Some(texture(&metal, Format::Rgba16Float)),
        });
        let (textures, buffer) = (given.collect(), Rc::new(metal.host_buffer(256).unwrap().0));
        let buffers = vec![(buffer.clone(), buffer.base), (buffer.clone(), buffer.base)];
        // The title's flag at 0x68: which of the two forms it keeps.
        let mut words = plan.passes[0].words.clone();
        words[26] = packed.is_some().into();
        OwnPass { plan, pass: 0, textures, targets: vec![], buffers, words }
    };
    checked(&metal, &pass(Some(Format::Rgba16Float), None)).unwrap();
    checked(&metal, &pass(None, Some(Format::R32Uint))).unwrap();
    assert!(checked(&metal, &pass(None, Some(Format::Rgba16Float))).unwrap_err().contains("Uint"), "of another kind is not missing");
}
