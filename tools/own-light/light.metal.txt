// Example source for tools/own-light/plan.txt. A draw that names no vertex function gets a triangle over
// the whole target, with `uv` 0, 0 in the upper left corner.
#include <metal_stdlib>
using namespace metal;

struct Sun {
    float4x4 to_world;
    float4 direction;
    float4 sun;
    float4 above;
    float4 below;
};

kernel void sun_light(texture2d<float, access::write> lit [[texture(0)]],
                      texture2d<float> albedo [[texture(1)]],
                      texture2d<float> normals [[texture(2)]],
                      depth2d<float> depth [[texture(3)]],
                      constant Sun &c [[buffer(0)]],
                      uint2 at [[thread_position_in_grid]]) {
    // The depth of a pixel without a surface is 0 here (the far plane).
    if (depth.read(at) == 0.0f) {
        return;
    }
    float3 n = normalize(normals.read(at).xyz * 2.0f - 1.0f);
    float3 sky = mix(c.below.xyz, c.above.xyz, n.z * 0.5f + 0.5f);
    float3 sun = c.sun.xyz * saturate(dot(n, normalize(c.direction.xyz)));
    lit.write(float4(albedo.read(at).xyz * (sky + sun), 1.0f), at);
}

struct Haze {
    float4 color;
    float density;
};

fragment float4 haze_over(float4 at [[position]],
                          float2 uv [[user(uv)]],
                          depth2d<float> depth [[texture(0)]],
                          constant Haze &c [[buffer(0)]]) {
    float far = 1.0f / max(depth.read(uint2(at.xy)), 1e-5f);
    return float4(c.color.xyz, c.color.w * (1.0f - exp(-far * c.density)));
}
