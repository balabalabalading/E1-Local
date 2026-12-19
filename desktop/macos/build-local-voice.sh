#!/bin/bash
# Explicit opt-in for personal voice diagnostics.
set -euo pipefail
[[ $# == 0 ]] || { echo "Usage: $0" >&2; exit 2; }
exec "$(dirname "$0")/build.sh" --local-voice-logs
