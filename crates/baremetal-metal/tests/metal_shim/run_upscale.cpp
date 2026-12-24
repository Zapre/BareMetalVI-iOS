// Runs the kernel of tools/own-upscale/upscale.metal.txt over a picture, on the CPU, for
// tests/upscale_shader.rs. Reads one file and writes one, both plain 32-bit words:
//   in:  the sizes (uint) of this frame's textures, the picture and the masks, the constants, both exposures (4 floats
//        each), the scene's brightness, then the texels, 4 floats each: colour, motion, depth, the kept
//        picture, the masks of four and of two (one texel each),
//        and how much of the kept picture may count
//   out: the picture, the kept picture as floats and packed (one uint), the masks of four and of two
#define _CRT_SECURE_NO_WARNINGS
#include <stddef.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "ambient.h"

template <typename T, typename F> static T as_type(F from) {
    static_assert(sizeof(T) == sizeof(F), "as_type");
    T to;
    memcpy(&to, &from, sizeof(to));
    return to;
}

// The kernel's text as the test writes it out, which finds ambient.h as <metal_stdlib>.
#include "upscale.metal"

// Where the title has them, and as long as the plan's constants.
static_assert(offsetof(Up, output) == 0x20 && offsetof(Up, shake) == 0x40 && offsetof(Up, masks) == 0x48, "Up");
static_assert(offsetof(Up, trust) == 0x9c && offsetof(Up, packed) == 0x68 && offsetof(Up, level) == 0xb4 && offsetof(Up, share_far) == 0xc0, "Up");
static_assert(sizeof(Up) == 52 * 4, "Up");

template <typename T> static T *taken(FILE *f, size_t n) {
    T *to = (T *)calloc(n, sizeof(T));
    if (fread(to, sizeof(T), n, f) != n) exit(3);
    return to;
}

int main(int count, char **args) {
    if (count != 3) return 2;
    FILE *in = fopen(args[1], "rb"), *out = fopen(args[2], "wb");
    if (!in || !out) return 2;
    uint *size = taken<uint>(in, 6);
    const Up *up = taken<Up>(in, 1);
    const float *exposure = taken<float>(in, 4), *exposure_before = taken<float>(in, 4);
    texture2d<float> scene{taken<float4>(in, 1), 1, 1};
    size_t small = size_t(size[0]) * size[1], large = size_t(size[2]) * size[3], masks = size_t(size[4]) * size[5];
    texture2d<float> colour{taken<float4>(in, small), size[0], size[1]};
    texture2d<float> motion{taken<float4>(in, small), size[0], size[1]};
    depth2d<float> depth;
    depth.texels = taken<float4>(in, small);
    depth.w = size[0];
    depth.h = size[1];
    texture2d<float> before{taken<float4>(in, large), size[2], size[3]};
    texture2d<float> four{taken<float4>(in, masks), size[4], size[5]}, two{taken<float4>(in, masks), size[4], size[5]};
    texture2d<float> sure{taken<float4>(in, small), size[0], size[1]};
    texture2d<float, access::write> made[4];
    for (auto &t : made) {
        t.texels = (float4 *)calloc(large, sizeof(float4));
        // What nobody writes stays -1.
        for (size_t i = 0; i < large; i++) t.texels[i] = float4(-1.0f);
        t.w = size[2];
        t.h = size[3];
    }
    texture2d<uint, access::write> packed{(uint4 *)calloc(large, sizeof(uint4)), size[2], size[3]};
    for (uint y = 0; y < size[3]; y++) {
        for (uint x = 0; x < size[2]; x++) {
            own_upscale(made[0], made[1], packed, made[2], made[3], colour, motion, depth, before, scene, four, two, sure,
                        *up, exposure, exposure_before, uint2(x, y));
        }
    }
    fwrite(made[0].texels, sizeof(float4), large, out);
    fwrite(made[1].texels, sizeof(float4), large, out);
    for (size_t i = 0; i < large; i++) fwrite(&packed.texels[i].x, sizeof(uint), 1, out);
    fwrite(made[2].texels, sizeof(float4), large, out);
    fwrite(made[3].texels, sizeof(float4), large, out);
    fclose(in);
    return fclose(out) == 0 ? 0 : 2;
}
