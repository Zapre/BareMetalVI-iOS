// bcert: entropy reduction (bc7enc_rdo's ERT) of a raw BC block stream, measured against the stream's own decode.
// Blocks are taken in stored order (a console texture's tiled order keeps neighbours close, which is what the
// LZ window sees). Library: bcert_run (DLL export, used by tools/phonepack2.py); CLI with -DBCERT_MAIN:
//   bcert FORMAT LAMBDA IN OUT [window]   FORMAT 1 BC1, 3 BC3, 4 BC4, 5 BC5, 7 BC7
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <cmath>
#include <vector>
#include <mutex>
#include "ert.h"
#include "rgbcx.h"
#include "bc7decomp.h"

static bool un_bc7(const void* b, ert::color_rgba* p, uint32_t, void*) { return bc7decomp::unpack_bc7((const uint8_t*)b, (bc7decomp::color_rgba*)p); }
static bool un_bc1(const void* b, ert::color_rgba* p, uint32_t, void*) { rgbcx::unpack_bc1(b, p, true); return true; }
static bool un_bc4(const void* b, ert::color_rgba* p, uint32_t, void*) {
  uint8_t v[16];
  rgbcx::unpack_bc4(b, v, 1);
  for (int i = 0; i < 16; i++) { p[i].m_c[0] = v[i]; p[i].m_c[1] = p[i].m_c[2] = 0; p[i].m_c[3] = 255; }
  return true;
}

struct Plane { uint32_t at, size, comps; ert::pUnpack_block_func un; };

static bool planes_of(int fmt, std::vector<Plane>& planes) {
  switch (fmt) {
    case 1: planes = {{0, 8, 3, un_bc1}}; return true;
    case 3: planes = {{0, 8, 1, un_bc4}, {8, 8, 3, un_bc1}}; return true;
    case 4: planes = {{0, 8, 1, un_bc4}}; return true;
    case 5: planes = {{0, 8, 1, un_bc4}, {8, 8, 1, un_bc4}}; return true;
    case 7: planes = {{0, 16, 4, un_bc7}}; return true;
  }
  return false;
}

// Rewrites `data` (len bytes of blocks) in place; returns blocks modified (-1: format not handled) and the PSNR of
// the result against the original decode (99 when identical).
extern "C" __declspec(dllexport) int bcert_run(int fmt, float lambda, uint8_t* data, size_t len, uint32_t window, double* psnr) {
  static std::once_flag once;
  std::call_once(once, [] { rgbcx::init(); });
  std::vector<Plane> planes;
  if (!planes_of(fmt, planes)) return -1;
  const uint32_t bs = (fmt == 1 || fmt == 4) ? 8 : 16;
  const uint32_t n = (uint32_t)(len / bs);
  std::vector<uint8_t> orig(data, data + (size_t)n * bs);
  ert::reduce_entropy_params p;
  p.m_lambda = lambda;
  p.m_lookback_window_size = window ? window : 256;
  p.m_smooth_block_max_mse_scale = fmt == 7 ? 15.0f + 35.0f * std::min(1.0f, lambda / 4.0f) : 10.0f;
  uint32_t modified = 0;
  for (const Plane& pl : planes) {
    std::vector<ert::color_rgba> px((size_t)n * 16);
    for (uint32_t i = 0; i < n; i++) pl.un(&orig[(size_t)i * bs + pl.at], &px[(size_t)i * 16], i, nullptr);
    if (pl.comps == 3) for (auto& c : px) c.m_c[3] = 255;
    for (uint32_t c = 0; c < 4; c++) p.m_color_weights[c] = c < pl.comps ? 1 : 0;
    uint32_t m = 0;
    if (n) ert::reduce_entropy(data + pl.at, n, bs, pl.size, 4, 4, pl.comps, px.data(), p, m, pl.un, nullptr);
    modified += m;
  }
  double se = 0; uint64_t cnt = 0;
  for (uint32_t i = 0; i < n; i++)
    for (const Plane& pl : planes) {
      ert::color_rgba a[16], b[16];
      pl.un(&orig[(size_t)i * bs + pl.at], a, i, nullptr);
      pl.un(&data[(size_t)i * bs + pl.at], b, i, nullptr);
      for (int k = 0; k < 16; k++)
        for (uint32_t c = 0; c < pl.comps; c++) { double e = (double)a[k].m_c[c] - b[k].m_c[c]; se += e * e; cnt++; }
    }
  double mse = cnt ? se / cnt : 0;
  if (psnr) *psnr = mse > 0 ? 10 * std::log10(255.0 * 255.0 / mse) : 99;
  return (int)modified;
}

#ifdef BCERT_MAIN
int main(int argc, char** argv) {
  if (argc < 5) { fprintf(stderr, "usage: bcert FORMAT LAMBDA IN OUT [window]\n"); return 2; }
  FILE* f = fopen(argv[3], "rb");
  if (!f) return 3;
  std::vector<uint8_t> d;
  { uint8_t buf[1 << 16]; size_t k; while ((k = fread(buf, 1, sizeof buf, f)) > 0) d.insert(d.end(), buf, buf + k); }
  fclose(f);
  double psnr = 0;
  int m = bcert_run(atoi(argv[1]), (float)atof(argv[2]), d.data(), d.size(), argc > 5 ? atoi(argv[5]) : 256, &psnr);
  if (m < 0) { fprintf(stderr, "format not handled\n"); return 4; }
  FILE* o = fopen(argv[4], "wb");
  if (!o) return 5;
  fwrite(d.data(), 1, d.size(), o);
  fclose(o);
  printf("bytes %zu modified %d psnr %.2f\n", d.size(), m, psnr);
  return 0;
}
#endif
