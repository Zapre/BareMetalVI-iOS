// Runs `constant_light` of src/gfx/ambient_shader.rs over a picture on the CPU, for
// tests/ambient_shader.rs. Reads one file and writes one, both plain 32-bit words:
//   in:  Floor (19 words), whether there is raised light and whether light of this frame's rays
//        (uint each), the light and the raised light (uint a texel), the depth (float a texel), the
//        sky and the rays' light (4 floats a texel)
//   out: the light (uint a texel)
#define _CRT_SECURE_NO_WARNINGS
#include <stdio.h>
#include <stdlib.h>

// The shader's text as the test writes it out, which finds ambient.h as <metal_stdlib>.
#include "ambient.metal"

static void take(FILE *f, void *to, size_t bytes) {
    if (fread(to, 1, bytes, f) != bytes) exit(3);
}
/// `n` texels of `T`, one value of each in the file.
template <typename V, typename T> static V *plane(FILE *f, size_t n) {
    V *to = (V *)calloc(n, sizeof(V));
    for (size_t i = 0; i < n; i++) take(f, &to[i].x, sizeof(T));
    return to;
}

int main(int count, char **args) {
    if (count != 3) return 2;
    FILE *in = fopen(args[1], "rb"), *out = fopen(args[2], "wb");
    if (!in || !out) return 2;
    Floor s;
    uint has_raised, has_fresh;
    static_assert(sizeof(s) == 19 * 4, "Floor is 19 words");
    take(in, &s, sizeof(s));
    take(in, &has_raised, sizeof(has_raised));
    take(in, &has_fresh, sizeof(has_fresh));
    size_t n = size_t(s.width) * s.height, sky_n = size_t(s.sky_width) * s.sky_height;
    uint4 *light = plane<uint4, uint>(in, n), *raised = plane<uint4, uint>(in, n);
    float4 *depth = plane<float4, float>(in, n), *sky = (float4 *)calloc(sky_n, sizeof(float4));
    take(in, sky, sky_n * sizeof(float4));
    float4 *rays = (float4 *)calloc(n, sizeof(float4));
    take(in, rays, n * sizeof(float4));

    texture2d<uint, access::read_write> to{light, s.width, s.height};
    // What is not there may not be read.
    texture2d<uint, access::read> above{has_raised ? raised : nullptr, s.width, s.height};
    Depth deep;
    deep.texels = depth, deep.w = s.width, deep.h = s.height;
    texture2d<float, access::read> dome{sky, s.sky_width, s.sky_height};
    texture2d<float, access::read> fresh{has_fresh ? rays : nullptr, s.width, s.height};
    for (uint y = 0; y < s.height; y++)
        for (uint x = 0; x < s.width; x++) constant_light(s, to, deep, dome, above, fresh, uint3(x, y, 0));
    for (size_t i = 0; i < n; i++) fwrite(&light[i].x, 4, 1, out);
    fclose(in);
    return fclose(out) == 0 ? 0 : 2;
}
