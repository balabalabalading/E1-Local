#!/bin/sh
# ring/cc-rs cross compiler wrapper; preserves all target macros and C flags.
set -eu
: "${E1_ZIG:?Set E1_ZIG to the absolute path of a verified Zig executable}"
# cc-rs adds Rust's vendor-bearing triple after detecting Clang. Zig's target
# parser expects arch-os-abi, so translate only that exact automatic argument.
# `for arg` snapshots the original args; shifting and appending preserves order.
for arg do
    shift
    case "$arg" in
        --target=aarch64-unknown-linux-musl) ;;
        *) set -- "$@" "$arg" ;;
    esac
done
exec "$E1_ZIG" cc -target aarch64-linux-musl "$@"
