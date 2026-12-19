from pathlib import Path
import fcntl
import os
import runpy
import tempfile
import unittest


class BuildInstall(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.dest = self.root / 'E1 Local Debug.app'
        self.install = runpy.run_path(str(Path(__file__).resolve().parents[1] / 'Tools/install_build.py'))['install']

    def put(self, version):
        source = self.root / 'new.app'
        source.mkdir()
        (source / 'version').write_text(version)
        self.install(source, self.dest)

    def test_retains_only_one_previous_build(self):
        for version in ('one', 'two', 'three'):
            self.put(version)
        self.assertEqual((self.dest / 'version').read_text(), 'three')
        self.assertEqual((self.root / '.E1 Local Debug.app.previous/previous.bundle-backup/version').read_text(), 'two')
        self.assertEqual(len(list(self.root.iterdir())), 2)

    def test_restore_on_failed_move(self):
        self.put('one')
        with self.assertRaises(OSError):
            self.install(self.root / 'missing', self.dest)
        self.assertEqual((self.dest / 'version').read_text(), 'one')

    def test_concurrent_install_cannot_replace_current(self):
        self.put('one')
        fd = os.open(self.root, os.O_RDONLY)
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            with self.assertRaises(BlockingIOError):
                self.put('two')
        finally:
            os.close(fd)
        self.assertEqual((self.dest / 'version').read_text(), 'one')

    def test_unknown_backup_is_never_deleted(self):
        self.put('one')
        backup = self.root / '.E1 Local Debug.app.previous'
        backup.mkdir()
        with self.assertRaises(FileExistsError):
            self.put('two')
        self.assertTrue(backup.exists())
        self.assertEqual((self.dest / 'version').read_text(), 'one')


if __name__ == '__main__':
    unittest.main()
