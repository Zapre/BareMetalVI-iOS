#pragma once
#ifdef __cplusplus
extern "C" {
#endif
#define NAN __builtin_nanf("")
#define INFINITY __builtin_inff()
#define HUGE_VAL __builtin_huge_val()
#define isnan(x) __builtin_isnan(x)
#define isinf(x) __builtin_isinf(x)
#define isfinite(x) __builtin_isfinite(x)
#define signbit(x) __builtin_signbit(x)
double sqrt(double x); float sqrtf(float x);
double fabs(double x); float fabsf(float x);
double floor(double x); float floorf(float x);
double ceil(double x); float ceilf(float x);
double trunc(double x); float truncf(float x);
double round(double x); float roundf(float x);
double nearbyint(double x); float nearbyintf(float x);
double rint(double x); float rintf(float x);
long lrint(double x); long lrintf(float x);
long long llrint(double x); long long llrintf(float x);
double fma(double a, double b, double c); float fmaf(float a, float b, float c);
double fmod(double a, double b); float fmodf(float a, float b);
double copysign(double a, double b); float copysignf(float a, float b);
double fmin(double a, double b); float fminf(float a, float b);
double fmax(double a, double b); float fmaxf(float a, float b);
double pow(double a, double b); float powf(float a, float b);
double exp(double x); float expf(float x);
double exp2(double x); float exp2f(float x);
double log(double x); float logf(float x);
double log2(double x); float log2f(float x);
double log10(double x); float log10f(float x);
double sin(double x); float sinf(float x);
double cos(double x); float cosf(float x);
double tan(double x); float tanf(float x);
double asin(double x); float asinf(float x);
double acos(double x); float acosf(float x);
double atan(double x); float atanf(float x);
double atan2(double y, double x); float atan2f(float y, float x);
double ldexp(double x, int e); float ldexpf(float x, int e);
double frexp(double x, int* e); float frexpf(float x, int* e);
double modf(double x, double* i); float modff(float x, float* i);
#ifdef __cplusplus
}
#endif
