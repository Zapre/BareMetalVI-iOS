//! The shaders of `BAREMETAL_SMOOTH`, compiled by the device when the presenter starts.

/// Metal source. `tests/smooth_shader.rs` compiles it too.
pub const SOURCE: &str = r#"
// Pictures between the title's own frames (BAREMETAL_SMOOTH): the mathematics of
// crates/baremetal-backend/src/smooth/warp.rs, which explains it, step by step the same.
// tests/smooth_shader.rs compiles this file as C++ and compares the two, so it keeps to what
// tests/metal_shim/metal_stdlib.h has: no swizzles of more than one component, no matrices.

#include <metal_stdlib>
using namespace metal;

constant float UNWRITTEN = -9999.0;
constant uint SAME = 40;
constant uint BEHIND = 16;
constant int SEARCH = 128;
constant int REACH = 511;
constant uint EMPTY = 0;
constant float APART = 0.75;

/// `Warp`: its rows, then the fourth column for what goes along with the camera, and how many
/// frames of the title ahead the moment is.
struct Carry {
    float4 rows[3];
    float4 along;
};

/// What the flow pass needs: the way to the camera of the frame before, and one over the distance
/// of a depth of 0 and what a depth of 1 adds to it.
struct Before {
    Carry carry;
    float4 depth;
};

/// How a picture is put together: the cells of the way textures, then whether the picture is
/// carried and whether the one before it helps, and whether there is an interface plane.
struct Sheet {
    float2 cells;
    float2 carried;
    float4 planes;
};

struct Landing {
    float2 at;
    float grown;
};

static float2 middle_of(int2 at, int2 size) {
    return float2((float(at.x) + 0.5) / float(size.x), (float(at.y) + 0.5) / float(size.y));
}

static Landing carried_by(constant Carry &c, float2 p, float near, float along) {
    float r[3];
    for (int i = 0; i < 3; i++) {
        float4 row = c.rows[i];
        r[i] = row.x * p.x + row.y * p.y + row.z + (row.w + (c.along[i] - row.w) * along) * near;
    }
    Landing l;
    l.at = float2(r[0] / r[2], r[1] / r[2]);
    l.grown = r[2];
    return l;
}

/// `flow`: its own movement in x and y, one over its distance in z, whether it goes along in w.
static Landing lands_at(constant Carry &c, float2 p, float4 flow) {
    Landing l = carried_by(c, p, flow.z, flow.w);
    l.at = float2(l.at.x + flow.x * c.along.w, l.at.y + flow.y * c.along.w);
    return l;
}

static uint near_rank(float near) {
    return uint(clamp((log2(max(near, 1.0e-6)) + 13.0) * 240.0, 1.0, 4095.0));
}

static uint rank_in(uint mark) {
    return mark >> 20;
}

static bool one_surface(uint a, uint b) {
    return max(a, b) - min(a, b) <= SAME;
}

static uint mark_for(uint rank, int2 from, int2 to) {
    int2 d = int2(from.x - to.x, from.y - to.y);
    if (abs(d.x) > REACH || abs(d.y) > REACH) {
        return EMPTY;
    }
    return (rank << 20) | (uint(d.x + 512) << 10) | uint(d.y + 512);
}

static int2 texel_in(uint mark, int2 cell) {
    return int2(cell.x + int((mark >> 10) & 1023) - 512, cell.y + int(mark & 1023) - 512);
}

static bool on_grid(int2 size, int2 at) {
    return at.x >= 0 && at.y >= 0 && at.x < size.x && at.y < size.y;
}

static int2 cell_at(float2 p, int2 size) {
    return int2(int(floor(p.x * float(size.x))), int(floor(p.y * float(size.y))));
}

static uint mark_at(device const uint *marks, int2 size, int2 at) {
    return on_grid(size, at) ? marks[at.y * size.x + at.x] : EMPTY;
}

static float depth_in(texture2d<float, access::read> depth, uint2 at) {
    return depth.read(at).x;
}

static float depth_in(depth2d<float, access::read> depth, uint2 at) {
    return depth.read(at);
}

template <typename Depth>
static float4 flow_of(texture2d<float, access::read> motion, Depth depth, constant Before &b, int2 size, uint2 cell) {
    int2 at = int2(int(cell.x), int(cell.y));
    float d = depth_in(depth, cell);
    const int2 steps[4] = {int2(-1, 0), int2(1, 0), int2(0, -1), int2(0, 1)};
    for (int i = 0; i < 4; i++) {
        int2 beside = int2(clamp(int(cell.x) + steps[i].x, 0, size.x - 1),
                           clamp(int(cell.y) + steps[i].y, 0, size.y - 1));
        float other = depth_in(depth, uint2(uint(beside.x), uint(beside.y)));
        if (other > d) {
            d = other;
            at = beside;
        }
    }
    float near = b.depth.x + d * b.depth.y;
    float4 moved = motion.read(uint2(uint(at.x), uint(at.y)));
    float4 made = float4(0.0, 0.0, near, 0.0);
    if (moved.x > UNWRITTEN) {
        float2 p = middle_of(at, size);
        float2 was = float2(p.x + moved.x / float(size.x), p.y + moved.y / float(size.y));
        float2 still = carried_by(b.carry, p, near, 0.0).at;
        float2 with = carried_by(b.carry, p, near, 1.0).at;
        still = float2(still.x - was.x, still.y - was.y);
        with = float2(with.x - was.x, with.y - was.y);
        bool along = with.x * with.x + with.y * with.y < still.x * still.x + still.y * still.y;
        float2 own = along ? with : still;
        bool real = abs(own.x) <= 1.0 && abs(own.y) <= 1.0;
        made = float4(real ? own.x : 0.0, real ? own.y : 0.0, near, along ? 1.0 : 0.0);
    }
    return made;
}

/// Once a frame of the title: its motion vectors (render pixels, from now to the frame before)
/// and depth become the flow texture.
kernel void smooth_flow(texture2d<float, access::read> motion [[texture(0)]],
                        texture2d<float, access::read> depth [[texture(1)]],
                        texture2d<float, access::write> flow [[texture(2)]],
                        constant Before &b [[buffer(0)]],
                        uint2 cell [[thread_position_in_grid]]) {
    int2 size = int2(int(flow.get_width()), int(flow.get_height()));
    flow.write(flow_of(motion, depth, b, size, cell), cell);
}

/// The same from a depth plane of a depth format.
kernel void smooth_flow_depth(texture2d<float, access::read> motion [[texture(0)]],
                              depth2d<float, access::read> depth [[texture(1)]],
                              texture2d<float, access::write> flow [[texture(2)]],
                              constant Before &b [[buffer(0)]],
                              uint2 cell [[thread_position_in_grid]]) {
    int2 size = int2(int(flow.get_width()), int(flow.get_height()));
    flow.write(flow_of(motion, depth, b, size, cell), cell);
}

kernel void smooth_clear(device uint *marks [[buffer(0)]], uint at [[thread_position_in_grid]]) {
    marks[at] = EMPTY;
}

/// Each texel to the cell where it is at the moment shown; the nearest thing stays.
kernel void smooth_land(texture2d<float, access::read> flow [[texture(0)]],
                        device atomic_uint *marks [[buffer(0)]],
                        constant Carry &c [[buffer(1)]],
                        uint2 cell [[thread_position_in_grid]]) {
    int2 size = int2(int(flow.get_width()), int(flow.get_height()));
    int2 from = int2(int(cell.x), int(cell.y));
    float4 f = flow.read(cell);
    Landing l = lands_at(c, middle_of(from, size), f);
    if (!(l.grown > 0.0)) {
        return;
    }
    int2 to = cell_at(l.at, size);
    if (on_grid(size, to)) {
        uint mark = mark_for(near_rank(f.z / l.grown), from, to);
        atomic_fetch_max_explicit(&marks[to.y * size.x + to.x], mark, memory_order_relaxed);
    }
}

/// The cracks closed that open where a surface grew.
kernel void smooth_close(device const uint *marks [[buffer(0)]],
                         device uint *closed [[buffer(1)]],
                         constant uint2 &grid [[buffer(2)]],
                         uint2 cell [[thread_position_in_grid]]) {
    int2 size = int2(int(grid.x), int(grid.y));
    int2 at = int2(int(cell.x), int(cell.y));
    uint best = marks[at.y * size.x + at.x];
    const int2 steps[4] = {int2(1, 0), int2(0, 1), int2(1, 1), int2(1, -1)};
    for (int i = 0; i < 4; i++) {
        int2 s = steps[i];
        int2 one = int2(at.x + s.x, at.y + s.y), less = int2(at.x - s.x, at.y - s.y);
        uint back = mark_at(marks, size, less), fore = mark_at(marks, size, one);
        uint back2 = mark_at(marks, size, int2(less.x - s.x, less.y - s.y));
        uint fore2 = mark_at(marks, size, int2(one.x + s.x, one.y + s.y));
        const uint2 pairs[3] = {uint2(back, fore), uint2(back, fore2), uint2(back2, fore)};
        for (int k = 0; k < 3; k++) {
            uint a = pairs[k].x, b = pairs[k].y;
            uint mark = k < 2 ? a : b;
            if (a != EMPTY && b != EMPTY && one_surface(rank_in(a), rank_in(b)) &&
                rank_in(mark) > rank_in(best) + SAME) {
                best = mark_for(rank_in(mark), texel_in(mark, k < 2 ? less : one), at);
            }
        }
    }
    closed[at.y * size.x + at.x] = best;
}

static float2 follow_back(texture2d<float, access::read> flow, constant Carry &c, int2 size, int2 from, float2 q) {
    float4 f = flow.read(uint2(uint(from.x), uint(from.y)));
    float2 p = middle_of(from, size);
    Landing l = lands_at(c, p, f);
    p = float2(p.x + (q.x - l.at.x) * l.grown, p.y + (q.y - l.at.y) * l.grown);
    int2 cell = cell_at(p, size);
    if (!on_grid(size, cell)) {
        return p;
    }
    float4 there = flow.read(uint2(uint(cell.x), uint(cell.y)));
    if (one_surface(near_rank(there.z), near_rank(f.z))) {
        l = lands_at(c, p, there);
        p = float2(p.x + (q.x - l.at.x) * l.grown, p.y + (q.y - l.at.y) * l.grown);
    }
    return p;
}

/// From each cell the way back to the title's picture (x, y), and whether something landed there
/// (z): otherwise it is filled from the closest thing beside it that lies behind.
kernel void smooth_settle(texture2d<float, access::read> flow [[texture(0)]],
                          texture2d<float, access::write> ways [[texture(1)]],
                          device const uint *marks [[buffer(0)]],
                          constant Carry &c [[buffer(1)]],
                          uint2 cell [[thread_position_in_grid]]) {
    int2 size = int2(int(flow.get_width()), int(flow.get_height()));
    int2 at = int2(int(cell.x), int(cell.y));
    float2 q = middle_of(at, size);
    uint mark = mark_at(marks, size, at);
    if (mark != EMPTY) {
        float2 p = follow_back(flow, c, size, texel_in(mark, at), q);
        ways.write(float4(p.x - q.x, p.y - q.y, 1.0, 0.0), cell);
        return;
    }
    const int2 steps[4] = {int2(1, 0), int2(-1, 0), int2(0, 1), int2(0, -1)};
    uint ranks[4] = {0, 0, 0, 0};
    int2 sources[4] = {at, at, at, at};
    int cells[4] = {0, 0, 0, 0};
    uint front = 0;
    for (int i = 0; i < 4; i++) {
        for (int k = 1; k <= SEARCH; k++) {
            int2 beside = int2(at.x + steps[i].x * k, at.y + steps[i].y * k);
            if (!on_grid(size, beside)) {
                break;
            }
            uint m = marks[beside.y * size.x + beside.x];
            if (m != EMPTY) {
                int2 from = texel_in(m, beside);
                ranks[i] = near_rank(flow.read(uint2(uint(from.x), uint(from.y))).z);
                sources[i] = from;
                cells[i] = k;
                front = max(front, ranks[i]);
                break;
            }
        }
    }
    int best = -1;
    for (int pass = 0; pass < 2 && best < 0; pass++) {
        for (int i = 0; i < 4; i++) {
            bool fits = cells[i] > 0 && (pass == 1 || ranks[i] + BEHIND <= front);
            if (fits && (best < 0 || cells[i] < cells[best])) {
                best = i;
            }
        }
    }
    if (best < 0) {
        ways.write(float4(0.0, 0.0, 0.0, 0.0), cell);
        return;
    }
    int2 from = sources[best];
    int beyond = 2 * cells[best] - 1;
    int2 mirrored = int2(at.x + steps[best].x * beyond, at.y + steps[best].y * beyond);
    uint m = mark_at(marks, size, mirrored);
    if (m != EMPTY) {
        int2 there = texel_in(m, mirrored);
        if (near_rank(flow.read(uint2(uint(there.x), uint(there.y))).z) <= ranks[best] + SAME) {
            from = there;
        }
    }
    float2 p = middle_of(from, size);
    ways.write(float4(p.x - q.x, p.y - q.y, 0.0, 0.0), cell);
}

struct Corner {
    float4 position [[position]];
    float2 uv;
};

vertex Corner smooth_vertex(uint i [[vertex_id]]) {
    float2 p = float2(float((i << 1) & 2), float(i & 2));
    Corner o;
    o.position = float4(p.x * 2.0 - 1.0, p.y * 2.0 - 1.0, 0.0, 1.0);
    o.uv = float2(p.x, 1.0 - p.y);
    return o;
}

/// `Ways::at`: where the point `uv` comes from, and whether that is known.
static float4 came_from(texture2d<float> ways, float2 uv, float2 cells) {
    constexpr sampler mixed(filter::linear, address::clamp_to_edge);
    constexpr sampler single(filter::nearest, address::clamp_to_edge);
    float4 between = ways.sample(mixed, uv), own = ways.sample(single, uv);
    float apart = max(abs(between.x - own.x) * cells.x, abs(between.y - own.y) * cells.y);
    float4 way = apart < APART ? between : own;
    return float4(uv.x + way.x, uv.y + way.y, own.z, 0.0);
}

/// The picture at the moment shown, and the title's interface over it as it is.
fragment float4 smooth_fragment(Corner in [[stage_in]],
                                texture2d<float> picture [[texture(0)]],
                                texture2d<float> ways [[texture(1)]],
                                texture2d<float> before [[texture(2)]],
                                texture2d<float> ways_before [[texture(3)]],
                                texture2d<float> overlay [[texture(4)]],
                                constant Sheet &s [[buffer(0)]]) {
    constexpr sampler mixed(filter::linear, address::clamp_to_edge);
    float2 uv = in.uv;
    float4 from = float4(uv.x, uv.y, 1.0, 0.0);
    bool other = false;
    if (s.carried.x > 0.5) {
        from = came_from(ways, uv, s.cells);
        if (from.z < 0.5 && s.carried.y > 0.5) {
            float4 also = came_from(ways_before, uv, s.cells);
            other = also.z > 0.5;
            from = other ? also : from;
        }
    }
    float2 at = float2(from.x, from.y);
    float4 colour = other ? before.sample(mixed, at) : picture.sample(mixed, at);
    if (s.planes.x > 0.5) {
        float4 over = overlay.sample(mixed, uv);
        colour = float4(colour.x + (over.x - colour.x) * over.w, colour.y + (over.y - colour.y) * over.w,
                        colour.z + (over.z - colour.z) * over.w, 1.0);
    }
    return float4(colour.x, colour.y, colour.z, 1.0);
}
"#;
