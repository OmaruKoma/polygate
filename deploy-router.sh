#!/bin/bash
# Deploy the PolyGate binary to Homebox (10.0.0.1, aarch64 musl / OpenWrt).
#
# The router runs a static musl build; a gnu build fails with
# "cannot execute: required file not found" (no ld-linux on the router).
# Config is NOT uploaded: /etc/polygate/config.toml holds live provider and
# provider options, edit it on the router (back it up first).
set -euo pipefail

ROUTER=root@10.0.0.1
KEY="$HOME/.ssh/polygate_router_ed25519"
BIN=target/aarch64-unknown-linux-musl/release/polygate

cargo zigbuild --release --target aarch64-unknown-linux-musl
scp -q -i "$KEY" "$BIN" "$ROUTER:/tmp/polygate.new"
ssh -i "$KEY" "$ROUTER" '
  set -e
  # One rolling backup slot: overwrite the previous binary each deploy instead of
  # piling up dated .bak files (the router overlay is only ~2 GB).
  cp /usr/bin/polygate /usr/bin/polygate.prev
  /etc/init.d/polygate stop
  mv /tmp/polygate.new /usr/bin/polygate
  chmod +x /usr/bin/polygate
  /etc/init.d/polygate start
  sleep 25
  /usr/bin/polygate --version
'
