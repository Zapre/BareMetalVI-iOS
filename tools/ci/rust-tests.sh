#!/usr/bin/env bash
# The Rust tests that need no game, no Mac and no graphics device, on Windows.
# Not here: baremetal-shader (a part of its tests wants a Direct3D device with shader model 6.6), baremetal-hle and
# baremetal-loader (made for the phone and the Mac), baremetal-gpu and baremetal-metal (docs/ios.md says how to run them).
set -euo pipefail
cd "$(dirname "$0")/../.."
cargo test --locked --no-fail-fast \
  -p xtask -p baremetal-core -p baremetal-formats -p baremetal-pe -p baremetal-pipeline -p baremetal-game \
  -p baremetal-platform -p baremetal-inflate -p baremetal-zstd -p baremetal-ios "$@"
