#!/bin/bash
set -eu -o pipefail
cd "$(dirname "$0")/../.."
case "${1:-}" in
  ""|--ci) ;;
  *) echo "Usage: $0 [--ci]" >&2; exit 2 ;;
esac
for crate in shared/tls shared/pairing shared/voice desktop/core desktop/audio desktop/usb desktop/service desktop/transfer desktop/microphone desktop/runtime device/e1_wifi_agent; do
  printf 'Testing %s\n' "$crate"
  if [[ ( "$crate" == desktop/transfer || "$crate" == desktop/runtime ) && "${1:-}" == --ci ]]; then
    # The default local run includes all real-clock recovery tests.
    cargo test --locked --manifest-path "$crate/Cargo.toml" -- --skip local_timing::
  elif [[ "$crate" == device/e1_wifi_agent && "${1:-}" == --ci ]]; then
    # Run process and file-lock fixtures in isolation on the hosted runner.
    # Tests still spawn their own concurrent workers.
    cargo test --locked --manifest-path "$crate/Cargo.toml" -- --test-threads=1
  else
    cargo test --locked --manifest-path "$crate/Cargo.toml"
  fi
done
cargo build --locked --manifest-path device/e1_wifi_agent/Cargo.toml
export E1_AGENT_BINARY="${CARGO_TARGET_DIR:-device/e1_wifi_agent/target}/debug/e1-wifi-agent"
"${E1_PYTHON:-python3}" -m unittest discover -s device/service/tests
