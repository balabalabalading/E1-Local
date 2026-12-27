"""The native archive is an allowlist of committed files and verified resources."""
from pathlib import Path
import runpy
import unittest


class Export(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.ops = runpy.run_path(str(Path(__file__).resolve().parents[1] / 'Tools/export_source.py'))

    def test_windows_checkout_keeps_device_payloads_unchanged(self):
        for name in ('.gitattributes', '.github/workflows/native-windows.yml', 'global.json'):
            self.assertTrue(self.ops['selected'](name), name)
            self.ops['validate'](name, '100644', (self.ops['ROOT'] / name).read_bytes())
        for name in ('device/service/boot-hook.sh.in', 'device/service/supervisor-tls.sh'):
            data = (self.ops['ROOT'] / name).read_bytes()
            self.assertNotIn(b'\r', data)
            with self.assertRaises(ValueError):
                self.ops['validate'](name, '100644', data.replace(b'\n', b'\r\n'))
        name = self.ops['AGENT']
        self.ops['validate'](name, '100755', (self.ops['ROOT'] / name).read_bytes())

    def test_public_scope(self):
        selected = self.ops['selected']
        for name in ('LICENSE', 'desktop/macos/Info.plist', 'desktop/runtime/src/lib.rs', 'desktop/voice-profile.rs',
                     'device/service/vendor/e1-wifi-agent-tls-linux-aarch64',
                     'tools/third-party/collect_evidence.py', 'shared/tls/Cargo.lock',
                     'docs/README.md', 'docs/development/native-macos.md', 'docs/validation/native-validation.md',
                     'docs/validation/udp-diagnostic.md', 'docs/legal/third-party-native.md',
                     'docs/legal/supplemental/manifest.json'):
            self.assertTrue(selected(name), name)
        for name in ('.env', 'docs/device-discovery.md', 'mac/vendor/rsadb',
                     'desktop/app/src-tauri/src/main.rs', 'desktop/app/tools/generate-third-party.py',
                     'docs/legal/supplemental/texts/third-party/README.md', '.git/config', 'mac/README.md',
                     'desktop/runtime/target/debug/app', 'desktop/macos/.env', 'device/local.db',
                     'desktop/macos/Tests/test.wav', 'device/e1_wifi_agent/adbkey',
                     'device/service/vendor/extra', 'desktop/runtime/wifi-session.json'):
            self.assertFalse(selected(name), name)

    def test_layout_helper_and_only_its_lockfile_are_exported(self):
        selected = self.ops['selected']
        for file in ('Package.swift', 'Package.resolved', 'Sources/Layout/main.swift', 'THIRD-PARTY.md'):
            self.assertTrue(selected('desktop/macos/Tools/Installer/' + file), file)
        self.assertFalse(selected('desktop/macos/Tools/Package.resolved'))
        self.assertFalse(selected('desktop/macos/Tools/Installer/.build/checkout/File.swift'))

    def test_export_does_not_copy_metadata_or_symlinks(self):
        validate = self.ops['validate']
        for path, mode, data in (
            ('desktop/macos/Info.plist', '120000', b'/tmp/private'),
            ('desktop/runtime/src/lib.rs', '100644', b'/Us' + b'ers/example/private'),
            ('desktop/macos/Sources/Demo.swift', '100644', b'\x7fELF\x00'),
            ('docs/images/menu.png', '100644', b'not-an-image'),
            ('device/service/vendor/e1-wifi-agent-tls-linux-aarch64', '100755', b'changed')
        ):
            with self.assertRaises(ValueError, msg=path):
                validate(path, mode, data)
        validate('desktop/runtime/src/lib.rs', '100644', b'// normal source')

    def test_bug_form_is_an_explicit_public_entry(self):
        name = '.github/ISSUE_TEMPLATE/bug_report.yml'
        self.assertTrue(self.ops['selected'](name))
        self.assertTrue(self.ops['selected']('.github/ISSUE_TEMPLATE/bug_report.md'))
        self.assertFalse(self.ops['selected']('.github/ISSUE_TEMPLATE/private.yml'))
        self.ops['validate'](name, '100644', (self.ops['ROOT'] / name).read_bytes())

    def test_only_reviewed_guide_video_is_exportable(self):
        name = 'desktop/macos/Resources/usb-guide.mp4'
        self.assertTrue(self.ops['selected'](name))
        self.assertFalse(self.ops['selected']('desktop/macos/Resources/personal.MOV'))
        self.assertFalse(self.ops['selected']('desktop/macos/Resources/another.mp4'))
        self.ops['validate'](name, '100644', (self.ops['ROOT'] / name).read_bytes())
        with self.assertRaises(ValueError):
            self.ops['validate'](name, '100644', b'unreviewed video')

    def test_local_links_must_resolve(self):
        verify = self.ops['check_links']
        verify({'README.md': b'[docs](docs/test.md#example)', 'docs/test.md': b'# Example'})
        with self.assertRaises(ValueError):
            verify({'README.md': b'<img src="missing.png">'})
        with self.assertRaises(ValueError):
            verify({'README.md': b'[see](../outside)'})

if __name__ == '__main__':
    unittest.main()
