/* Minimal <math.h> for SDK-less arm64 Darwin builds of the lifted code (see ../README.md).
 * clang knows these names as library builtins and expands the ones arm64 has instructions for. */
#pragma once
#define INFINITY __builtin_inff()
#define NAN __builtin_nanf("")
#define HUGE_VAL __builtin_huge_val()
#define isnan(x) __builtin_isnan(x)
#define isinf(x) __builtin_isinf(x)
#define isfinite(x) __builtin_isfinite(x)
#define signbit(x) __builtin_signbit(x)
double sqrt(double); float sqrtf(float);
double fabs(double); float fabsf(float);
double fma(double, double, double); float fmaf(float, float, float);
double floor(double); float floorf(float);
double ceil(double); float ceilf(float);
double trunc(double); float truncf(float);
double round(double); float roundf(float);
double rint(double); float rintf(float);
double nearbyint(double); float nearbyintf(float);
double roundeven(double); float roundevenf(float);
double copysign(double, double); float copysignf(float, float);
double fmin(double, double); float fminf(float, float);
double fmax(double, double); float fmaxf(float, float);
double fmod(double, double); float fmodf(float, float);
double pow(double, double); float powf(float, float);
double exp(double); float expf(float);
double log(double); float logf(float);
double log2(double); float log2f(float);
double sin(double); float sinf(float);
double cos(double); float cosf(float);
double tan(double); float tanf(float);
double atan(double); float atanf(float);
double atan2(double, double); float atan2f(float, float);
double ldexp(double, int); float ldexpf(float, int);
double frexp(double, int *); float frexpf(float, int *);
long lrint(double); long lrintf(float);
long long llrint(double); long long llrintf(float);
