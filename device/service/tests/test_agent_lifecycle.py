"""Native process acceptance; Linux interface binding remains a device gate."""
import os
from pathlib import Path
import signal
import socket
import subprocess
import tempfile
import time
import unittest

TOKEN = '01'*32

@unittest.skipUnless(os.environ.get('E1_AGENT_BINARY'), 'set E1_AGENT_BINARY to native helper')
class AgentLifecycleTest(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix='e1-agent-lifecycle-')
        self.root = Path(self.temp.name)/'.e1-local-agent-0123456789abcdef';self.root.mkdir()
        for name in ['token','enabled','install.json','database']:
            (self.root/name).write_text(TOKEN if name=='token' else 'owned')
        self.arecord = self.root/'fake-arecord'
        self.arecord.write_text(
            '#!/bin/sh\n'
            'if [ "$1" = "--fixture-check" ]; then exit 0; fi\n'
            'echo "$$" > "$(dirname "$0")/capture.pid"\n'
            'exec /usr/bin/yes 0\n'
        )
        self.arecord.chmod(0o700)
        with socket.socket() as s:
            s.bind(('127.0.0.1',0));self.port=s.getsockname()[1]
        binary=str(Path(os.environ['E1_AGENT_BINARY']).resolve())
        self.process=subprocess.Popen([binary,'--bind',f'127.0.0.1:{self.port}','--lifecycle','persistent','--token-file',str(self.root/'token'),'--database',str(self.root/'database'),'--recording-root',str(self.root),'--arecord',str(self.arecord)],stderr=subprocess.PIPE)
        until=time.monotonic()+3
        while time.monotonic()<until:
            if self.process.poll() is not None:
                self.fail('helper exited: '+self.process.stderr.read().decode(errors='replace'))
            try:
                sock=self.command('PING');self.assertTrue(self.line(sock).startswith(b'OK E1-WIFI/'));sock.close();return
            except OSError:time.sleep(.05)
        self.fail('helper did not listen')
    def tearDown(self):
        if self.process.poll() is None:
            self.process.terminate()
            try:self.process.wait(timeout=4)
            except subprocess.TimeoutExpired:self.process.kill();self.process.wait()
        self.process.stderr.close();self.temp.cleanup()
    def command(self, command):
        s=socket.create_connection(('127.0.0.1',self.port),timeout=2)
        s.sendall(f'AUTH {TOKEN}\n{command}\n'.encode());return s
    def line(self,s):
        b=bytearray()
        while not b.endswith(b'\n'):
            chunk=s.recv(1)
            if not chunk:break
            b.extend(chunk)
        return bytes(b)
    def test_stop_disables_and_keeps_installed_files(self):
        s=self.command('STOP');self.assertEqual(self.line(s),b'OK service stopping\n');s.close()
        self.process.wait(timeout=3);self.assertEqual(self.process.returncode,0)
        self.assertFalse((self.root/'enabled').exists())
        for name in ['token','install.json','database']:self.assertTrue((self.root/name).exists())
    def test_sigterm_closes_active_capture_and_keeps_enable_marker(self):
        # First execution of a newly generated script can take longer than
        # the device's first-sample deadline. Prepare only the mock here.
        subprocess.run([self.arecord, '--fixture-check'], check=True, timeout=5)
        s=self.command('MIC');self.assertEqual(self.line(s),b'OK PCM S16_LE 16000 1\n')
        self.assertTrue(s.recv(64));pid=int((self.root/'capture.pid').read_text())
        self.process.send_signal(signal.SIGTERM);self.process.wait(timeout=4)
        self.assertEqual(self.process.returncode,0);self.assertTrue((self.root/'enabled').exists())
        self.assertTrue((self.root/'token').exists());s.close()
        with self.assertRaises(ProcessLookupError):os.kill(pid,0)

if __name__=='__main__':unittest.main()
