#!/usr/bin/env bash
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
wire="$root/crates/aerlyn-wire/Cargo.toml"
net="$root/crates/opsdesk-net/Cargo.toml"
service="$root/crates/opsdesk-service/Cargo.toml"
client="$root/crates/opsdesk-client-core/Cargo.toml"

fail() {
  echo "LAYERING_FAIL: $*" >&2
  exit 1
}

[[ -f "$wire" ]] || fail "missing $wire"
[[ -f "$net" ]] || fail "missing $net"

# L0/L1 must not depend on the reference product or a transport runtime.
if grep -Eq '^[[:space:]]*(opsdesk-|tokio[[:space:]]*=|quinn[[:space:]]*=|rustls[[:space:]]*=)' "$wire"; then
  fail "aerlyn-wire depends on product/transport crates"
fi

# L2 must depend on the wire crate.
grep -q 'aerlyn-wire' "$net" || fail "opsdesk-net does not depend on aerlyn-wire"

# L3 must not bypass the transport binding when it needs sockets.
for f in "$service" "$client"; do
  [[ -f "$f" ]] || fail "missing $f"
  grep -q 'aerlyn-wire' "$f" || fail "$f does not depend on aerlyn-wire"
done

# No wire source may import an opsdesk crate.
if rg -n 'opsdesk_(net|service|client_core|codec|lan|media|ui)' "$root/crates/aerlyn-wire/src" >/dev/null 2>&1; then
  fail "aerlyn-wire source imports opsdesk-*"
fi

echo "LAYERING_OK wire=L0/L1 net=L2 service/client=L3"
