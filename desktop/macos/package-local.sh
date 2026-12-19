#!/bin/bash
# Local Developer ID review only. Never submit, staple, publish or install.
set -euo pipefail
[[ $# == 1 && -n "$1" ]] || { echo "Usage: $0 NEW_OUTPUT_DIRECTORY" >&2; exit 2; }
[[ "$(uname -m)" == arm64 ]] || { echo 'The review DMG is arm64 only.' >&2; exit 2; }
[[ "${E1_SIGN_IDENTITY:-}" =~ ^[0-9A-Fa-f]{40}$ ]] || {
    echo 'Set E1_SIGN_IDENTITY to the SHA-1 identity selector for a Developer ID Application certificate.' >&2
    exit 2
}
mkdir "$1"
destination=$(cd "$1" && pwd -P)
cd "$(dirname "$0")/../.."
host="$PWD/desktop/macos"
python="${E1_PYTHON:-$(command -v python3.11 || command -v python3)}"
version=$(plutil -extract E1ReleaseVersion raw "$host/Info.plist")
name="E1-Local-${version}-macos-arm64"
image="$destination/$name.dmg"
stage=$(mktemp -d "$destination/.image.XXXXXXXX")
export E1_BUNDLE_ROOT="$stage"
"$host/build.sh" --release
app="$stage/E1 Local.app"
E1_TEST_APP="$app" "$python" "$host/Tests/test_release.py"
verify_developer_id() {
    local description
    codesign --verify --strict "$1"
    description=$(codesign --display --verbose=4 "$1" 2>&1)
    grep -q '^Authority=Developer ID Application:' <<< "$description"
}
verify_developer_id "$app"
codesign --display --verbose=4 "$app" 2>&1 | grep 'flags=.*(runtime)' >/dev/null
[[ "$(lipo -archs "$app/Contents/MacOS/E1Local")" == arm64 ]]
ln -s /Applications "$stage/Applications"
cp "$host/GettingStarted.txt" "$stage/使用指南.txt"
hdiutil create -quiet -volname "E1 Local" -srcfolder "$stage" -format UDZO -fs HFS+ "$image"
codesign --sign "$E1_SIGN_IDENTITY" --timestamp=none -i dev.e1local.companion.dmg "$image"
verify_developer_id "$image"
hdiutil verify "$image"
mount=$(mktemp -d "$destination/.mount.XXXXXXXX")
hdiutil attach -nobrowse -readonly -mountpoint "$mount" "$image"
trap 'hdiutil detach "$mount" >/dev/null' EXIT
verify_developer_id "$mount/E1 Local.app"
[[ "$(readlink "$mount/Applications")" == /Applications ]]
cmp "$mount/使用指南.txt" "$host/GettingStarted.txt"
diff -qr "$app" "$mount/E1 Local.app"
E1_TEST_APP="$mount/E1 Local.app" "$python" "$host/Tests/test_release.py"
hdiutil detach "$mount"
trap - EXIT
rmdir "$mount"
# Preserve the verified matching bundle in a separate directory for local
# testing. Only the new DMG and its checksum are installer assets.
mv "$stage" "$destination/expanded"
(cd "$destination" && shasum -a 256 "$name.dmg" > SHA256SUMS && shasum -a 256 -c SHA256SUMS)
echo "Local review only. No trusted timestamp or notarization. $image"
