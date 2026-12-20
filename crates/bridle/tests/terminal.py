"""Linux integration test. Keep the slave open to check the actual termios after exit."""
import json
import os
from pathlib import Path
import pty
import select
import signal
import subprocess as sp
import sys
import termios
import time

root = Path.cwd()
cli = Path(sys.argv[1])
plugins = Path(__file__).resolve().parents[3] / 'plugins'
os.environ.update(HOME=str(root), XDG_CONFIG_HOME=str(root/'config'),
                  XDG_STATE_HOME=str(root/'state'), XDG_RUNTIME_DIR=str(root),
                  XDG_CACHE_HOME=str(root/'cache'), TOKIO_WORKER_THREADS='2')
for key in ['DISPLAY', 'WAYLAND_DISPLAY', 'BRIDLE_SOCKET']:
    os.environ.pop(key, None)
(root/'songs').mkdir()
os.chdir(root/'songs')
clients = []


def call(*args):
    result = sp.run([cli, *args], timeout=15, stdout=sp.PIPE)
    assert result.returncode == 0, result.stdout
    return json.loads(result.stdout)


class Client:
    def __init__(self):
        self.master, self.slave = pty.openpty()
        termios.tcsetwinsize(self.slave, (38, 144))
        self.before = termios.tcgetattr(self.slave)
        self.process = sp.Popen([cli], stdin=self.slave, stdout=self.slave,
                                stderr=self.slave, start_new_session=True)
        clients.append(self)
        self.data = b''

    def expect(self, text):
        end = time.monotonic() + 5
        while text.encode() not in self.data:
            if time.monotonic() > end or self.process.poll() is not None:
                raise AssertionError((text, self.data[-500:]))
            if select.select([self.master], [], [], .1)[0]:
                self.data += os.read(self.master, 65536)
        self.data = self.data.split(text.encode(), 1)[1]

    def send(self, keys):
        os.write(self.master, keys.encode())

    def close(self, crash=False):
        assert not termios.tcgetattr(self.slave)[3] & termios.ICANON
        if crash == 'launcher':
            self.process.terminate()
        elif crash:
            children = Path(f'/proc/{self.process.pid}/task/{self.process.pid}/children')
            child, = children.read_text().split()
            assert Path(f'/proc/{child}/exe').resolve() == cli.with_name('bridle-tui')
            os.kill(int(child), signal.SIGKILL)
        else:
            self.send('\x03')
        assert (self.process.wait(timeout=5) != 0) == bool(crash)
        assert self.before == termios.tcgetattr(self.slave)
        while select.select([self.master], [], [], 0)[0]:
            self.data += os.read(self.master, 65536)
        assert b'\x1b[?1049l' in self.data and b'\x1b[?25h' in self.data
        clients.remove(self)
        os.close(self.master)
        os.close(self.slave)


def prepare():
    Path('one.cho').write_text('[C]hello')
    Path('two.cho').write_text('[G]world')
    sp.check_call(['git', 'init', '-q'])
    sp.check_call(['git', 'add', 'one.cho', 'two.cho'])
    sp.check_call(['git', '-c', 'user.name=test', '-c', 'user.email=test@example.org',
                   'commit', '-qm', 'charts'])
    Path('bridle.toml').write_text(f'''[app]
name = "songs"
[agent]
runner_cmd = ["python3", "-c", "import time; time.sleep(30)"]
verify_cmd = ["true"]
[[plugins]]
id = "runner-cli"
source = "{plugins}/runner-cli"
[[plugins]]
id = "sandbox-worktree"
source = "{plugins}/sandbox-worktree"
role = "host"
[[plugins]]
id = "budget-default"
source = "{plugins}/budget-default"
role = "host"
''')
    # runner-cli requires the host services before it can activate.
    report = json.loads(sp.run([cli, 'up'], timeout=15, stdout=sp.PIPE).stdout)
    assert report['mount']['project'] == 'songs'
    for plugin, caps in [('sandbox-worktree', ['fs.write', 'service.provide.host']),
                         ('budget-default', ['service.provide.host']), ('runner-cli', [])]:
        call('plugin', 'approve', plugin, 'process.spawn', *caps)


try:
    prepare()
    session = call('--headless')['session_id']
    first = Client()
    first.expect(session)
    first.send('hello\r')
    first.expect('Offline')
    second = Client()
    second.expect('hello')
    run = call('agent', 'start', 'slow')['run_id']
    first.expect(run)
    second.expect(run)
    first.close(crash=True)
    assert call('--headless')['session_id'] == session
    assert call('agent', 'status', run)['status'] == 'running'
    second.send('\x10')
    second.expect('Palette')
    second.send('cancel\r')
    second.expect('celled')  # ratatui may reuse the 'n' from 'running'
    assert call('agent', 'status', run)['status'] == 'cancelled'
    second.close()
    third = Client()
    third.expect(session)
    third.close(crash='launcher')
finally:
    for client in clients:
        if client.process.poll() is None:
            os.killpg(client.process.pid, signal.SIGKILL)
            client.process.wait()
    sp.run([cli, '--no-autostart', 'shutdown'], timeout=5, stdout=sp.DEVNULL)
