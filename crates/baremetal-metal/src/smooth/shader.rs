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
constant float UNLIKE = 0.25;
constant float2 BETWEEN = float2(0.35, 0.7);
constant float2 BEYOND = float2(0.12, 0.32);
constant float UNSEEN = 0.27;
constant float BETTER = 0.03;
constant float BLACK = 0.03;
constant float BAR = 0.16666667;
constant int ACROSS = 8;
constant int AROUND = 3;
constant float2 DIFFER = float2(0.05, 0.1);
constant int ASKED = 16;
constant float EXPLAINED = 0.34;
constant float ONE_SHOT = 0.82;
constant float INSIDE = 0.4;
constant float TWO_SHOTS = 0.35;
constant float2 OWN = float2(1.0, 3.0);
constant float AGAINST = 24.0;
constant float CONTRADICTS = 0.33;
constant float HERE = 1.5;
constant int STEPS = 4;
constant float STRAY = 4.0;
constant int TILE = 16;
constant float2 LOOSE = float2(0.1, 0.3);

/// `Warp`: its rows, then the fourth column for what goes along with the camera, and how many
/// frames of the title ahead the moment is.
struct Carry {
    float4 rows[3];
    float4 along;
};

/// What the flow pass needs: the way to the camera of the frame before; one over the distance of a
/// depth of 0 and what a depth of 1 adds to it, whether there is a picture before to compare with,
/// and which of the rules for fast turns apply (`Rules::sum`).
struct Before {
    Carry carry;
    float4 depth;
};

/// Whether the rule `bit` (1: `there`, 2: `camera`) is in the sum `rules`.
static bool rule_has(float rules, uint bit) {
    return (uint(rules + 0.5) & bit) != 0;
}

/// Which moment a picture is made for: the cells of the way textures, how much of the newer picture
/// there is in a mix, and whether the picture before it is there to be mixed with.
struct Moment {
    float2 cells;
    float part;
    float two;
};

/// `Flow`.
struct Flow {
    float2 own;
    float near;
    float along;
    float doubt;
    bool hidden;
    bool stands;
    bool bar;
};

struct Landing {
    float2 at;
    float grown;
};

/// `Flow::texel` and `Flow::of`: the last number has `bar`, `stands`, `along`, `hidden` and `doubt`.
static float4 texel_of(Flow f) {
    float flags = (f.bar ? 16.0 : 0.0) + (f.stands ? 8.0 : 0.0) + f.along * 4.0 + (f.hidden ? 2.0 : 0.0);
    return float4(f.own.x, f.own.y, f.near, flags + f.doubt);
}

static Flow flow_in(float4 texel) {
    Flow f;
    f.own = float2(texel.x, texel.y);
    f.near = texel.z;
    f.bar = texel.w >= 16.0;
    float rest = f.bar ? texel.w - 16.0 : texel.w;
    f.stands = rest >= 8.0;
    rest = f.stands ? rest - 8.0 : rest;
    f.along = rest >= 4.0 ? 1.0 : 0.0;
    rest = rest - f.along * 4.0;
    f.hidden = rest >= 2.0;
    f.doubt = f.hidden ? rest - 2.0 : rest;
    return f;
}

static float trust_in(float doubt, float ahead) {
    float2 range = ahead > 0.0 ? BEYOND : BETWEEN;
    return 1.0 - clamp((doubt - range.x) / (range.y - range.x), 0.0, 1.0);
}

/// `Flow::by_camera`, for pictures that are unlike (`shots` 1).
static Flow taken_as(Flow f, int shots) {
    if (shots == 1) {
        if (!f.stands) {
            f.own = float2(0.0, 0.0);
        }
        f.doubt = 0.0;
        f.hidden = false;
    }
    return f;
}

/// `far`.
static float far_of(float2 v, int2 size) {
    float x = v.x, y = v.y * (float(size.y) / float(size.x));
    return sqrt(x * x + y * y) * 640.0;
}

/// `Flow::moves`.
static float moves_of(Flow f, int2 size) {
    return clamp((far_of(f.own, size) - OWN.x) / (OWN.y - OWN.x), 0.0, 1.0);
}

/// `Image::at`.
static float4 colour_at(texture2d<float> picture, float2 uv) {
    constexpr sampler mixed(filter::linear, address::clamp_to_edge);
    return picture.sample(mixed, uv);
}

static float unlike(float4 a, float4 b) {
    return max(max(abs(a.x - b.x), abs(a.y - b.y)), abs(a.z - b.z));
}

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

static Landing lands_at(constant Carry &c, float2 p, Flow flow) {
    Landing l = carried_by(c, p, flow.near, flow.along);
    l.at = float2(l.at.x + flow.own.x * c.along.w, l.at.y + flow.own.y * c.along.w);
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

/// `Field::tiles`, for one side.
static int tiles_of(int cells) {
    return (cells + TILE - 1) / TILE;
}

/// The last word of the grid: the texels that speak against the camera (`Field::asked`).
static int against_at(int2 size) {
    return size.x * size.y + 1 + tiles_of(size.x) * tiles_of(size.y);
}

static float tile_in(device const uint *marks, int2 size, int x, int y) {
    int2 tiles = int2(tiles_of(size.x), tiles_of(size.y));
    x = clamp(x, 0, tiles.x - 1);
    y = clamp(y, 0, tiles.y - 1);
    int cells = min(size.x - x * TILE, TILE) * min(size.y - y * TILE, TILE);
    return float(marks[size.x * size.y + 1 + y * tiles.x + x]) / float(cells);
}

/// `Field::steady`.
static float steady(device const uint *marks, int2 size, int2 cell) {
    float2 at = float2((float(cell.x) + 0.5) / float(TILE) - 0.5, (float(cell.y) + 0.5) / float(TILE) - 0.5);
    int x = int(floor(at.x)), y = int(floor(at.y));
    float fx = at.x - float(x), fy = at.y - float(y);
    float a = tile_in(marks, size, x, y), b = tile_in(marks, size, x, y + 1);
    float top = a + (tile_in(marks, size, x + 1, y) - a) * fx;
    float low = b + (tile_in(marks, size, x + 1, y + 1) - b) * fx;
    float share = top + (low - top) * fy;
    return 1.0 - clamp((share - LOOSE.x) / (LOOSE.y - LOOSE.x), 0.0, 1.0);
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

/// `flow`: `was` is where the title says the point was, if it says so (`told`).
static Flow own_flow(constant Carry &c, float2 p, bool told, float2 was, float near) {
    Flow f;
    f.own = float2(0.0, 0.0);
    f.near = near;
    f.along = 0.0;
    f.doubt = 0.0;
    f.hidden = false;
    f.stands = false;
    f.bar = false;
    if (told) {
        float2 still = carried_by(c, p, near, 0.0).at;
        float2 with = carried_by(c, p, near, 1.0).at;
        still = float2(still.x - was.x, still.y - was.y);
        with = float2(with.x - was.x, with.y - was.y);
        bool along = with.x * with.x + with.y * with.y < still.x * still.x + still.y * still.y;
        float2 own = along ? with : still;
        bool real = abs(own.x) <= 1.0 && abs(own.y) <= 1.0;
        f.own = float2(real ? own.x : 0.0, real ? own.y : 0.0);
        f.along = along ? 1.0 : 0.0;
    }
    return f;
}

/// Whether the picture before has something nearer at `p` than `rank`, or ends.
static bool covered(texture2d<float, access::read> flows, int2 size, float2 p, uint rank) {
    int2 cell = cell_at(p, size);
    if (!on_grid(size, cell)) {
        return true;
    }
    return near_rank(flows.read(uint2(uint(cell.x), uint(cell.y))).z) > rank + SAME;
}

/// `both_black`.
static bool both_black(texture2d<float> now, texture2d<float> was, float2 p) {
    float4 none = float4(0.0, 0.0, 0.0, 0.0);
    return max(unlike(colour_at(now, p), none), unlike(colour_at(was, p), none)) < BLACK;
}

/// `Pair::bar`, for bars that lie `across` the picture or stand upright at its sides.
static bool in_bar(texture2d<float> now, texture2d<float> was, int n, int i, bool across) {
    int next = clamp(2 * i < n ? i - 1 : i + 1, 0, n - 1);
    float line = (float(next) + 0.5) / float(n);
    if (min(line, 1.0f - line) >= BAR) {
        return false;
    }
    for (int k = 0; k < ACROSS; k++) {
        float part = (float(k) + 0.5) / float(ACROSS);
        float2 p = across ? float2(part, line) : float2(line, part);
        float2 opposite = across ? float2(part, 1.0 - line) : float2(1.0 - line, part);
        if (!both_black(now, was, p) || !both_black(now, was, opposite)) {
            return false;
        }
    }
    return true;
}

/// `Planes::tested`.
template <typename Depth>
static Flow flow_of(texture2d<float, access::read> motion, Depth depth, texture2d<float> now,
                    texture2d<float> was, texture2d<float, access::read> flows, constant Before &b, int2 size,
                    uint2 cell) {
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
    float2 p = middle_of(at, size);
    float2 from = float2(p.x + moved.x / float(size.x), p.y + moved.y / float(size.y));
    Flow told = own_flow(b.carry, p, moved.x > UNWRITTEN, from, near);
    if (b.depth.z < 0.5) {
        told.doubt = 1.0;
        return told;
    }
    Landing back = lands_at(b.carry, p, told);
    float2 before = back.at;
    float2 moves = float2(before.x - p.x, before.y - p.y);
    uint rank = near_rank(near);
    // How near it was there, and whether it was behind that camera: not in the picture then.
    bool afar = rule_has(b.depth.w, 1);
    bool behind = afar && !(back.grown > 0.0);
    uint had = afar && !behind ? near_rank(near / back.grown) : rank;
    float2 moving = float2(0.0, 0.0), standing = float2(0.0, 0.0);
    const int2 around[5] = {int2(0, 0), int2(AROUND, 0), int2(-AROUND, 0), int2(0, AROUND), int2(0, -AROUND)};
    for (int i = 0; i < 5; i++) {
        int2 beside = int2(clamp(at.x + around[i].x, 0, size.x - 1), clamp(at.y + around[i].y, 0, size.y - 1));
        float other = b.depth.x + depth_in(depth, uint2(uint(beside.x), uint(beside.y))) * b.depth.y;
        if (!one_surface(near_rank(other), rank)) {
            continue;
        }
        float2 q = middle_of(beside, size);
        float2 there = float2(q.x + moves.x, q.y + moves.y);
        float4 colour = colour_at(now, q), old = colour_at(was, q);
        standing = float2(standing.x + unlike(colour, old), standing.y + 1.0);
        if (!(behind || covered(flows, size, there, had))) {
            moving = float2(moving.x + unlike(colour, colour_at(was, there)), moving.y + 1.0);
        }
    }
    bool bar = in_bar(now, was, size.x, int(cell.x), false) || in_bar(now, was, size.y, int(cell.y), true);
    bool black = bar && both_black(now, was, p);
    float stands = standing.x / standing.y;
    float goes = moving.y > 0.0 ? moving.x / moving.y : UNSEEN * UNLIKE;
    // It stands on the screen only if that explains the pictures.
    bool explains = !rule_has(b.depth.w, 2) || min(stands / UNLIKE, 1.0) <= EXPLAINED;
    if (black || (stands + BETTER < goes && explains)) {
        told = own_flow(b.carry, p, true, p, near);
        told.doubt = min(stands / UNLIKE, 1.0);
        told.stands = true;
        told.bar = bar;
        return told;
    }
    told.doubt = min(goes / UNLIKE, 1.0);
    told.hidden = behind || covered(flows, size, before, had);
    told.bar = bar;
    return told;
}

/// Once a frame of the title: its motion vectors (render pixels, from now to the frame before) and
/// depth become the flow texture, held against its picture and the one before (`was`, whose flow
/// texture is `flows`).
kernel void smooth_flow(texture2d<float, access::read> motion [[texture(0)]],
                        texture2d<float, access::read> depth [[texture(1)]],
                        texture2d<float, access::write> flow [[texture(2)]],
                        texture2d<float> now [[texture(3)]],
                        texture2d<float> was [[texture(4)]],
                        texture2d<float, access::read> flows [[texture(5)]],
                        constant Before &b [[buffer(0)]],
                        uint2 cell [[thread_position_in_grid]]) {
    int2 size = int2(int(flow.get_width()), int(flow.get_height()));
    flow.write(texel_of(flow_of(motion, depth, now, was, flows, b, size, cell)), cell);
}

/// The same from a depth plane of a depth format.
kernel void smooth_flow_depth(texture2d<float, access::read> motion [[texture(0)]],
                              depth2d<float, access::read> depth [[texture(1)]],
                              texture2d<float, access::write> flow [[texture(2)]],
                              texture2d<float> now [[texture(3)]],
                              texture2d<float> was [[texture(4)]],
                              texture2d<float, access::read> flows [[texture(5)]],
                              constant Before &b [[buffer(0)]],
                              uint2 cell [[thread_position_in_grid]]) {
    int2 size = int2(int(flow.get_width()), int(flow.get_height()));
    flow.write(texel_of(flow_of(motion, depth, now, was, flows, b, size, cell)), cell);
}

kernel void smooth_clear(device uint *marks [[buffer(0)]], uint at [[thread_position_in_grid]]) {
    marks[at] = EMPTY;
}

/// `Field::shots`: 0 for one shot, 1 for one shot of unlike pictures (carried by the camera alone), 2
/// for two shots. `count` and `against`: what `smooth_ask` counted.
static int shots_of(uint count, uint against, int2 size, float rules) {
    int asked = ((size.x + ASKED / 2 - 1) / ASKED) * ((size.y + ASKED / 2 - 1) / ASKED);
    float inside = float(count & 65535), explained = float(count >> 16);
    bool unalike = explained < ONE_SHOT * inside;
    bool few = inside < INSIDE * float(asked);
    if (!rule_has(rules, 2)) {
        return unalike || few ? 2 : 0;
    }
    if (few || explained < TWO_SHOTS * inside || (unalike && float(against) > CONTRADICTS * inside)) {
        return 2;
    }
    return unalike ? 1 : 0;
}

/// `Field::looks`. `older`: the flows of the picture before; `before`: the way to its camera.
static float looks(texture2d<float, access::read> older, constant Carry &before, int2 size, float2 p, Flow f,
                   float rules) {
    float moves = moves_of(f, size);
    if (!rule_has(rules, 2) || moves >= 1.0) {
        return 1.0;
    }
    Landing was = lands_at(before, p, f);
    int2 there = cell_at(was.at, size);
    if (!(was.grown > 0.0) || !on_grid(size, there)) {
        return 1.0;
    }
    uint had = near_rank(older.read(uint2(uint(there.x), uint(there.y))).z);
    return one_surface(had, near_rank(f.near / was.grown)) ? moves : 1.0;
}

/// `Field::trust`.
static float trust_of(texture2d<float, access::read> older, constant Carry &before, int2 size, float2 p, Flow f,
                      float ahead, float rules) {
    float trust = trust_in(f.doubt, ahead);
    float moves = trust < 1.0 ? looks(older, before, size, p, f, rules) : 1.0;
    return moves < 1.0 ? 1.0 - (1.0 - trust) * moves : trust;
}

/// `Field::asked`: the word after the grid counts, of the texels asked, those that were not outside
/// before, and in its upper half those of them whose movement is explained. The last word of all
/// counts those of them that speak against the camera (`Flow::against`). One thread for each texel
/// asked; `before` is the way to the camera of the frame before, whether its picture helps or not.
kernel void smooth_ask(texture2d<float, access::read> flow [[texture(0)]],
                       device atomic_uint *marks [[buffer(0)]],
                       constant Carry &before [[buffer(2)]],
                       constant float4 &rule [[buffer(3)]],
                       uint2 cell [[thread_position_in_grid]]) {
    int2 size = int2(int(flow.get_width()), int(flow.get_height()));
    int2 from = int2(int(cell.x) * ASKED + ASKED / 2, int(cell.y) * ASKED + ASKED / 2);
    if (!on_grid(size, from)) {
        return;
    }
    Flow f = flow_in(flow.read(uint2(uint(from.x), uint(from.y))));
    Landing was = lands_at(before, middle_of(from, size), f);
    int2 there = cell_at(was.at, size);
    int edge = rule_has(rule.x, 1) ? 1 : 0;
    if (was.grown > 0.0 && there.x >= edge && there.y >= edge && there.x < size.x - edge &&
        there.y < size.y - edge) {
        uint count = f.hidden || f.doubt > EXPLAINED ? 1 : 65537;
        atomic_fetch_add_explicit(&marks[size.x * size.y], count, memory_order_relaxed);
        if (!f.stands && far_of(f.own, size) > AGAINST) {
            atomic_fetch_add_explicit(&marks[against_at(size)], 1, memory_order_relaxed);
        }
    }
}

/// Each texel to the cell where it is at the moment shown; the nearest thing stays. The words after
/// the grid and its count are the tiles of `Field::loose`. `older`: the flows of the picture before.
kernel void smooth_land(texture2d<float, access::read> flow [[texture(0)]],
                        texture2d<float, access::read> older [[texture(1)]],
                        device atomic_uint *marks [[buffer(0)]],
                        constant Carry &c [[buffer(1)]],
                        constant Carry &before [[buffer(2)]],
                        constant float4 &rule [[buffer(3)]],
                        uint2 cell [[thread_position_in_grid]]) {
    int2 size = int2(int(flow.get_width()), int(flow.get_height()));
    int2 from = int2(int(cell.x), int(cell.y));
    uint count = atomic_load_explicit(&marks[size.x * size.y], memory_order_relaxed);
    uint against = atomic_load_explicit(&marks[against_at(size)], memory_order_relaxed);
    Flow f = taken_as(flow_in(flow.read(cell)), shots_of(count, against, size, rule.x));
    float2 p = middle_of(from, size);
    Landing l = lands_at(c, p, f);
    if (!f.hidden && f.doubt > EXPLAINED && looks(older, before, size, p, f, rule.x) > 0.0) {
        Landing was = lands_at(before, p, f);
        const int2 places[3] = {from, cell_at(l.at, size), cell_at(was.at, size)};
        const bool there[3] = {true, l.grown > 0.0, was.grown > 0.0};
        int last = -1;
        for (int i = 0; i < 3; i++) {
            if (there[i] && on_grid(size, places[i])) {
                int tile = places[i].y / TILE * tiles_of(size.x) + places[i].x / TILE;
                if (tile != last) {
                    atomic_fetch_add_explicit(&marks[size.x * size.y + 1 + tile], 1, memory_order_relaxed);
                }
                last = tile;
            }
        }
    }
    if (!(l.grown > 0.0)) {
        return;
    }
    int2 to = cell_at(l.at, size);
    if (on_grid(size, to)) {
        uint mark = mark_for(near_rank(f.near / l.grown), from, to);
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
                (best == EMPTY || rank_in(mark) > rank_in(best) + SAME)) {
                best = mark_for(rank_in(mark), texel_in(mark, k < 2 ? less : one), at);
            }
        }
    }
    closed[at.y * size.x + at.x] = best;
}

/// `back`.
static float2 point_behind(constant Carry &c, float2 p, Flow f, float2 q) {
    Landing l = lands_at(c, p, f);
    return float2(p.x + (q.x - l.at.x) * l.grown, p.y + (q.y - l.at.y) * l.grown);
}

static bool within(float2 p) {
    return p.x >= 0.0 && p.x <= 1.0 && p.y >= 0.0 && p.y <= 1.0;
}

/// `Field::carried_from`. `older`: the flows of the picture before; `before`: the way to its camera;
/// `its`: its way to the moment shown.
static bool carried_from(texture2d<float, access::read> older, constant Carry &before, constant Carry &its,
                         int2 size, float2 p, Flow f, float2 q) {
    if (f.stands) {
        return true;
    }
    Landing was = lands_at(before, p, f);
    int2 there = cell_at(was.at, size);
    if (!(was.grown > 0.0) || !on_grid(size, there)) {
        return false;
    }
    Flow it = taken_as(flow_in(older.read(uint2(uint(there.x), uint(there.y)))), 1);
    if (one_surface(near_rank(it.near), near_rank(f.near / was.grown))) {
        return true;
    }
    Landing l = lands_at(its, was.at, it);
    float off = max(abs(l.at.x - q.x) * float(size.x), abs(l.at.y - q.y) * float(size.y));
    return l.grown > 0.0 && off <= HERE;
}

/// From each cell the way to the title's picture (x, y) and to the one before it (z, w), and what is
/// known of them: how far they are to be trusted (x), and which of the two pictures shows what is
/// there (y): 1 the title's, 2 the one before, 3 both, and 4 more in or beside a film's black bar.
/// `loose`: the buffer `smooth_ask` and `smooth_land` wrote, for the count and the tiles after its
/// grid.
kernel void smooth_settle(texture2d<float, access::read> flow [[texture(0)]],
                          texture2d<float, access::write> ways [[texture(1)]],
                          texture2d<float, access::write> known [[texture(2)]],
                          texture2d<float, access::read> older [[texture(3)]],
                          device const uint *marks [[buffer(0)]],
                          constant Carry &c [[buffer(1)]],
                          constant Carry &before [[buffer(2)]],
                          constant Carry &its [[buffer(3)]],
                          device const uint *loose [[buffer(4)]],
                          constant float4 &rule [[buffer(5)]],
                          uint2 cell [[thread_position_in_grid]]) {
    int2 size = int2(int(flow.get_width()), int(flow.get_height()));
    int2 at = int2(int(cell.x), int(cell.y));
    float2 q = middle_of(at, size);
    int shots = shots_of(loose[size.x * size.y], loose[against_at(size)], size, rule.x);
    bool camera = rule_has(rule.x, 2);
    Flow own = taken_as(flow_in(flow.read(cell)), shots);
    float bar = own.bar ? 4.0 : 0.0;
    uint mark = mark_at(marks, size, at);
    int2 from = at;
    float least = 1.0;
    if (mark != EMPTY) {
        from = texel_in(mark, at);
    } else {
        const int2 steps[4] = {int2(1, 0), int2(-1, 0), int2(0, 1), int2(0, -1)};
        uint ranks[4] = {0, 0, 0, 0};
        int2 sources[4] = {at, at, at, at};
        int cells[4] = {0, 0, 0, 0};
        float trusts[4] = {1.0, 1.0, 1.0, 1.0};
        uint front = 0;
        for (int i = 0; i < 4; i++) {
            for (int k = 1; k <= SEARCH; k++) {
                int2 beside = int2(at.x + steps[i].x * k, at.y + steps[i].y * k);
                if (!on_grid(size, beside)) {
                    break;
                }
                uint m = marks[beside.y * size.x + beside.x];
                if (m != EMPTY) {
                    int2 there = texel_in(m, beside);
                    Flow side = taken_as(flow_in(flow.read(uint2(uint(there.x), uint(there.y)))), shots);
                    // What stands on the screen does not go on where nothing of it is.
                    if (!camera || side.stands == own.stands) {
                        ranks[i] = near_rank(side.near);
                        trusts[i] = trust_of(older, before, size, middle_of(there, size), side, c.along.w, rule.x);
                        sources[i] = there;
                        cells[i] = k;
                        front = max(front, ranks[i]);
                    }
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
            known.write(float4(0.0, bar, 0.0, 0.0), cell);
            return;
        }
        from = sources[best];
        for (int i = 0; i < 4; i++) {
            if (cells[i] > 0 && ranks[i] <= ranks[best] + SAME) {
                least = min(least, trusts[i]);
            }
        }
    }
    Flow f = taken_as(flow_in(flow.read(uint2(uint(from.x), uint(from.y)))), shots);
    float2 p = q;
    float seen = 2.0;
    float trust = least;
    if (mark != EMPTY) {
        // `Field::follow`.
        p = point_behind(c, middle_of(from, size), f, q);
        int2 there = cell_at(p, size);
        if (on_grid(size, there)) {
            Flow g = taken_as(flow_in(flow.read(uint2(uint(there.x), uint(there.y)))), shots);
            if (one_surface(near_rank(g.near), near_rank(f.near))) {
                p = point_behind(c, p, g, q);
                f = g;
            }
        }
        bool shows = shots == 1 ? carried_from(older, before, its, size, p, f, q) : !f.hidden;
        seen = shows ? 3.0 : 1.0;
        trust = trust_of(older, before, size, p, f, c.along.w, rule.x);
    } else {
        p = point_behind(c, q, f, q);
        if (camera) {
            // In a fast turn the point is far from here, and one step falls short.
            for (int i = 1; i < STEPS; i++) {
                p = point_behind(c, p, f, q);
            }
        }
    }
    Landing l = lands_at(before, p, f);
    float2 was = l.at;
    if (mark == EMPTY) {
        int2 there = cell_at(was, size);
        bool shows = l.grown > 0.0 && on_grid(size, there);
        if (shows) {
            Flow g = taken_as(flow_in(older.read(uint2(uint(there.x), uint(there.y)))), shots);
            // Beyond the edge of the title's picture nothing of it covers what was there.
            bool beyond = camera && !within(p);
            bool nearer = near_rank(g.near) > near_rank(f.near / l.grown) + SAME;
            shows = (beyond || !nearer) && g.stands == f.stands;
            float2 comes = lands_at(its, was, g).at;
            float off = max(abs(comes.x - q.x) * float(size.x), abs(comes.y - q.y) * float(size.y));
            trust *= 1.0 - clamp(off / STRAY - 1.0, 0.0, 1.0);
        }
        seen = shows ? 2.0 : 0.0;
    }
    float holds = steady(loose, size, at);
    if (holds < 1.0 && 1.0 + c.along.w >= 0.5) {
        // `Field::settle`: what the title's picture has here may be shown elsewhere already.
        Landing goes = lands_at(c, q, own);
        int2 there = cell_at(goes.at, size);
        if (!own.hidden && own.doubt <= EXPLAINED && goes.grown > 0.0 && on_grid(size, there)) {
            holds = max(holds, steady(loose, size, there));
        }
    }
    trust *= holds;
    ways.write(float4(p.x - q.x, p.y - q.y, was.x - q.x, was.y - q.y), cell);
    known.write(float4(trust, seen + bar, 0.0, 0.0), cell);
}

static float2 way_at(float2 mixed, float2 own, float2 cells) {
    float off = max(abs(mixed.x - own.x) * cells.x, abs(mixed.y - own.y) * cells.y);
    return off < APART ? mixed : own;
}

static float4 mix_of(float4 from, float4 to, float part) {
    return float4(from.x + (to.x - from.x) * part, from.y + (to.y - from.y) * part,
                  from.z + (to.z - from.z) * part, 1.0);
}

/// `one_of`.
static float4 one_of(float4 a, float4 b, float part) {
    float differ = clamp((unlike(a, b) - DIFFER.x) / DIFFER.y, 0.0, 1.0);
    float more = part >= 0.5 ? 1.0 : 0.0;
    return mix_of(a, b, part + (more - part) * differ);
}

/// `shown`: the title's picture (`now`) and the one before it (`was`) at the moment between them, or
/// the newest a little after it. `marks`: the grid `smooth_land` wrote, for the count after it.
kernel void smooth_between(texture2d<float> now [[texture(0)]],
                           texture2d<float> was [[texture(1)]],
                           texture2d<float> ways [[texture(2)]],
                           texture2d<float> known [[texture(3)]],
                           texture2d<float, access::write> shown [[texture(4)]],
                           device const uint *marks [[buffer(0)]],
                           constant Moment &m [[buffer(1)]],
                           constant float4 &rule [[buffer(2)]],
                           uint2 cell [[thread_position_in_grid]]) {
    constexpr sampler mixed(filter::linear, address::clamp_to_edge);
    constexpr sampler single(filter::nearest, address::clamp_to_edge);
    float2 q = middle_of(int2(int(cell.x), int(cell.y)), int2(int(shown.get_width()), int(shown.get_height())));
    bool two = m.two > 0.5;
    int2 size = int2(int(m.cells.x), int(m.cells.y));
    if (shots_of(marks[size.x * size.y], marks[against_at(size)], size, rule.x) == 2) {
        float4 one = two && m.part < 0.5 ? colour_at(was, q) : colour_at(now, q);
        shown.write(float4(one.x, one.y, one.z, 1.0), cell);
        return;
    }
    float4 between = ways.sample(mixed, q), own = ways.sample(single, q);
    float2 to = way_at(float2(between.x, between.y), float2(own.x, own.y), m.cells);
    float2 back = way_at(float2(between.z, between.w), float2(own.z, own.w), m.cells);
    float2 from = float2(q.x + to.x, q.y + to.y), before = float2(q.x + back.x, q.y + back.y);
    float trust = known.sample(mixed, q).x;
    int seen = int(floor(known.sample(single, q).y + 0.5));
    if (seen >= 4) {
        // In a film's bar what both pictures show black stays so, whatever lands on it.
        seen = seen - 4;
        float4 here = colour_at(now, q), there = two ? colour_at(was, q) : here;
        float4 none = float4(0.0, 0.0, 0.0, 0.0);
        if (max(unlike(here, none), unlike(there, none)) < BLACK) {
            here = two ? one_of(there, here, m.part) : here;
            shown.write(float4(here.x, here.y, here.z, 1.0), cell);
            return;
        }
    }
    bool has_new = seen % 2 == 1 && within(from);
    bool has_old = two && seen >= 2 && within(before);
    float4 made = float4(0.0, 0.0, 0.0, 0.0), older = made, newer = made;
    if (has_new) {
        newer = colour_at(now, from);
    }
    if (has_old) {
        older = colour_at(was, before);
    }
    if (!(has_new && has_old && unlike(older, newer) <= DIFFER.x)) {
        // One of them may come out of a film's bar, which hides what goes there.
        has_new = has_new && known.sample(single, from).y < 3.5;
        has_old = has_old && known.sample(single, before).y < 3.5;
    }
    if (has_new && has_old) {
        made = one_of(older, newer, m.part);
    } else if (has_new) {
        made = newer;
    } else if (has_old) {
        made = older;
    } else {
        trust = 0.0;
    }
    // Where the movement is beyond doubt the pictures are not looked at a second time.
    if (trust < 1.0) {
        float4 plain = colour_at(now, q);
        if (two) {
            plain = one_of(colour_at(was, q), plain, m.part);
        }
        made = trust > 0.0 ? one_of(plain, made, trust) : plain;
    }
    shown.write(float4(made.x, made.y, made.z, 1.0), cell);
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

/// The picture made, or the title's own, and the title's interface over it as it is (`planes.x`:
/// there is one).
fragment float4 smooth_fragment(Corner in [[stage_in]],
                                texture2d<float> picture [[texture(0)]],
                                texture2d<float> overlay [[texture(1)]],
                                constant float4 &planes [[buffer(0)]]) {
    float2 uv = in.uv;
    float4 colour = colour_at(picture, uv);
    if (planes.x > 0.5) {
        float4 over = colour_at(overlay, uv);
        colour = mix_of(colour, over, over.w);
    }
    return float4(colour.x, colour.y, colour.z, 1.0);
}
"#;
