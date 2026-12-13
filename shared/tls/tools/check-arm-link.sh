#!/bin/sh
# Explicit local toolchain selection. No installation, deployment, or target run.
set -eu
umask 077
: "${ZIG:?Set ZIG to the absolute path of a verified Zig executable}"
case "$ZIG" in /*) ;; *) printf '%s\n' 'ZIG must be an absolute executable path' >&2; exit 2;; esac
[ -x "$ZIG" ] || { printf '%s\n' 'ZIG is not executable' >&2; exit 2; }
crate_dir="$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)"
cache_dir="${E1_ZIG_CACHE_DIR:-}"
if [ -z "$cache_dir" ]; then
    cache_dir="$(mktemp -d "${TMPDIR:-/tmp}/e1-tls-zig-cache.XXXXXX")"
    trap 'rm -rf "$cache_dir"' EXIT HUP INT TERM
else
    mkdir -p "$cache_dir"
fi
E1_ZIG="$ZIG" \
CC_aarch64_unknown_linux_musl="$crate_dir/tools/zig-cc-arm.sh" \
AR_aarch64_unknown_linux_musl="$crate_dir/tools/zig-ar-arm.sh" \
ZIG_GLOBAL_CACHE_DIR="$cache_dir" \
sh "$crate_dir/build-aarch64-macos.sh"
file "$crate_dir/target/aarch64-unknown-linux-musl/release/examples/link_probe"
