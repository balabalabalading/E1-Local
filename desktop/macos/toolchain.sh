# Shared by build.sh and test.sh. Call from the repository root.
set -euo pipefail
[[ "$(uname -s)" == Darwin ]] || { echo "This target requires macOS." >&2; exit 2; }
case "$(uname -m)" in
  arm64) rust_target=aarch64-apple-darwin; swift_target=arm64-apple-macos14.0 ;;
  x86_64) rust_target=x86_64-apple-darwin; swift_target=x86_64-apple-macos14.0 ;;
  *) echo "Unsupported host architecture." >&2; exit 2 ;;
esac
host=desktop/macos
out="$PWD/$host/target"
if [[ "${1:-}" == --local-voice-logs ]]; then
    out="$out/local-voice"
    CARGO_TARGET_DIR="$out/cargo"
fi
mkdir -p "$out" "$out/modules"
export MACOSX_DEPLOYMENT_TARGET=14.0
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$out/cargo}"
mkdir -p "$CARGO_TARGET_DIR"
CARGO_TARGET_DIR=$(cd "$CARGO_TARGET_DIR" && pwd -P)
# On recent Apple linkers, stripping a proc-macro dylib can corrupt LINKEDIT.
# Leave the Rust libraries intact and strip only the final executable.
export CARGO_PROFILE_RELEASE_STRIP=none
export RUSTFLAGS="--remap-path-prefix=$HOME=home --remap-path-prefix=$HOME/.cargo=cargo --remap-path-prefix=$PWD=e1-local --remap-path-prefix=$CARGO_TARGET_DIR=target"
swift=(xcrun swiftc -swift-version 6 -parse-as-library -target "$swift_target"
       -module-cache-path "$out/modules" -import-objc-header "$host/Bridge.h"
       -debug-prefix-map "$PWD=e1-local" -debug-prefix-map "$HOME=home")
libs=(-le1_runtime -framework IOBluetooth -framework IOKit -framework AudioToolbox
      -framework CoreAudio -framework CoreFoundation -framework ApplicationServices
      -framework CoreGraphics -framework Foundation -liconv -lobjc)
build_runtime() {
    cargo build --locked --manifest-path desktop/runtime/Cargo.toml --target "$rust_target" --lib "$@"
}
