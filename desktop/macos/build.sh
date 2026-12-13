#!/bin/bash
# Run from anywhere. Always stage a new bundle to avoid shipping stale files.
set -euo pipefail
cd "$(dirname "$0")/../.."
source desktop/macos/toolchain.sh
build_runtime --release
python="${E1_PYTHON:-$(command -v python3.11 || command -v python3)}"
"$python" -c 'import tomllib' || { echo 'Set E1_PYTHON to Python 3.11 or later.' >&2; exit 2; }
root="${E1_BUNDLE_ROOT:-$out/release}"
mkdir -p "$root" "$out/AppIcon.iconset"
stage=$(mktemp -d "$root/.e1-build.XXXXXXXX")
bundle="$stage/E1 Local.app"
resources="$bundle/Contents/Resources"
mkdir -p "$bundle/Contents/MacOS" "$resources"
cp "$host/Info.plist" "$bundle/Contents/"
plutil -lint "$bundle/Contents/Info.plist"
xcrun swiftc -module-cache-path "$out/modules" "$host/Tools/AppIcon.swift" "$host/Sources/E1Icon.swift" -o "$out/icon"
"$out/icon" "$out/AppIcon.iconset"
iconutil -c icns "$out/AppIcon.iconset" -o "$resources/AppIcon.icns"
"${swift[@]}" -O -whole-module-optimization -Xlinker -dead_strip \
    "$host"/Sources/*.swift -L "$CARGO_TARGET_DIR/$rust_target/release" "${libs[@]}" \
    -o "$bundle/Contents/MacOS/E1Local"
xcrun strip -x "$bundle/Contents/MacOS/E1Local"
cp LICENSE "$resources/LICENSE.txt"
# The approved digest excludes source camera video, audio and metadata.
"$python" -c 'import runpy
from pathlib import Path
v = runpy.run_path("desktop/macos/Tools/export_source.py")
clip = Path(v["VIDEO"])
data = clip.read_bytes()
v["validate"](str(clip), "100644", data)
import sys
Path(sys.argv[1]).write_bytes(data)' "$resources/usb-guide.mp4"
# The E1 binary is prebuilt. Fetch its locked source archives for notices,
# without installing a cross compiler or talking to the recorder.
for pair in "desktop/runtime:$rust_target" "device/e1_wifi_agent:aarch64-unknown-linux-musl"; do
    cargo fetch --locked --manifest-path "${pair%:*}/Cargo.toml" --target "${pair#*:}"
done
"$python" "$host/Tools/notices.py" --host "$rust_target" "$resources/ThirdParty"
cp "$resources/ThirdParty/README.txt" "$resources/THIRD-PARTY-NOTICES.txt"
codesign --force --options runtime --sign "${E1_SIGN_IDENTITY:--}" --timestamp=none "$bundle"
codesign --verify --strict "$bundle"
# Replace only generated output. Retain the previous build if installation fails.
if [[ -e "$root/E1 Local.app" || -L "$root/E1 Local.app" ]]; then
    mv "$root/E1 Local.app" "$stage/previous.app"
fi
if ! mv "$bundle" "$root/E1 Local.app"; then
    if [[ -e "$stage/previous.app" ]]; then mv "$stage/previous.app" "$root/E1 Local.app"; fi
    exit 1
fi
if [[ -e "$stage/previous.app" ]]; then
    echo "Previous build retained in $stage/previous.app" >&2
else
    rmdir "$stage"
fi
echo "$root/E1 Local.app"
