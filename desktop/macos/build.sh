#!/bin/bash
# Run from anywhere. Always stage a new bundle to avoid shipping stale files.
set -euo pipefail
cd "$(dirname "$0")/../.."
app_name="E1 Local.app"
source desktop/macos/toolchain.sh
if [[ $# == 0 || ( $# == 1 && "$1" == --debug ) ]]; then
    profile=debug
    root="$out/debug"
    sign_identity=-
    swift+=(-D DEBUG -Onone -g)
    build_runtime
elif [[ $# == 1 && "$1" == --release ]]; then
    profile=release
    root="${E1_BUNDLE_ROOT:-$out/release}"
    sign_identity="${E1_SIGN_IDENTITY:--}"
    swift+=("${swift_release_paths[@]}" -O -whole-module-optimization -Xlinker -dead_strip)
    build_runtime --release
else
    echo "Usage: $0 [--debug|--release]" >&2
    exit 2
fi
python="${E1_PYTHON:-$(command -v python3.11 || command -v python3)}"
"$python" -c 'import tomllib' || { echo 'Set E1_PYTHON to Python 3.11 or later.' >&2; exit 2; }
mkdir -p "$root" "$out/AppIcon.iconset"
stage=$(mktemp -d "$root/.e1-build.XXXXXXXX")
bundle="$stage/$app_name"
resources="$bundle/Contents/Resources"
mkdir -p "$bundle/Contents/MacOS" "$resources"
cp "$host/Info.plist" "$bundle/Contents/"
plutil -lint "$bundle/Contents/Info.plist"
xcrun swiftc -module-cache-path "$out/modules" "$host/Tools/AppIcon.swift" "$host/Sources/E1Icon.swift" -o "$out/icon"
"$out/icon" "$out/AppIcon.iconset"
iconutil -c icns "$out/AppIcon.iconset" -o "$resources/AppIcon.icns"
"${swift[@]}" \
    "$host"/Sources/*.swift -L "$CARGO_TARGET_DIR/$rust_target/$profile" "${libs[@]}" \
    -o "$bundle/Contents/MacOS/E1Local"
if [[ "$profile" == release ]]; then
    xcrun strip -x "$bundle/Contents/MacOS/E1Local"
fi
# Refuse a mixed Swift/Rust build before signing or replacing a working app.
"$python" - "$profile" "$bundle/Contents/MacOS/E1Local" <<'PYTHON'
from pathlib import Path
import sys
binary = Path(sys.argv[2]).read_bytes()
for marker in (b'E1_PRIVATE_VOICE_LOG_V1', b'voiceDemandToken', b'E1LocalVoice'):
    if (marker in binary) != (sys.argv[1] == 'debug'):
        raise SystemExit(f"Voice diagnostics do not match {sys.argv[1]} profile: {marker!r}")
PYTHON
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
codesign --force --options runtime --sign "$sign_identity" --timestamp=none "$bundle"
codesign --verify --strict "$bundle"
# Replace only generated output. Retain the previous build if installation fails.
if [[ -e "$root/$app_name" || -L "$root/$app_name" ]]; then
    mv "$root/$app_name" "$stage/previous.app"
fi
if ! mv "$bundle" "$root/$app_name"; then
    if [[ -e "$stage/previous.app" ]]; then mv "$stage/previous.app" "$root/$app_name"; fi
    exit 1
fi
if [[ -e "$stage/previous.app" ]]; then
    echo "Previous build retained in $stage/previous.app" >&2
else
    rmdir "$stage"
fi
echo "$root/$app_name"
