#!/usr/bin/env bash
# P0-0 基线复现：跑本仓库参考实现的两个 P0 用例。
#
# 注意范围：这里跑的是 opsDesk 参考实现（opsdesk-service / opsdesk-net）的测试，
# 不是协议库 aerlyn-wire 的审计——协议库的测试在它自己的仓库里跑。
#
# P0_SKIP_IDLE=1 skips the 95 s idle check during quick iteration.
set -euo pipefail

cargo test -p opsdesk-service --test p0_quic --offline -- --ignored --nocapture

if [[ "${P0_SKIP_IDLE:-0}" != "1" ]]; then
  cargo test -p opsdesk-net --test idle --offline -- --ignored --nocapture
fi
