#!/bin/bash
# Render a local, ad hoc signed fixture from an existing release app. Never publish.
set -euo pipefail
cd "$(dirname "$0")/../../.."
host="$PWD/desktop/macos"
python="${E1_PYTHON:-$(command -v python3.11 || command -v python3)}"
unset E1_SIGN_IDENTITY
app="${E1_TEST_APP:-$host/target/release/E1 Local.app}"
codesign --verify --strict "$app"
source "$host/Tools/installer.sh"
build_layout
work=$(mktemp -d "$host/target/installer-test.XXXXXXXX")
trap 'rm -rf -- "$work/stage"; rm -f "$work/test.dmg" "$work/SHA256SUMS"; rmdir "$work"' EXIT
mkdir "$work/stage"
ditto "$app" "$work/stage/E1 Local.app"
create_installer "$work/stage" "$work/test.dmg"
codesign --sign - --timestamp=none -i dev.e1local.companion.dmg "$work/test.dmg"
codesign --verify --strict "$work/test.dmg"
verify_installer "$work/test.dmg" "$app"
(cd "$work" && shasum -a 256 test.dmg > SHA256SUMS && shasum -a 256 -c SHA256SUMS)
echo "Local DMG smoke test passed"
