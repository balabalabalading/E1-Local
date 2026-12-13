#!/bin/sh
# Use an ELF-capable archiver instead of the host Apple ar.
set -eu
: "${E1_ZIG:?Set E1_ZIG to the absolute path of a verified Zig executable}"
exec "$E1_ZIG" ar "$@"
