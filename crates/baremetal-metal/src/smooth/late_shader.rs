//! The shader of the late turn ([`super::late`]) and the numbers it is given.

/// Metal source: `turn::read_at` and `turn::taps`, step by step the same. `tests/late_shader.rs`
/// compiles it as C++ and holds the two against each other, so it keeps to what
/// `tests/metal_shim/metal_stdlib.h` has.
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

/// What the fragment function is given: `Late` of the source.
pub fn words(planes: [f32; 4], rows: &[[f32; 3]; 3]) -> [f32; 16] {
    let mut words = [0.0; 16];
    words[..4].copy_from_slice(&planes);
    for (i, row) in rows.iter().enumerate() {
        words[4 + 4 * i..][..3].copy_from_slice(row);
    }
    words
}
