"""Check the native distribution, independently of the older desktop shell."""
import hashlib
import json
import os
from pathlib import Path
import plistlib
import re
import subprocess
from tempfile import TemporaryDirectory
import tomllib
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[3]
HOST = ROOT / 'desktop/macos'
TARGETS = {'aarch64-apple-darwin': 'desktop/runtime', 'aarch64-unknown-linux-musl': 'device/e1_wifi_agent'}
HOLDER = 'huuuuuuho'


def digest(file):
    return hashlib.sha256(file.read_bytes()).hexdigest()


class Release(unittest.TestCase):
    def check_release_executable(self):
        binary = Path(os.environ['E1_TEST_APP']) / 'Contents/MacOS/E1Local'
        data = binary.read_bytes()
        for marker in (b'E1_PRIVATE_VOICE_LOG_V1', b'voiceDemandToken', b'E1LocalVoice'):
            self.assertFalse(marker in data, 'The release executable contains personal voice diagnostics.')

    def test_rejects_personal_voice_log_binary(self):
        with TemporaryDirectory() as directory:
            binary = Path(directory) / 'Contents/MacOS/E1Local'
            binary.parent.mkdir(parents=True)
            for marker in (b'E1_PRIVATE_VOICE_LOG_V1', b'voiceDemandToken', b'E1LocalVoice'):
                with self.subTest(marker=marker), patch.dict(os.environ, {'E1_TEST_APP': directory}):
                    binary.write_bytes(b'\x00' + marker + b'\x00')
                    with self.assertRaisesRegex(AssertionError, 'personal voice diagnostics'):
                        self.check_release_executable()

    @unittest.skipUnless(os.getenv('E1_TEST_APP'), 'requires a built app')
    def test_release_excludes_personal_voice_diagnostics(self):
        self.check_release_executable()

    def test_native_identity(self):
        info = plistlib.loads((HOST / 'Info.plist').read_bytes())
        self.assertEqual(info['CFBundleIdentifier'], 'dev.e1local.companion')
        self.assertEqual(info['LSMinimumSystemVersion'], '14.0')
        self.assertTrue(info['LSUIElement'])
        version = info['CFBundleShortVersionString']
        self.assertEqual(version, tomllib.loads((ROOT / 'desktop/runtime/Cargo.toml').read_text())['package']['version'])
        self.assertRegex(info['E1ReleaseVersion'], '^' + re.escape(version) + r'(?:-beta\.[1-9]\d*)?$')
        self.assertRegex(info['CFBundleVersion'], r'^[1-9]\d*$')
        self.assertIn(HOLDER, info['NSHumanReadableCopyright'])

    def test_project_license(self):
        self.assertIn('Copyright (c) 2026 ' + HOLDER, (ROOT / 'LICENSE').read_text())
        for base in ('desktop', 'device', 'mac', 'shared'):
            for manifest in (ROOT / base).glob('**/Cargo.toml'):
                if any(part in ('target', 'node_modules') for part in manifest.parts):
                    continue
                with self.subTest(crate=manifest.parent.name):
                    package = tomllib.loads(manifest.read_text())['package']
                    self.assertEqual(package.get('license'), 'MIT')
        self.assertIn('huz00036@gmail.com', (ROOT / 'SECURITY.md').read_text())

    @unittest.skipUnless(os.getenv('E1_TEST_APP'), 'requires a built app')
    def test_guide_does_not_link_the_crashing_swiftui_video_overlay(self):
        binary = Path(os.environ['E1_TEST_APP']) / 'Contents/MacOS/E1Local'
        libraries = subprocess.check_output(['otool', '-L', binary], text=True)
        self.assertNotIn('/_AVKit_SwiftUI.framework/', libraries)

    def test_device_payload(self):
        path = ROOT / 'device/service/vendor/e1-wifi-agent-tls-linux-aarch64'
        data = path.read_bytes()
        self.assertEqual(data[:6], b'\x7fELF\x02\x01')
        self.assertEqual(int.from_bytes(data[18:20], 'little'), 183)
        self.assertNotIn(b'/Users/', data)
        self.assertIn('TLS_HELPER_SHA256: &str = "' + digest(path) + '"',
                      (ROOT / 'desktop/runtime/src/usb_setup.rs').read_text())
        self.assertIn(digest(path), (path.parent / 'README.md').read_text())

    @unittest.skipUnless(os.environ.get('E1_TEST_APP'), 'pass E1_TEST_APP to verify the built bundle')
    def test_packaged_materials(self):
        contents = Path(os.environ['E1_TEST_APP']) / 'Contents'
        self.assertEqual((contents / 'Info.plist').read_bytes(), (HOST / 'Info.plist').read_bytes())
        binary = (contents / 'MacOS/E1Local').read_bytes()
        self.assertIn((ROOT / 'device/service/vendor/e1-wifi-agent-tls-linux-aarch64').read_bytes(), binary)
        self.assertNotIn(os.fsencode(Path.home()) + b'/', binary)
        resources = contents / 'Resources'
        self.assertEqual((resources / 'LICENSE.txt').read_bytes(), (ROOT / 'LICENSE').read_bytes())
        self.assertEqual(digest(resources / 'usb-guide.mp4'), digest(HOST / 'Resources/usb-guide.mp4'))
        self.assertEqual([p.name for p in contents.rglob('*') if p.suffix.lower() in ('.mov','.mp4')], ['usb-guide.mp4'])
        notice = (resources / 'THIRD-PARTY-NOTICES.txt').read_text()
        evidence = resources / 'ThirdParty'
        index = json.loads((evidence / 'index.json').read_text())
        self.assertEqual(set(index), set(TARGETS))
        for name in ('rust/COPYRIGHT-library.html', 'musl/COPYRIGHT', 'objc2/MIT.txt'):
            self.assertGreater((evidence / name).stat().st_size, 500)
        for platform, packages in index.items():
            lock = tomllib.loads((ROOT / TARGETS[platform] / 'Cargo.lock').read_text())
            locked = {(p['name'], p['version']): p.get('checksum') for p in lock['package']}
            self.assertIn('ring', {p['name'] for p in packages})
            for pkg in packages:
                with self.subTest(target=platform, package=pkg['name']):
                    self.assertEqual(locked[pkg['name'], pkg['version']], pkg['sha256'])
                    self.assertIn(pkg['name'] + ' ' + pkg['version'] + ' ', notice)
                    extra = (pkg.get('supplemental') or {}).get('supplementalTexts', [])
                    self.assertTrue(pkg['texts'] or extra)
                    for item in pkg['texts']:
                        self.assertEqual(digest(evidence / item['path']), item['sha256'])
                    for item in extra:
                        self.assertEqual(digest(evidence / 'supplemental' / platform / item['path']), item['sha256'])
                    if pkg['license'] == 'MPL-2.0':
                        self.assertEqual(digest(evidence / pkg['sourceArchive']), pkg['sha256'])
        self.assertIn('option-ext', notice)
        self.assertIn('MPL-2.0', notice)
        self.assertFalse(any(f.is_symlink() for f in contents.rglob('*')))


if __name__ == '__main__':
    unittest.main()
