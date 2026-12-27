"""Scope and completeness of the Windows files in the native archive."""
from pathlib import Path
import runpy
import unittest

ROOT = Path(__file__).resolve().parents[3]
export = runpy.run_path(str(ROOT / 'desktop/macos/Tools/export_source.py'))


class WindowsSource(unittest.TestCase):
    def test_windows_developer_guide(self):
        path = 'docs/development/native-windows.md'
        self.assertTrue(export['selected'](path))
        export['validate'](path, '100644', (ROOT / path).read_bytes())

    def test_host_and_verification_sources(self):
        for name in ('Host/E1Local.csproj', 'Host/app.manifest', 'Host/App.xaml', 'Host/App.xaml.cs',
                     'Host/MainWindow.xaml', 'Host/MainWindow.xaml.cs', 'Host/Native.cs',
                     'Host/Diagnostics.cs', 'Host/Desktop.cs', 'Host/Delivery.cs', 'Host/Workspace.cs',
                     'Host/Shortcuts.cs', 'Tests/Contract.csproj', 'Tests/Contract.cs',
                     'Tests/test_windows_source.py', 'Tests/Smoke.csproj', 'Tests/Smoke.cs'):
            path = 'desktop/windows/' + name
            self.assertTrue(export['selected'](path), name)
            export['validate'](path, '100644', (ROOT / path).read_bytes())

    def test_no_local_build_outputs_or_diagnostic_exports(self):
        for name in ('Host/bin/Release/test.cs', 'Host/obj/App.g.cs', 'Host/recording.wav',
                     'Host/diagnostic.json', 'Host/extra.dll', 'Tests/screenshot.png',
                     'Tests/obj/project.assets.json', 'Private/Secrets.cs', 'other.csproj'):
            self.assertFalse(export['selected']('desktop/windows/' + name), name)


if __name__ == '__main__':
    unittest.main()
