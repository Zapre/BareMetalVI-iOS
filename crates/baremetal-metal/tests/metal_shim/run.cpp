// Runs the kernels of src/smooth/shader.rs over the cells of a grid, on the CPU, for
// tests/smooth_shader.rs. Reads one file and writes one, both plain 32-bit words:
//   in:  width, height, picture width, picture height (uint), whether the depth plane is of a depth
//        format, whether the pictures are carried (uint), then for the picture and for the one
//        before it: Before (20 floats), Carry (16), motion and depth (4 floats a texel), the picture
//        (4 floats a texel); then the interface plane (4 floats a texel)
//   out: for each of the two flow (4 floats a texel), marks (uint), closed marks (uint), ways
//        (4 floats a texel); then the picture shown (4 floats a texel)
#define _CRT_SECURE_NO_WARNINGS
#include <stdio.h>
#include <stdlib.h>

// The shader's text as the test writes it out, which finds metal_stdlib.h as <metal_stdlib>.
#include "smooth.metal"

template <typename T> static T *room(size_t n) { return (T *)calloc(n, sizeof(T)); }

static void take(FILE *f, void *to, size_t bytes) {
    if (fread(to, 1, bytes, f) != bytes) exit(3);
}

struct Layer {
    float4 *way, *picture;
};

/// Everything done for one picture of the title's.
static Layer layer(FILE *in, FILE *out, const uint *size) {
    Before before;
    Carry carry;
    take(in, &before, sizeof(before));
    take(in, &carry, sizeof(carry));
    size_t n = size_t(size[0]) * size[1], pixels = size_t(size[2]) * size[3];
    float4 *planes[2] = {room<float4>(n), room<float4>(n)};
    Layer l = {room<float4>(n), room<float4>(pixels)};
    for (float4 *p : planes) take(in, p, n * sizeof(float4));
    take(in, l.picture, pixels * sizeof(float4));

    int w = int(size[0]), h = int(size[1]);
    float4 *flows = room<float4>(n);
    uint *marks = room<uint>(n), *closed = room<uint>(n);
    texture2d<float, access::read> motion{planes[0], w, h}, depth{planes[1], w, h}, flow{flows, w, h};
    depth2d<float, access::read> deep{planes[1], w, h};
    texture2d<float, access::write> made{flows, w, h}, ways{l.way, w, h};
    uint2 grid(size[0], size[1]);
    for (uint y = 0; y < size[1]; y++) {
        for (uint x = 0; x < size[0]; x++) {
            if (size[4]) smooth_flow_depth(motion, deep, made, before, uint2(x, y));
            else smooth_flow(motion, depth, made, before, uint2(x, y));
        }
    }
    for (size_t i = 0; i < n; i++) marks[i] = 12345;
    for (uint i = 0; i < uint(n); i++) smooth_clear(marks, i);
    for (uint y = 0; y < size[1]; y++)
        for (uint x = 0; x < size[0]; x++) smooth_land(flow, marks, carry, uint2(x, y));
    for (uint y = 0; y < size[1]; y++)
        for (uint x = 0; x < size[0]; x++) smooth_close(marks, closed, grid, uint2(x, y));
    for (uint y = 0; y < size[1]; y++)
        for (uint x = 0; x < size[0]; x++) smooth_settle(flow, ways, closed, carry, uint2(x, y));
    fwrite(flows, sizeof(float4), n, out);
    fwrite(marks, sizeof(uint), n, out);
    fwrite(closed, sizeof(uint), n, out);
    fwrite(l.way, sizeof(float4), n, out);
    return l;
}

int main(int count, char **args) {
    if (count != 3) return 2;
    FILE *in = fopen(args[1], "rb"), *out = fopen(args[2], "wb");
    if (!in || !out) return 2;
    uint size[6];
    take(in, size, sizeof(size));
    Layer now = layer(in, out, size), was = layer(in, out, size);
    size_t pixels = size_t(size[2]) * size[3];
    float4 *over = room<float4>(pixels), *shown = room<float4>(pixels);
    take(in, over, pixels * sizeof(float4));

    int w = int(size[0]), h = int(size[1]), pw = int(size[2]), ph = int(size[3]);
    texture2d<float> picture{now.picture, pw, ph}, ways{now.way, w, h};
    texture2d<float> before{was.picture, pw, ph}, ways_before{was.way, w, h}, overlay{over, pw, ph};
    Sheet sheet;
    sheet.cells = float2(float(w), float(h));
    sheet.carried = float2(size[5] ? 1.0f : 0.0f, 1.0f);
    sheet.planes = float4(1.0f, 0.0f, 0.0f, 0.0f);
    for (uint y = 0; y < size[3]; y++) {
        for (uint x = 0; x < size[2]; x++) {
            Corner at;
            at.uv = float2((float(x) + 0.5f) / float(pw), (float(y) + 0.5f) / float(ph));
            shown[y * size[2] + x] = smooth_fragment(at, picture, ways, before, ways_before, overlay, sheet);
        }
    }
    fwrite(shown, sizeof(float4), pixels, out);
    fclose(in);
    return fclose(out) == 0 ? 0 : 2;
}
