import os
from pathlib import Path
import shutil
import signal
import subprocess
import tempfile
import time
import unittest

SOURCE = Path(__file__).resolve().parents[1] / 'supervisor.sh'

class SupervisorTest(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix='e1-supervisor-')
        self.root = Path(self.temp.name)/'.e1-local-agent-0123456789abcdef'
        self.root.mkdir(); (self.root/'enabled').touch(); (self.root/'token').write_text('a'*64)
        self.db = self.root/'database'; self.recordings = self.root/'recordings'
        flock = self.root/'flock'
        flock.write_text('#!'+shutil.which('python3')+'\nimport fcntl,sys\ntry: fcntl.flock(9,fcntl.LOCK_EX|fcntl.LOCK_NB)\nexcept BlockingIOError: sys.exit(1)\n')
        flock.chmod(0o700)
        script = SOURCE.read_text().replace('/usr/bin/flock', str(flock)).replace('database=/userdata/databases/E1-DATA.db', 'database='+str(self.db)).replace('recording_root=/mnt/sdcard', 'recording_root='+str(self.recordings))
        (self.root/'supervisor.sh').write_text(script)
        agent = self.root/'e1-wifi-agent'
        agent.write_text('''#!/bin/sh
root="$(dirname "$0")"
echo started >> "$root/runs"
if [ -f "$root/crash-once" ]; then rm "$root/crash-once"; exit 1; fi
while [ -f "$root/enabled" ]; do sleep 0.1; done
'''); agent.chmod(0o700)
        self.processes = []
    def tearDown(self):
        (self.root/'enabled').unlink(missing_ok=True)
        for p in self.processes:
            if p.poll() is None:
                p.send_signal(signal.SIGTERM)
                try: p.wait(timeout=3)
                except subprocess.TimeoutExpired: p.kill();p.wait()
        for p in self.processes:
            if p.stderr: p.stderr.close()
        self.temp.cleanup()
    def ready(self): self.db.touch();self.recordings.mkdir(exist_ok=True)
    def launch(self):
        p=subprocess.Popen(['/bin/sh',str(self.root/'supervisor.sh')],stdout=subprocess.DEVNULL,stderr=subprocess.PIPE)
        self.processes.append(p);return p
    def runs(self):
        p=self.root/'runs';return len(p.read_text().splitlines()) if p.exists() else 0
    def wait_runs(self,n):
        deadline=time.monotonic()+6
        while time.monotonic()<deadline:
            if self.runs()>=n:return
            time.sleep(.05)
        self.fail(f'expected {n} launches, got {self.runs()}')
    def test_waits_for_storage_then_stops_without_restart(self):
        p=self.launch();time.sleep(.3);self.assertEqual(self.runs(),0)
        self.ready();self.wait_runs(1);(self.root/'enabled').unlink();p.wait(timeout=4)
        time.sleep(.2);self.assertEqual(self.runs(),1)
        self.assertFalse((self.root/'supervisor.pid').exists());self.assertFalse((self.root/'agent.pid').exists())
    def test_kernel_lock_prevents_duplicate_and_recovers_stale_pid(self):
        self.ready();(self.root/'supervisor.pid').write_text('1\n')
        first=self.launch();self.wait_runs(1);second=self.launch();second.wait(timeout=2)
        self.assertEqual(self.runs(),1);self.assertIsNone(first.poll())
    def test_crash_restarts_while_enabled(self):
        self.ready();(self.root/'crash-once').touch();p=self.launch();self.wait_runs(2)
        (self.root/'enabled').unlink();p.wait(timeout=4);self.assertEqual(self.runs(),2)

if __name__=='__main__': unittest.main()
