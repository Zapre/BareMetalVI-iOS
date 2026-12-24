// What src/smooth/shader.rs and late_shader.rs use of Metal's standard library, for a C++ compiler:
// enough to run them one cell after another on the CPU (tests/smooth_shader.rs, tests/late_shader.rs). C headers only, so that any
// compiler takes it with any standard library.
#pragma once
#include <math.h>
#include <stdint.h>
#include <stdlib.h>

// The C library has these outside a namespace, where they would meet Metal's.
#define abs metal_abs
#define floor metal_floor
#define log2 metal_log2
#define sqrt metal_sqrt

#define kernel
#define vertex
#define fragment
#define device
#define constant const

typedef uint32_t uint;

struct float2 {
    float x, y;
    float2() : x(0), y(0) {}
    float2(float x, float y) : x(x), y(y) {}
};
struct float4 {
    float x, y, z, w;
    float4() : x(0), y(0), z(0), w(0) {}
    explicit float4(double v) : x(float(v)), y(float(v)), z(float(v)), w(float(v)) {}
    float4(float x, float y, float z, float w) : x(x), y(y), z(z), w(w) {}
    float operator[](int i) const { return i == 0 ? x : i == 1 ? y : i == 2 ? z : w; }
};
inline float4 operator+(float4 a, float4 b) { return float4(a.x + b.x, a.y + b.y, a.z + b.z, a.w + b.w); }
inline float4 operator-(float4 a, float4 b) { return float4(a.x - b.x, a.y - b.y, a.z - b.z, a.w - b.w); }
inline float4 operator*(float4 a, float s) { return float4(a.x * s, a.y * s, a.z * s, a.w * s); }
inline float4 operator/(float4 a, float s) { return float4(a.x / s, a.y / s, a.z / s, a.w / s); }
inline float4 &operator+=(float4 &a, float4 b) { return a = a + b; }
struct int2 {
    int x, y;
    int2() : x(0), y(0) {}
    int2(int x, int y) : x(x), y(y) {}
};
struct uint2 {
    uint x, y;
    uint2() : x(0), y(0) {}
    uint2(uint x, uint y) : x(x), y(y) {}
};

namespace metal {

inline float log2(float v) { return log2f(v); }
inline float sqrt(float v) { return sqrtf(v); }
/// Metal's conversion of a float to an int stops at the ends of the range, C++'s is undefined there.
inline float floor(float v) {
    float f = floorf(v);
    return f != f ? 0.0f : f < -1.0e9f ? -1.0e9f : f > 1.0e9f ? 1.0e9f : f;
}
inline float abs(float v) { return fabsf(v); }
inline int abs(int v) { return v < 0 ? -v : v; }
template <typename T> T max(T a, T b) { return a < b ? b : a; }
template <typename T> T min(T a, T b) { return b < a ? b : a; }
inline float max(float a, double b) { return max<float>(a, float(b)); }
inline float min(float a, double b) { return min<float>(a, float(b)); }
template <typename T> T clamp(T v, T lo, T hi) { return min(max(v, lo), hi); }
inline float clamp(float v, double lo, double hi) { return clamp<float>(v, float(lo), float(hi)); }
inline float clamp(double v, double lo, double hi) { return clamp<float>(float(v), float(lo), float(hi)); }

typedef uint atomic_uint;
enum memory_order { memory_order_relaxed };
inline void atomic_fetch_max_explicit(atomic_uint *at, uint v, memory_order) {
    if (v > *at) *at = v;
}
inline void atomic_fetch_add_explicit(atomic_uint *at, uint v, memory_order) { *at += v; }
inline uint atomic_load_explicit(const atomic_uint *at, memory_order) { return *at; }

enum class access { sample, read, write };
enum class filter { nearest, linear };
enum class address { clamp_to_edge };
struct sampler {
    bool linear;
    constexpr sampler(filter f, address) : linear(f == filter::linear) {}
};

/// Four floats a texel, over memory of the caller's.
template <typename T, access A = access::sample> struct texture2d {
    float4 *texels;
    int w, h;
    uint get_width() const { return uint(w); }
    uint get_height() const { return uint(h); }
    float4 read(uint2 at) const { return texels[at.y * uint(w) + at.x]; }
    void write(float4 v, uint2 at) const { texels[at.y * uint(w) + at.x] = v; }
    float4 at(int x, int y) const {
        x = x < 0 ? 0 : x >= w ? w - 1 : x;
        y = y < 0 ? 0 : y >= h ? h - 1 : y;
        return texels[y * w + x];
    }
    float4 sample(sampler s, float2 uv) const {
        float x = uv.x * float(w), y = uv.y * float(h);
        if (!s.linear) return at(int(floorf(x)), int(floorf(y)));
        x -= 0.5f;
        y -= 0.5f;
        float left = floorf(x), top = floorf(y), fx = x - left, fy = y - top;
        float4 a = at(int(left), int(top)), b = at(int(left) + 1, int(top));
        float4 c = at(int(left), int(top) + 1), d = at(int(left) + 1, int(top) + 1);
        float r[4];
        for (int i = 0; i < 4; i++) {
            r[i] = (a[i] * (1 - fx) + b[i] * fx) * (1 - fy) + (c[i] * (1 - fx) + d[i] * fx) * fy;
        }
        return float4(r[0], r[1], r[2], r[3]);
    }
};

/// The same with one value a texel, as Metal has depth textures.
template <typename T, access A = access::sample> struct depth2d {
    float4 *texels;
    int w, h;
    float read(uint2 at) const { return texels[at.y * uint(w) + at.x].x; }
};

} // namespace metal
