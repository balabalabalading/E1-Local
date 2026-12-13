#!/bin/sh
set -eu

project_root="$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)"
toolchain_sysroot="$(rustc --print sysroot)"
toolchain_host="$(rustc -vV | sed -n 's/^host: //p')"
linker="$toolchain_sysroot/lib/rustlib/$toolchain_host/bin/rust-lld"
target="aarch64-unknown-linux-musl"
output="$project_root/mac/vendor/e1-wifi-agent-linux-aarch64"

if [ ! -x "$linker" ]; then
  printf '%s\n' "找不到 Rust LLD：$linker" "请安装 Rust 的 aarch64-unknown-linux-musl target。" >&2
  exit 1
fi

cargo rustc \
  --manifest-path "$project_root/device/e1_wifi_agent/Cargo.toml" \
  --release \
  --target "$target" \
  -- \
  -C linker-flavor=ld.lld \
  -C "linker=$linker"

install -m 755 \
  "$project_root/device/e1_wifi_agent/target/$target/release/e1-wifi-agent" \
  "$output"
printf 'Built %s\n' "$output"
