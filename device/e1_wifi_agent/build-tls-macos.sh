#!/bin/sh
# Only produce a local candidate. Never install on the recorder or touch the v2 agent.
set -eu
root="$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd -P)"
cd "$root"
: "${E1_ZIG:?Set E1_ZIG to the verified Zig 0.15.2 executable}"
case "$E1_ZIG" in /*) ;; *) echo 'E1_ZIG must be absolute' >&2; exit 1;; esac
test "$("$E1_ZIG" version)" = 0.15.2
target=aarch64-unknown-linux-musl
host="$(rustc -vV | sed -n 's/^host: //p')"
lld="$(rustc --print sysroot)/lib/rustlib/$host/bin/rust-lld"
test -x "$lld"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$root/device/e1_wifi_agent/target}"
export CC_aarch64_unknown_linux_musl="$root/shared/tls/tools/zig-cc-arm.sh"
export AR_aarch64_unknown_linux_musl="$root/shared/tls/tools/zig-ar-arm.sh"
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_RUSTFLAGS="--remap-path-prefix=$root=/src/e1 --remap-path-prefix=$HOME=/home/build -Cstrip=symbols"
export CARGO_PROFILE_RELEASE_CODEGEN_UNITS=1
export CARGO_PROFILE_RELEASE_LTO=thin
cargo rustc --locked --manifest-path device/e1_wifi_agent/Cargo.toml --release --target "$target" -- \
    -C linker-flavor=ld.lld -C "linker=$lld"
candidate="$CARGO_TARGET_DIR/$target/release/e1-wifi-agent"
file "$candidate"
shasum -a 256 "$candidate"
