// What src/gfx/ambient_shader.rs and tools/own-upscale use of Metal's standard library, for a C++ compiler: enough
// to run their kernels one texel after another on the CPU (tests/ambient_shader.rs, tests/upscale_shader.rs). C
// headers only.
#pragma once
#include <math.h>
#include <stdint.h>
#include <stdlib.h>

// The C library has these outside a namespace, where they would meet Metal's.
#define abs metal_abs
#define cos metal_cos
#define exp2 metal_exp2
#define floor metal_floor
#undef isfinite
#define isfinite metal_isfinite
#define ldexp metal_ldexp
#define log2 metal_log2
#define pow metal_pow
#define rint metal_rint
#define round metal_round
#define sin metal_sin
#define sqrt metal_sqrt

#define kernel
#define device
#define constant const

typedef uint32_t uint;

template <typename T> struct vec2 {
    T x, y;
    vec2() : x(0), y(0) {}
    explicit vec2(T v) : x(v), y(v) {}
    template <typename A, typename B> vec2(A x, B y) : x(T(x)), y(T(y)) {}
    template <typename U> explicit vec2(vec2<U> v) : x(T(v.x)), y(T(v.y)) {}
};
template <typename T> struct vec3 {
    union {
        struct { T x, y, z; };
        struct { T r, g, b; };
        vec2<T> xy;
    };
    vec3() : x(0), y(0), z(0) {}
    explicit vec3(T v) : x(v), y(v), z(v) {}
    template <typename A, typename B, typename C> vec3(A x, B y, C z) : x(T(x)), y(T(y)), z(T(z)) {}
    template <typename U> explicit vec3(vec3<U> v) : x(T(v.x)), y(T(v.y)), z(T(v.z)) {}
};
template <typename T> struct vec4 {
    union {
        struct { T x, y, z, w; };
        struct { T r, g, b, a; };
        vec3<T> xyz, rgb;
        vec2<T> xy;
    };
    vec4() : x(0), y(0), z(0), w(0) {}
    explicit vec4(T v) : x(v), y(v), z(v), w(v) {}
    vec4(T x, T y, T z, T w) : x(x), y(y), z(z), w(w) {}
    vec4(vec3<T> v, T w) : x(v.x), y(v.y), z(v.z), w(w) {}
};
typedef vec2<float> float2;
typedef vec3<float> float3;
typedef vec4<float> float4;
typedef vec2<int> int2;
typedef vec2<uint> uint2;
typedef vec3<uint> uint3;
typedef vec4<uint> uint4;

// Metal takes a number of another type beside a vector: `id` keeps it out of the search for T.
template <typename T> struct same { typedef T id; };
#define EACH(op) \
    template <typename T> vec2<T> operator op(vec2<T> a, vec2<T> b) { return vec2<T>(a.x op b.x, a.y op b.y); } \
    template <typename T> vec3<T> operator op(vec3<T> a, vec3<T> b) { return vec3<T>(a.x op b.x, a.y op b.y, a.z op b.z); } \
    template <typename T> vec4<T> operator op(vec4<T> a, vec4<T> b) { return vec4<T>(a.x op b.x, a.y op b.y, a.z op b.z, a.w op b.w); } \
    template <typename T> vec2<T> operator op(vec2<T> a, typename same<T>::id b) { return a op vec2<T>(b); } \
    template <typename T> vec3<T> operator op(vec3<T> a, typename same<T>::id b) { return a op vec3<T>(b); } \
    template <typename T> vec4<T> operator op(vec4<T> a, typename same<T>::id b) { return a op vec4<T>(b); } \
    template <typename T> vec2<T> operator op(typename same<T>::id a, vec2<T> b) { return vec2<T>(a) op b; } \
    template <typename T> vec3<T> operator op(typename same<T>::id a, vec3<T> b) { return vec3<T>(a) op b; } \
    template <typename T> vec4<T> operator op(typename same<T>::id a, vec4<T> b) { return vec4<T>(a) op b; } \
    template <typename V, typename W> V &operator op##=(V &a, W b) { return a = a op b; }
EACH(+)
EACH(-)
EACH(*)
EACH(/)
#undef EACH
template <typename T> vec3<T> operator-(vec3<T> a) { return vec3<T>(-a.x, -a.y, -a.z); }
struct bool2 { bool x, y; };
struct bool3 { bool x, y, z; };
inline bool2 operator==(uint2 a, uint b) { return {a.x == b, a.y == b}; }

namespace metal {

#define ONE(name, c) \
    inline float name(float v) { return c(v); } \
    inline float2 name(float2 v) { return float2(name(v.x), name(v.y)); }
ONE(floor, floorf)
ONE(round, roundf)
ONE(cos, cosf)
ONE(sin, sinf)
ONE(sqrt, sqrtf)
ONE(exp2, exp2f)
ONE(log2, log2f)
ONE(rint, rintf)
ONE(abs, fabsf)
#undef ONE
inline float pow(float a, float b) { return powf(a, b); }
inline float ldexp(float a, int b) { return ldexpf(a, b); }
inline float fract(float v) { return v - floorf(v); }
inline bool3 isfinite(float3 v) { return {v.x - v.x == 0, v.y - v.y == 0, v.z - v.z == 0}; }
inline bool all(bool2 v) { return v.x && v.y; }
inline bool all(bool3 v) { return v.x && v.y && v.z; }

// Of a number and a NaN Metal takes the number.
#define LEAST(T) \
    inline T max(T a, T b) { return a < b || a != a ? b : a; } \
    inline T min(T a, T b) { return b < a || a != a ? b : a; } \
    inline T clamp(T v, T lo, T hi) { return min(max(v, lo), hi); }
LEAST(float)
LEAST(int)
LEAST(uint)
#undef LEAST
#define EACH(V, made) \
    template <typename T> V<T> max(V<T> a, V<T> b) { return made(max); } \
    template <typename T> V<T> min(V<T> a, V<T> b) { return made(min); } \
    template <typename T> V<T> clamp(V<T> v, V<T> lo, V<T> hi) { return min(max(v, lo), hi); }
#define MADE2(f) vec2<T>(f(a.x, b.x), f(a.y, b.y))
#define MADE3(f) vec3<T>(f(a.x, b.x), f(a.y, b.y), f(a.z, b.z))
EACH(vec2, MADE2)
EACH(vec3, MADE3)
#undef EACH
inline float saturate(float v) { return clamp(v, 0.0f, 1.0f); }
template <typename V> V mix(V a, V b, float t) { return a + (b - a) * t; }
inline float dot(float2 a, float2 b) { return a.x * b.x + a.y * b.y; }
inline float dot(float3 a, float3 b) { return a.x * b.x + a.y * b.y + a.z * b.z; }
inline float3 cross(float3 a, float3 b) {
    return float3(a.y * b.z - a.z * b.y, a.z * b.x - a.x * b.z, a.x * b.y - a.y * b.x);
}
inline float3 normalize(float3 v) { return v / sqrtf(dot(v, v)); }

enum class access { sample, read, write, read_write };
enum class filter { nearest, linear };
enum class address { clamp_to_edge };
struct sampler {
    constexpr sampler(filter, address) {}
};

/// Four values a texel, over memory of the caller's; a read outside it ends the program.
template <typename T, access A = access::sample> struct texture2d {
    vec4<T> *texels;
    uint w, h;
    size_t at(uint2 p) const {
        if (!texels || p.x >= w || p.y >= h) exit(5);
        return size_t(p.y) * w + p.x;
    }
    vec4<T> read(uint2 p) const { return texels[at(p)]; }
    void write(vec4<T> v, uint2 p) const { texels[at(p)] = v; }
    uint get_width() const { return w; }
    uint get_height() const { return h; }
    /// Between the four nearest texels, held at the edge.
    vec4<T> sample(sampler, float2 uv) const {
        float x = uv.x * float(w) - 0.5f, y = uv.y * float(h) - 0.5f;
        float left = floorf(x), top = floorf(y);
        auto near = [&](float px, float py) {
            return read(uint2(uint(clamp(px, 0.0f, float(w - 1))), uint(clamp(py, 0.0f, float(h - 1)))));
        };
        vec4<T> above = mix(near(left, top), near(left + 1, top), x - left);
        return mix(above, mix(near(left, top + 1), near(left + 1, top + 1), x - left), y - top);
    }
};
template <typename T, access A = access::sample> struct texture3d {
    vec4<T> *texels;
    uint w, h, d;
    vec4<T> read(uint3 p) const { return texels[(size_t(p.z) * h + p.y) * w + p.x]; }
    void write(vec4<T> v, uint3 p) const { texels[(size_t(p.z) * h + p.y) * w + p.x] = v; }
};
/// The same with one value a texel, as Metal has depth textures.
template <typename T, access A = access::sample> struct depth2d : texture2d<T, A> {
    T read(uint2 p) const { return texture2d<T, A>::read(p).x; }
};

} // namespace metal
