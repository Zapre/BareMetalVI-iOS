"""Entropy reduction of BC blocks (tools/bcert of 10 December, bc7enc_rdo's ERT): blocks borrow bits of earlier ones where the
error stays bounded. The same settings as the 10 December set: lambda 2, a look-back of 64 blocks, at least 38 dB."""
import ctypes
_dll = None


def ert(bc, data, lam=2.0, floor=38.0):
    """(bytes, PSNR against `data`), or None: no setting holds the floor."""
    global _dll
    if _dll is None:
        _dll = ctypes.CDLL(__import__('os').path.join(__import__('os').path.dirname(__import__('os').path.abspath(__file__)), '..', 'stage1', 'bcert', 'bcert.dll'))
        _dll.bcert_run.argtypes = [ctypes.c_int, ctypes.c_float, ctypes.c_char_p, ctypes.c_size_t, ctypes.c_uint32, ctypes.POINTER(ctypes.c_double)]
    while lam >= 0.5:
        buf, psnr = ctypes.create_string_buffer(bytes(data), len(data)), ctypes.c_double()
        if _dll.bcert_run(bc, lam, buf, len(data), 64, ctypes.byref(psnr)) <= 0:
            return None
        if psnr.value >= floor:
            return buf.raw[:len(data)], psnr.value
        lam /= 2
    return None
