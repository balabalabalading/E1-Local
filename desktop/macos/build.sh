#!/bin/bash
# Run from anywhere. Always stage a new bundle to avoid shipping stale files.
set -euo pipefail
cd "$(dirname "$0")/../.."
app_name="E1 Local.app"
source desktop/macos/toolchain.sh
if [[ $# == 0 || ( $# == 1 && ( "$1" == --debug || "$1" == --install-debug ) ) ]]; then
    profile=debug
    root="$out/debug"
    sign_identity=-
    if [[ "${1:-}" == --install-debug ]]; then
        # Signing with a distribution identity is an explicit local opt-in.
        root="$HOME/Applications"
        app_name="E1 Local Debug.app"
        reference="/Applications/E1 Local.app"
        codesign --verify --strict -R='identifier "dev.e1local.companion" and anchor apple generic and certificate leaf[field.1.2.840.113635.100.6.1.13] exists' "$reference"
        if [[ -e "$root/$app_name" ]]; then
            [[ "$(plutil -extract CFBundleIdentifier raw "$root/$app_name/Contents/Info.plist")" == dev.e1local.companion ]]
        fi
    fi
    swift+=(-D DEBUG -Onone -g)
    build_runtime
elif [[ $# == 1 && "$1" == --release ]]; then
    profile=release
    root="${E1_BUNDLE_ROOT:-$out/release}"
    sign_identity="${E1_SIGN_IDENTITY:--}"
    swift+=("${swift_release_paths[@]}" -O -whole-module-optimization -Xlinker -dead_strip)
    build_runtime --release
else
    echo "Usage: $0 [--debug|--install-debug|--release]" >&2
    exit 2
fi
python="${E1_PYTHON:-$(command -v python3.11 || command -v python3)}"
"$python" -c 'import tomllib' || { echo 'Set E1_PYTHON to Python 3.11 or later.' >&2; exit 2; }
mkdir -p "$root" "$out/AppIcon.iconset"
stage=$(mktemp -d "$root/.e1-build.XXXXXXXX")
trap 'rm -rf -- "$stage"' EXIT
bundle="$stage/$app_name"
if [[ "${1:-}" == --install-debug ]]; then
    codesign -d --extract-certificates="$stage/leaf" "$reference"
    sign_identity=$(shasum -a 1 "$stage/leaf0" | awk '{print toupper($1)}')
    [[ "$sign_identity" =~ ^[0-9A-F]{40}$ ]] || exit 1
fi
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
if [[ "${1:-}" == --install-debug ]]; then
    requirement=$(codesign -d -r- "$reference" 2>&1 | sed -n 's/^designated => //p')
    [[ -n "$requirement" ]] || exit 1
    codesign --verify --strict -R="$requirement" "$bundle"
fi
"$python" "$host/Tools/install_build.py" "$bundle" "$root/$app_name"
echo "$root/$app_name"
