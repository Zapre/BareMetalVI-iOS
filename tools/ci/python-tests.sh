#!/usr/bin/env bash
# The tests of the Python tools, on invented files. Without numpy, zstandard or a libdeflate DLL (LIBDEFLATE) the
# tests that need them are left out, and this says so.
set -uo pipefail
cd "$(dirname "$0")/../.."
export PYTHONDONTWRITEBYTECODE=1
failed=0
run() { # folder, pattern
  echo "== $1 ($2)"
  python -m unittest discover -s "$1" -p "$2" || failed=1
}
run tools/ci 'test_*.py'
run tools/ios 'test_*.py'
run tools/ios/usb 'test_*.py'
run tools/ios/package 'test_*.py'
run tools/gpk-check 'test_*.py'
run tools/phone-swap 'test_*.py'
if python -c 'import numpy, zstandard' 2> /dev/null; then
  run tools/gpk-pack 'test_*.py'
else
  echo "== tools/gpk-pack: only what needs no numpy and zstandard"
  run tools/gpk-pack 'test_make_set.py'
  run tools/gpk-pack 'test_unshown.py'
fi
exit $failed
