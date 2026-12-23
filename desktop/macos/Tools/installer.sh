#!/bin/bash
# Shared by the signed packaging path and the offline-content smoke test.
# No Finder/Apple Events automation. Only mount disk images made in this run.
build_layout() {
    local package="$host/Tools/Installer"
    local options=(--package-path "$package" --scratch-path "$host/target/installer"
                   --cache-path "$host/target/installer-cache" --configuration release
                   --disable-automatic-resolution)
    swift build "${options[@]}" --product Layout
    layout="$(swift build "${options[@]}" --show-bin-path)/Layout"
    test -x "$layout"
}

# The writable image and all of its Finder metadata remain separate from the
# signed app. The readonly checks run again after compression and DMG signing.
create_installer() (
    set -euo pipefail
    local stage=$1 image=$2 work mount disk=""
    test ! -e "$image"
    work=$(mktemp -d "$(dirname "$image")/.layout.XXXXXXXX")
    cleanup_layout() {
        if [[ -n "$disk" ]]; then diskutil eject "$disk" >/dev/null || return 1; fi
        rm -f "$work/writable.dmg" "$work/attachment.plist"
        rmdir "$work"
    }
    trap cleanup_layout EXIT
    ln -s /Applications "$stage/Applications"
    cp "$host/GettingStarted.txt" "$stage/使用指南.txt"
    hdiutil create -quiet -volname "E1 Local" -srcfolder "$stage" -format UDRW -fs HFS+ \
        -size "$(( $(du -sk "$stage" | cut -f1) / 1024 + 40 ))m" "$work/writable.dmg"
    # Finder stores the original mount point in its background alias. Use a
    # system-assigned volume name, never a directory under the builder's home.
    hdiutil attach -nobrowse -plist "$work/writable.dmg" > "$work/attachment.plist"
    disk=$(plutil -extract system-entities.0.dev-entry raw -o - "$work/attachment.plist")
    mount=$("$python" - "$work/attachment.plist" <<'PY'
from pathlib import Path
import plistlib, sys
entries = plistlib.loads(Path(sys.argv[1]).read_bytes())['system-entities']
volume, = [e['mount-point'] for e in entries if 'mount-point' in e]
if Path(volume).parent != Path('/Volumes'):
    sys.exit("Unexpected installer mount point")
print(volume)
PY
)
    cp "$mount/E1 Local.app/Contents/Resources/AppIcon.icns" "$mount/.VolumeIcon.icns"
    xcrun SetFile -a C "$mount"
    "$layout" create "$mount"
    diskutil eject "$disk" >/dev/null
    disk=""
    hdiutil convert -quiet "$work/writable.dmg" -format UDZO -o "$image"
)

verify_installer() (
    set -euo pipefail
    local image=$1 app=$2 mount attached=0
    hdiutil verify "$image"
    mount=$(mktemp -d "$(dirname "$image")/.mount.XXXXXXXX")
    cleanup_verification() {
        if [[ $attached == 1 ]]; then diskutil eject "$mount" >/dev/null || return 1; fi
        if [[ -d "$mount" ]]; then rmdir "$mount"; fi
    }
    trap cleanup_verification EXIT
    hdiutil attach -quiet -nobrowse -readonly -mountpoint "$mount" "$image"
    attached=1
    "$layout" verify "$mount"
    [[ "$(xcrun GetFileInfo -a "$mount")" == *C* ]]
    cmp "$mount/.VolumeIcon.icns" "$app/Contents/Resources/AppIcon.icns"
    [[ "$(readlink "$mount/Applications")" == /Applications ]]
    cmp "$mount/使用指南.txt" "$host/GettingStarted.txt"
    diff -qr "$app" "$mount/E1 Local.app"
    codesign --verify --strict "$mount/E1 Local.app"
    E1_TEST_APP="$mount/E1 Local.app" "$python" "$host/Tests/test_release.py"
    if [[ -n "${E1_SIGN_IDENTITY:-}" ]]; then verify_developer_id "$mount/E1 Local.app"; fi
    cleanup_verification
    trap - EXIT
)
