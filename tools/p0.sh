#!/usr/bin/env bash
# P0-0 reproducible baseline.
#
# P0_SKIP_IDLE=1 skips the 95 s idle check during quick iteration.
set -euo pipefail

cargo test -p opsdesk-service --test p0_quic --offline -- --ignored --nocapture

if [[ "${P0_SKIP_IDLE:-0}" != "1" ]]; then
  cargo test -p opsdesk-net --test idle --offline -- --ignored --nocapture
fi
