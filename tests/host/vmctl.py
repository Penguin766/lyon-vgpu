"""Small helpers for host-side tests of a running lyon-ctl VM.

    from vmctl import Vm
    vm = Vm('win11')
    vm.qmp('input-send-event', {...})       # QMP (one connection, kept)
    vm.put(local_bytes, r'C:\\x\\y.txt')     # guest agent: write a file
    vm.read(r'C:\\x\\y.txt')                 # ... read one (None if it can't be opened)
    vm.type(r'C:\\x\\y.log')                 # ... read a text file still being written
    vm.exec('cmd /c dir C:\\')               # ... run a command as SYSTEM, (exit, output)
    vm.run_in_session('name', 'cmd line')    # run in the logged-on user's session, wait

Guest-agent calls go one at a time over one connection; nothing here runs
two at once. The guest agent runs as SYSTEM in session 0: windows, the
cursor and the foreground belong to the user's session, which
run_in_session reaches through a one-shot scheduled task (/it).
"""
import base64
import json
import os
import socket
import time


def _runtime(vm):
    return os.path.join(os.environ.get('XDG_RUNTIME_DIR', f'/tmp/lyon-ctl-{os.getuid()}'), 'lyon-ctl', vm)


class Vm:
    def __init__(self, name):
        self.name = name
        self._qmp = None
        self._qga = None

    # -- QMP ---------------------------------------------------------------
    def qmp(self, cmd, args=None):
        if self._qmp is None:
            s = socket.socket(socket.AF_UNIX)
            s.settimeout(10)
            s.connect(os.path.join(_runtime(self.name), 'qmp.sock'))
            self._qmp = s.makefile('rw')
            self._qmp.readline()
            self.qmp('qmp_capabilities')
        self._qmp.write(json.dumps({'execute': cmd, **({'arguments': args} if args else {})}) + '\n')
        self._qmp.flush()
        while True:
            r = json.loads(self._qmp.readline())
            if 'error' in r:
                raise RuntimeError(f'QMP {cmd}: {r["error"]}')
            if 'return' in r:
                return r['return']

    def tablet(self, x, y, w, h):
        """Puts the guest's cursor at pixel x,y of a w x h desktop (usb-tablet)."""
        self.qmp('input-send-event', {'events': [
            {'type': 'abs', 'data': {'axis': 'x', 'value': x * 32767 // (w - 1)}},
            {'type': 'abs', 'data': {'axis': 'y', 'value': y * 32767 // (h - 1)}}]})

    def mouse(self, dx, dy=0):
        """Relative motion on the usb-mouse (patches/qemu/0017 routes it)."""
        ev = [{'type': 'rel', 'data': {'axis': 'x', 'value': dx}}]
        if dy:
            ev.append({'type': 'rel', 'data': {'axis': 'y', 'value': dy}})
        self.qmp('input-send-event', {'events': ev})

    # -- guest agent -------------------------------------------------------
    def _call(self, cmd, args=None, timeout=60):
        if self._qga is None:
            s = socket.socket(socket.AF_UNIX)
            s.connect(os.path.join(_runtime(self.name), 'qga.sock'))
            f = s.makefile('rw', encoding='latin-1', newline='\n')
            token = int(time.time() * 1000) & 0xffffff
            s.settimeout(10)
            f.write(json.dumps({'execute': 'guest-sync-delimited', 'arguments': {'id': token}}) + '\n')
            f.flush()
            while True:
                line = f.readline().lstrip('\xff')
                if line.strip() and json.loads(line).get('return') == token:
                    break
            self._qga = (s, f)
        s, f = self._qga
        s.settimeout(timeout)
        f.write(json.dumps({'execute': cmd, **({'arguments': args} if args else {})}) + '\n')
        f.flush()
        r = json.loads(f.readline())
        if 'error' in r:
            raise RuntimeError(f'guest agent {cmd}: {r["error"].get("desc", r["error"])}')
        return r['return']

    def put(self, data, path):
        if isinstance(data, str):
            data = data.encode('utf-8')
        h = self._call('guest-file-open', {'path': path, 'mode': 'wb'})
        try:
            for i in range(0, len(data), 48 << 10):
                self._call('guest-file-write', {'handle': h, 'buf-b64': base64.b64encode(data[i:i + (48 << 10)]).decode()})
        finally:
            self._call('guest-file-close', {'handle': h})

    def read(self, path):
        """The file's bytes, or None if it can't be opened now (missing, or
        open for writing elsewhere: the agent shares files for reading only)."""
        try:
            h = self._call('guest-file-open', {'path': path, 'mode': 'rb'})
        except RuntimeError:
            return None
        out = b''
        try:
            while True:
                r = self._call('guest-file-read', {'handle': h, 'count': 48 << 10})
                out += base64.b64decode(r['buf-b64'])
                if r.get('eof') or not r['count']:
                    break
        finally:
            self._call('guest-file-close', {'handle': h})
        return out

    def type(self, path):
        """A text file's contents, read with `type`, which (unlike read)
        opens a file another program is still writing."""
        # No quotes: the guest agent escapes them, and cmd then sees a bad path.
        code, out = self.exec(f'type {path}', 60)
        return out if code == 0 else None

    def exec(self, cmdline, timeout=600):
        """Runs `cmd /c CMDLINE` as SYSTEM; returns (exit code, output)."""
        pid = self._call('guest-exec', {'path': 'cmd.exe', 'arg': ['/c', cmdline], 'capture-output': True})['pid']
        end = time.monotonic() + timeout
        while True:
            st = self._call('guest-exec-status', {'pid': pid})
            if st.get('exited'):
                out = base64.b64decode(st.get('out-data', '')) + base64.b64decode(st.get('err-data', ''))
                return st.get('exitcode', -1), out.decode('utf-8', 'replace').replace('\r', '')
            if time.monotonic() > end:
                raise TimeoutError(cmdline)
            time.sleep(0.1)

    def user(self):
        """The user logged on at the console."""
        self.exec(r'mkdir C:\lyon-tests 2>nul')
        self.put('(Get-CimInstance Win32_ComputerSystem).UserName', r'C:\lyon-tests\user.ps1')
        _, out = self.exec(r'powershell -NoProfile -ExecutionPolicy Bypass -File C:\lyon-tests\user.ps1', 60)
        name = out.strip().splitlines()[-1] if out.strip() else ''
        if not name:
            raise RuntimeError('no user is logged on in the guest')
        return name.split('\\')[-1]

    def run_in_session(self, name, cmdline, wait=300, user=None, elevated=False):
        """Runs CMDLINE in the logged-on user's session (output to
        C:\\lyon-tests\\logs\\NAME.out) and waits up to WAIT seconds for it;
        returns (exit code or None, output). A CMDLINE that starts programs
        with `start` returns at once and leaves them running. elevated: as
        administrator (the task's highest run level; no UAC prompt)."""
        user = user or self.user()
        self.exec(r'mkdir C:\lyon-tests\logs 2>nul')
        script = f'@echo off\r\n{cmdline} > C:\\lyon-tests\\logs\\{name}.out 2>&1\r\necho %ERRORLEVEL% > C:\\lyon-tests\\logs\\{name}.done\r\n'
        self.put(script, rf'C:\lyon-tests\run-{name}.cmd')
        self.exec(rf'del /q C:\lyon-tests\logs\{name}.done 2>nul & '
                  rf'schtasks /create /f /tn lyon-test-{name} /tr C:\lyon-tests\run-{name}.cmd /sc once /st 23:59 /ru {user} /it{" /rl highest" if elevated else ""} >nul && '
                  rf'schtasks /run /tn lyon-test-{name} >nul')
        code, end = None, time.monotonic() + wait
        while time.monotonic() < end:
            time.sleep(0.5)
            done = self.read(rf'C:\lyon-tests\logs\{name}.done')
            if done and done.strip():
                code = int(done.strip())
                break
        self.exec(rf'schtasks /delete /f /tn lyon-test-{name} >nul')
        out = self.read(rf'C:\lyon-tests\logs\{name}.out') or b''
        return code, out.decode('utf-8', 'replace').replace('\r', '')
