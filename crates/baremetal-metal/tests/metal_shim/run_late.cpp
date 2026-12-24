// Runs the fragment function of src/smooth/late_shader.rs over the pixels of a picture, on the CPU,
// for tests/late_shader.rs. Reads one file and writes one, both plain 32-bit words:
//   in:  width, height (uint), the 64 bytes the fragment function is given, the picture and the
//        interface plane (4 floats a texel each)
//   out: the picture shown (4 floats a texel)
#define _CRT_SECURE_NO_WARNINGS
#include <stddef.h>
#include <stdio.h>
#include <stdlib.h>

// The shader's text as the test writes it out, which finds metal_stdlib.h as <metal_stdlib>.
#include "late.metal"

// Metal's float4 is 16 bytes on 16: these are its places too.
static_assert(sizeof(Late) == 64, "Late");
static_assert(offsetof(Late, planes) == 0 && offsetof(Late, rows) == 16, "Late");

template <typename T> static T *taken(FILE *f, size_t n) {
    T *to = (T *)calloc(n, sizeof(T));
    if (fread(to, sizeof(T), n, f) != n) exit(3);
    return to;
}

int main(int count, char **args) {
    if (count != 3) return 2;
    FILE *in = fopen(args[1], "rb"), *out = fopen(args[2], "wb");
    if (!in || !out) return 2;
    uint *size = taken<uint>(in, 2);
    const Late *late = taken<Late>(in, 1);
    int w = int(size[0]), h = int(size[1]);
    size_t n = size_t(w) * h;
    texture2d<float> picture{taken<float4>(in, n), w, h}, overlay{taken<float4>(in, n), w, h};
    // The corners of the triangle, and what the rasteriser makes of them at each pixel.
    LateCorner c[3] = {late_vertex(0), late_vertex(1), late_vertex(2)};
    for (int y = 0; y < h; y++) {
        for (int x = 0; x < w; x++) {
            float px = (float(x) + 0.5f) / float(w) * 2 - 1, py = 1 - (float(y) + 0.5f) / float(h) * 2;
            float right = (px - c[0].position.x) / (c[1].position.x - c[0].position.x);
            float up = (py - c[0].position.y) / (c[2].position.y - c[0].position.y);
            LateCorner at;
            at.uv = float2(c[0].uv.x + (c[1].uv.x - c[0].uv.x) * right + (c[2].uv.x - c[0].uv.x) * up,
                           c[0].uv.y + (c[1].uv.y - c[0].uv.y) * right + (c[2].uv.y - c[0].uv.y) * up);
            float4 shown = late_fragment(at, picture, overlay, *late);
            fwrite(&shown, sizeof(shown), 1, out);
        }
    }
    fclose(in);
    return fclose(out) == 0 ? 0 : 2;
}
