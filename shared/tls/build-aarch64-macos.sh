#!/bin/sh
# Build/link only. Does not deploy or run anything on E1.
set -eu
crate_dir="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)"
toolchain_sysroot="$(rustc --print sysroot)"
toolchain_host="$(rustc -vV | sed -n 's/^host: //p')"
linker="$toolchain_sysroot/lib/rustlib/$toolchain_host/bin/rust-lld"
if [ ! -x "$linker" ]; then
    printf '%s\n' "Rust LLD was not found: $linker" >&2
    exit 1
fi
# ring supports clang's freestanding include path on aarch64 Linux musl;
# no new cross-GCC/sysroot installation is attempted by this script.
CC_aarch64_unknown_linux_musl="${CC_aarch64_unknown_linux_musl:-clang}" \
cargo rustc --locked --manifest-path "$crate_dir/Cargo.toml" \
    --release --target aarch64-unknown-linux-musl --example link_probe -- \
    -C linker-flavor=ld.lld -C "linker=$linker"
