#!/bin/bash
# No device changes or audio capture. Build the hardware tool only on request.
set -euo pipefail
cd "$(dirname "$0")/../.."
source desktop/macos/toolchain.sh
swift+=("${swift_release_paths[@]}")
ci=0
render=0
hardware=0
delivery=0
for arg in "$@"; do
    case "$arg" in
        --ci) ci=1 ;;
        --render) render=1 ;;
        --delivery) delivery=1 ;;
        --build-hardware) hardware=1 ;;
        *) echo "Usage: $0 [--ci] [--render] [--delivery] [--build-hardware]" >&2; exit 2 ;;
    esac
done
build_runtime --release
link=(-L "$CARGO_TARGET_DIR/$rust_target/release" "${libs[@]}")
tests="$out/tests"
mkdir -p "$tests"

xcrun clang -Wall -Werror "$host/Tests/bridge.c" "${link[@]}" -o "$tests/bridge"
"$tests/bridge"
echo "C bridge contract passed"
common=("$host/Sources/Native.swift" "$host/Sources/SyncPolicy.swift")
"${swift[@]}" "${common[@]}" "$host/Tests/SyncPolicyTests.swift" "${link[@]}" -o "$tests/policy"
"$tests/policy"

if [[ "$ci" == 1 ]]; then swift+=(-D E1_CI); fi
views=()
for file in "$host"/Sources/*.swift; do
    if [[ "$file" != "$host/Sources/App.swift" ]]; then views+=("$file"); fi
done
"${swift[@]}" "${views[@]}" "$host/Tests/HostTests.swift" "$host/Tests/VoiceShortcutTests.swift" "$host/Tests/RecordingDeletionTests.swift" "${link[@]}" -o "$tests/host"
if [[ "$render" == 1 ]]; then
    cp "$host/Resources/usb-guide.mp4" "$tests/usb-guide.mp4"
    "$tests/host" --render "$tests/screens"
else
    "$tests/host"
fi

if [[ "$delivery" == 1 ]]; then
    "${swift[@]}" -D E1_DELIVERY_TESTS "${common[@]}" "$host/Sources/Integration.swift" "$host/Tests/DeliveryTests.swift" \
        "${link[@]}" -o "$tests/delivery"
    "$tests/delivery"
fi

if [[ "$hardware" == 1 ]]; then
    build_check() {
        local name="$1" bundle_id="$2"
        shift 2
        local app="$tests/$name.app"
        mkdir -p "$app/Contents/MacOS"
        cp "$host/Info.plist" "$app/Contents/"
        plutil -replace CFBundleIdentifier -string "$bundle_id" "$app/Contents/Info.plist"
        plutil -replace CFBundleName -string "$name" "$app/Contents/Info.plist"
        plutil -replace CFBundleDisplayName -string "$name" "$app/Contents/Info.plist"
        plutil -remove CFBundleIconFile "$app/Contents/Info.plist"
        "${swift[@]}" -O "$@" "${link[@]}" -o "$app/Contents/MacOS/E1Local"
        codesign --force --sign "${E1_SIGN_IDENTITY:--}" --timestamp=none "$app"
        codesign --verify --strict "$app"
        echo "Built only (no device access): $app/Contents/MacOS/E1Local"
    }
    build_check "E1 Hardware Check" dev.e1local.companion.check \
        "${common[@]}" "$host/Sources/Bluetooth.swift" "$host/Tests/Hardware.swift"
    # Keep the non-keyboard benchmark binding out of the app and its ABI tests.
    export CARGO_TARGET_DIR="$tests/bench-cargo"
    build_runtime --release --features bench-keymap
    link=(-L "$CARGO_TARGET_DIR/$rust_target/release" "${libs[@]}")
    build_check "E1 Resident Check" dev.e1local.companion.check.resident \
        "${views[@]}" "$host/Tests/ResidentBench.swift"
fi
