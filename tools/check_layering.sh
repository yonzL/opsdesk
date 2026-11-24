#!/usr/bin/env bash
# opsDesk 侧的消费边界检查。
#
# 分工：opsDesk 只消费 Aerlyn Wire，不负责它。
#   - 协议库 aerlyn-wire 的内部规则（不依赖 tokio/quinn、不被产品 crate 反向引用）
#     由协议库自己的仓库守护，本仓库不再重复检查。
#   - 本脚本只回答一件事：各个 crate 是不是"按约定从外部消费"它。
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"

fail() {
  echo "LAYERING_FAIL: $*" >&2
  exit 1
}

# 1. 仓库里不得出现协议源码副本（否则就会出现两份线格式定义）。
if [[ -e crates/aerlyn-wire ]]; then
  fail "crates/aerlyn-wire exists: vendor copy is forbidden"
fi

# 2. 依赖必须是外部坐标（git + tag），不是本机路径。
grep -Fq 'git = "ssh://git@github.com/yonzL/Aerlyn.git"' Cargo.toml \
  || fail "aerlyn-wire dependency is not a git coordinate"
grep -Fq 'tag = "v' Cargo.toml \
  || fail "aerlyn-wire dependency is not pinned to a tag"
if grep -Fq 'aerlyn-wire = { path =' Cargo.toml; then
  fail "aerlyn-wire must not be a local path dependency"
fi

# 3. 所有消费者都必须走 workspace 依赖，不得各自写版本。
consumers=(
  crates/opsdesk-client-core
  crates/opsdesk-codec
  crates/opsdesk-lan
  crates/opsdesk-net
  crates/opsdesk-service
  apps/opsdesk-bench
  apps/opsdesk-realtime
)
for c in "${consumers[@]}"; do
  [[ -f "$c/Cargo.toml" ]] || fail "missing $c/Cargo.toml"
  grep -Eq '^aerlyn-wire(\.workspace[[:space:]]*=[[:space:]]*true|[[:space:]]*=[[:space:]]*\{[[:space:]]*workspace[[:space:]]*=[[:space:]]*true)' "$c/Cargo.toml" \
    || fail "$c does not use aerlyn-wire.workspace = true"
done

# 4. 传输运行时只允许出现在 L2（opsdesk-net）；只看 [dependencies]，不看 dev-dependencies。
deps_section() {
  awk '/^\[dependencies\]/{f=1;next} /^\[/{f=0} f' "$1"
}
for f in crates/opsdesk-service/Cargo.toml crates/opsdesk-client-core/Cargo.toml; do
  if deps_section "$f" | grep -Eq '^(quinn|rustls|tokio)[[:space:]]*='; then
    fail "$f depends on a transport runtime; that belongs to opsdesk-net"
  fi
done

# 5. 产品层（opsdesk-ui）只允许通过 opsdesk-client / opsdesk-client-core 说话。
if grep -Rq 'aerlyn_wire' crates/opsdesk-ui/src 2>/dev/null; then
  fail "opsdesk-ui imports aerlyn_wire directly; go through opsdesk-client"
fi

# 6. 执行层（opsdesk-host）不认识协议：manifest 不得出现依赖，源码不得 use 它。
#    注释里提到协议名是允许的（说明来源），真正算破坏的是依赖与代码引用。
if grep -qi 'aerlyn' crates/opsdesk-host/Cargo.toml 2>/dev/null; then
  fail "opsdesk-host manifest must not depend on the protocol library (docs/68 §2 / A-1)"
fi
if grep -RqE '(^|[^A-Za-z0-9_])use[[:space:]]+aerlyn|extern[[:space:]]+crate[[:space:]]+aerlyn' \
  crates/opsdesk-host/src 2>/dev/null; then
  fail "opsdesk-host source must not reference the protocol library (docs/68 §2 / A-1)"
fi

echo "LAYERING_OK consumers=7 wire=external(git+tag) host=protocol-free"
