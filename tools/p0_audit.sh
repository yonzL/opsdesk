#!/usr/bin/env bash
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$root"

fail() {
  echo "P0_AUDIT_FAIL: $*" >&2
  exit 1
}

check_file() {
  [[ -f "$1" ]] || fail "missing $1"
}

check_contains() {
  local file="$1" text="$2"
  grep -Fq -- "$text" "$file" || fail "$file missing: $text"
}

check_absent() {
  local pattern="$1"
  if grep -RIn -- "$pattern" crates/aerlyn-wire/src >/dev/null 2>&1; then
    fail "legacy version-negotiation token remains in proto source: $pattern"
  fi
}

for f in \
  README.md \
  docs/45-protocol-spec-v4.md \
  docs/51-aerlyn-wire-implementation-status.md \
  docs/52-protocol-drift-audit.md \
  docs/53-t1-t22-acceptance-matrix.md \
  docs/56-p0-optimization-status.md \
  docs/57-p0-freeze-audit.md \
  docs/59-freeze-candidate-plan.md \
  crates/aerlyn-wire/Cargo.toml \
  crates/opsdesk-net/src/transport.rs \
  crates/opsdesk-net/src/plane_conn.rs \
  crates/opsdesk-client-core/src/heartbeat.rs
do
  check_file "$f"
done

check_contains crates/aerlyn-wire/Cargo.toml 'name = "aerlyn-wire"'
check_contains crates/aerlyn-wire/Cargo.toml 'version = "1.0.0"'
check_contains docs/45-protocol-spec-v4.md 'status: 1.0.0'
check_contains docs/45-protocol-spec-v4.md 'version: 1.0.0'
check_contains docs/45-protocol-spec-v4.md '57-p0-freeze-audit.md'
check_contains docs/51-aerlyn-wire-implementation-status.md 'docs/57-p0-freeze-audit.md'
check_contains docs/51-aerlyn-wire-implementation-status.md '1.0.0 已冻结（2026-11-21 用户批准）'
check_contains docs/52-protocol-drift-audit.md 'docs/57-p0-freeze-audit.md'
check_contains docs/53-t1-t22-acceptance-matrix.md '57-p0-freeze-audit.md'
check_contains docs/56-p0-optimization-status.md 'docs/57-p0-freeze-audit.md'
check_contains docs/57-p0-freeze-audit.md '1.0.0 已冻结（2026-11-21 用户批准）'
check_contains docs/57-p0-freeze-audit.md 'D1/D3/D4/D5/D6/D7/D8/D9 与文件浏览三消息已关闭'
check_contains docs/57-p0-freeze-audit.md 'D9 TCP 强制降级与 128 KiB 读限、FileGet/FileList/FileCancel 已于 2026-11-19 关闭'
check_contains docs/59-freeze-candidate-plan.md 'D1 七段签名转录'
check_contains docs/59-freeze-candidate-plan.md 'D3 视频切片/重组'
check_contains docs/45-protocol-spec-v4.md 'D-V4-21'
check_contains docs/57-p0-freeze-audit.md '22 绿 / 0 黄 / 0 红'
check_contains README.md 'docs/57-p0-freeze-audit.md'
check_contains crates/opsdesk-net/src/transport.rs 'DEFAULT_KEEP_ALIVE'
check_contains crates/opsdesk-net/src/plane_conn.rs 'DEFAULT_MULTISTREAM: bool = true'
check_contains crates/opsdesk-client-core/src/heartbeat.rs 'DEFAULT_INTERVAL_MS'

check_absent 'version_min'
check_absent 'version_max'
check_absent 'negotiate_version'
check_absent 'version_range'

printf 'P0_AUDIT_OK package=aerlyn-wire version=1.0.0 matrix=22/0/0 freeze=frozen-1.0.0\n'
