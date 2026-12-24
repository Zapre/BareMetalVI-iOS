// Runs the kernels of src/smooth/shader.rs over the cells of a grid, on the CPU, for
// tests/smooth_shader.rs. Reads one file and writes one, both plain 32-bit words:
//   in:  width, height, picture width, picture height (uint), whether the depth plane is of a depth
//        format, whether the older picture helps, which of the rules for fast turns apply (uint), then
//        for the first, the older and the newer picture:
//        Before (20 floats), motion and depth (4 floats a texel), the picture (4 floats a texel);
//        then Carry (16 floats) of the newer and of the older and Moment (4 floats) of the picture
//        made, and the interface plane (4 floats a texel)
//   out: the flow of each of the three (4 floats a texel), marks, the count after them and
//        the tiles and the last word after that (uint), closed marks (uint), ways and what is
//        known of them (4 floats a texel each), the
//        picture made, the one made if they are of one shot, and the one shown (4 floats a texel each)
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
    Before before;
    float4 *flows, *picture;
};

/// The flow pass of one picture of the title's, after `older` if there is one.
static Layer layer(FILE *in, const uint *size, const Layer *older) {
    size_t n = size_t(size[0]) * size[1], pixels = size_t(size[2]) * size[3];
    Layer l;
    take(in, &l.before, sizeof(l.before));
    float4 *planes[2] = {room<float4>(n), room<float4>(n)};
    l.flows = room<float4>(n);
    l.picture = room<float4>(pixels);
    for (float4 *p : planes) take(in, p, n * sizeof(float4));
    take(in, l.picture, pixels * sizeof(float4));
    // Without a picture before nothing of it may be read.
    if (older ? l.before.depth.z < 0.5f : l.before.depth.z > 0.5f) exit(4);

    int w = int(size[0]), h = int(size[1]), pw = int(size[2]), ph = int(size[3]);
    texture2d<float, access::read> motion{planes[0], w, h}, depth{planes[1], w, h};
    texture2d<float, access::read> flows{older ? older->flows : nullptr, w, h};
    depth2d<float, access::read> deep{planes[1], w, h};
    texture2d<float, access::write> made{l.flows, w, h};
    texture2d<float> now{l.picture, pw, ph}, was{older ? older->picture : nullptr, pw, ph};
    for (uint y = 0; y < size[1]; y++) {
        for (uint x = 0; x < size[0]; x++) {
            if (size[4]) smooth_flow_depth(motion, deep, made, now, was, flows, l.before, uint2(x, y));
            else smooth_flow(motion, depth, made, now, was, flows, l.before, uint2(x, y));
        }
    }
    return l;
}

int main(int count, char **args) {
    if (count != 3) return 2;
    FILE *in = fopen(args[1], "rb"), *out = fopen(args[2], "wb");
    if (!in || !out) return 2;
    uint size[7];
    take(in, size, sizeof(size));
    Layer first = layer(in, size, nullptr), was = layer(in, size, &first), now = layer(in, size, &was);
    size_t n = size_t(size[0]) * size[1], pixels = size_t(size[2]) * size[3];
    Carry carry, on;
    Moment moment;
    float4 *over = room<float4>(pixels);
    take(in, &carry, sizeof(carry));
    take(in, &on, sizeof(on));
    take(in, &moment, sizeof(moment));
    take(in, over, pixels * sizeof(float4));

    int w = int(size[0]), h = int(size[1]), pw = int(size[2]), ph = int(size[3]);
    size_t words = n + 1 + size_t(tiles_of(w)) * tiles_of(h) + 1;
    uint *marks = room<uint>(words), *closed = room<uint>(n);
    float4 *way = room<float4>(n), *known = room<float4>(n);
    float4 *made = room<float4>(pixels), *one_shot = room<float4>(pixels), *shown = room<float4>(pixels);
    texture2d<float, access::read> flow{now.flows, w, h}, older_flow{was.flows, w, h};
    texture2d<float, access::write> ways_to{way, w, h}, known_to{known, w, h};
    texture2d<float, access::write> made_to{made, pw, ph}, one_shot_to{one_shot, pw, ph};
    uint2 grid(size[0], size[1]);
    float4 rule(float(size[6]), 0.0f, 0.0f, 0.0f);
    for (size_t i = 0; i < words; i++) marks[i] = 12345;
    for (uint i = 0; i < uint(words); i++) smooth_clear(marks, i);
    // One thread for each texel asked, and some more than there are.
    for (uint y = 0; y * uint(ASKED) < size[1] + uint(ASKED); y++)
        for (uint x = 0; x * uint(ASKED) < size[0] + uint(ASKED); x++)
            smooth_ask(flow, marks, now.before.carry, rule, uint2(x, y));
    for (uint y = 0; y < size[1]; y++)
        for (uint x = 0; x < size[0]; x++)
            smooth_land(flow, older_flow, marks, carry, now.before.carry, rule, uint2(x, y));
    for (uint y = 0; y < size[1]; y++)
        for (uint x = 0; x < size[0]; x++) smooth_close(marks, closed, grid, uint2(x, y));
    for (uint y = 0; y < size[1]; y++)
        for (uint x = 0; x < size[0]; x++)
            smooth_settle(flow, ways_to, known_to, older_flow, closed, carry, now.before.carry, on, marks, rule,
                          uint2(x, y));
    // Without the older picture nothing of it may be read either.
    texture2d<float> newer{now.picture, pw, ph}, older{size[5] ? was.picture : nullptr, pw, ph};
    texture2d<float> ways{way, w, h}, seen{known, w, h}, picture{made, pw, ph}, overlay{over, pw, ph};
    for (uint y = 0; y < size[3]; y++)
        for (uint x = 0; x < size[2]; x++)
            smooth_between(newer, older, ways, seen, made_to, marks, moment, rule, uint2(x, y));
    // Once more as if every movement were explained: never of two shots.
    uint counted = marks[n];
    marks[n] = 0xffffffffu;
    for (uint y = 0; y < size[3]; y++)
        for (uint x = 0; x < size[2]; x++)
            smooth_between(newer, older, ways, seen, one_shot_to, marks, moment, rule, uint2(x, y));
    marks[n] = counted;
    float4 planes(1.0f, 0.0f, 0.0f, 0.0f);
    for (uint y = 0; y < size[3]; y++) {
        for (uint x = 0; x < size[2]; x++) {
            Corner at;
            at.uv = float2((float(x) + 0.5f) / float(pw), (float(y) + 0.5f) / float(ph));
            shown[y * size[2] + x] = smooth_fragment(at, picture, overlay, planes);
        }
    }
    fwrite(first.flows, sizeof(float4), n, out);
    fwrite(was.flows, sizeof(float4), n, out);
    fwrite(now.flows, sizeof(float4), n, out);
    fwrite(marks, sizeof(uint), words, out);
    fwrite(closed, sizeof(uint), n, out);
    fwrite(way, sizeof(float4), n, out);
    fwrite(known, sizeof(float4), n, out);
    fwrite(made, sizeof(float4), pixels, out);
    fwrite(one_shot, sizeof(float4), pixels, out);
    fwrite(shown, sizeof(float4), pixels, out);
    fclose(in);
    return fclose(out) == 0 ? 0 : 2;
}
