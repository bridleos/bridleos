"""Linux integration test. Keep the slave open to check the actual termios after exit."""
import json
import fcntl
import os
from pathlib import Path
import pty
import select
import shutil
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
(root/'songs').mkdir(exist_ok=True)
os.chdir(root/'songs')
clients = []


def call(*args):
    result = sp.run([cli, *args], timeout=15, stdout=sp.PIPE)
    assert result.returncode == 0, result.stdout
    return json.loads(result.stdout)


def controlling_terminal():
    os.setsid()
    fcntl.ioctl(0, termios.TIOCSCTTY, 0)


class Client:
    def __init__(self, binary=cli):
        self.master, self.slave = pty.openpty()
        termios.tcsetwinsize(self.slave, (38, 144))
        self.before = termios.tcgetattr(self.slave)
        self.process = sp.Popen([binary], stdin=self.slave, stdout=self.slave,
                                stderr=self.slave, preexec_fn=controlling_terminal)
        clients.append(self)
        self.data = b''

    def expect(self, text):
        end = time.monotonic() + 8
        while text.encode() not in self.data:
            if time.monotonic() > end or self.process.poll() is not None:
                raise AssertionError((text, self.data[-500:]))
            if select.select([self.master], [], [], .1)[0]:
                self.data += os.read(self.master, 65536)
        before, self.data = self.data.split(text.encode(), 1)
        return before

    def send(self, keys):
        os.write(self.master, keys.encode())

    def layout(self, action, expected):
        self.send('\x10')
        self.expect('Palette')
        self.send('layout ' + action + '\r')
        self.expect(expected)

    def close(self, crash=False):
        assert not termios.tcgetattr(self.slave)[3] & termios.ICANON
        if crash == 'launcher':
            self.process.terminate()
        elif crash:
            children = Path(f'/proc/{self.process.pid}/task/{self.process.pid}/children')
            child, = [pid for pid in children.read_text().split()
                      if Path(f'/proc/{pid}/exe').resolve() == cli.with_name('bridle-tui')]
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


def paired():
    Path('charts').mkdir()
    Path('charts/Dawn.txt').write_text('[C]Morning')
    Path('charts/Dusk.txt').write_text('[G]Night')
    Path('bridle.toml').write_text(f'''[app]
name = "songs"
[surface.web]
ui_plugin = "songbook-web"
bind = "127.0.0.1:0"
[[plugins]]
id = "api-http-ws"
source = "{plugins}/api-http-ws"
role = "host"
[[plugins]]
id = "song-to-html"
source = "{plugins}/song-to-html"
[[plugins]]
id = "songbook-web"
source = "{plugins}/songbook-web"
''')
    report = json.loads(sp.run([cli, 'up'], timeout=15, stdout=sp.PIPE).stdout)
    assert {p['plugin_id'] for p in report['mount']['plugins']
            if p['status'] == 'pending_approval'} == {'api-http-ws', 'song-to-html'}
    call('plugin','approve','api-http-ws','process.spawn','service.provide.host')
    call('plugin','approve','song-to-html','process.spawn')
    session = call('--headless')['session_id']
    opener = root/'xdg-open'
    opener.write_text('#!/bin/sh\nprintf %s "$1" > opened\n')
    opener.chmod(0o700)
    os.environ.update(DISPLAY=':99', PATH=str(root)+os.pathsep+os.environ['PATH'])
    chat = Client()
    chat.expect(session)
    script = plugins.parent/'crates/bridled/tests/support/songbook.cjs'
    with sp.Popen(['node', script, 'paired'], stdin=sp.PIPE, stdout=sp.PIPE, text=True) as browser:
        try:
            assert browser.stdout is not None
            assert select.select([browser.stdout], [], [], 15)[0]
            assert browser.stdout.readline().strip() == 'dirty'
            chat.close(crash=True)
            assert call('--headless')['session_id'] == session
            browser.communicate('resume\n', timeout=15)
            assert browser.returncode == 0
        finally:
            if browser.poll() is None:
                browser.kill()
    assert Path('charts/Dawn.txt').read_text() == '[C]Morning'


try:
    if sys.argv[2:3] == ['rehearsal']:
        from rehearsal import exercise
        exercise(Client, call, *sys.argv[3:])
        sys.exit(0)
    if sys.argv[2:] == ['paired']:
        paired()
        sys.exit(0)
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
    layout = root/'config/bridle/tui-chat.json'
    fourth = Client()
    fourth.expect(session)
    fourth.send('unfinished')
    fourth.layout('inspect', 'saved')
    fourth.layout('preview sidebar', 'Sidebar')
    assert not layout.exists()
    stale = Client()
    stale.expect(session)
    stale.send('keptdraft')
    stale.layout('preview sidebar', 'Sidebar')
    fourth.layout('apply', 'Appl')
    assert json.loads(layout.read_text())['progress'] == 'sidebar'
    stale.layout('apply', 'changed')
    stale.layout('reload', 'Rel')
    stale.send('\r')
    stale.expect('keptdraft')
    stale.close()
    assert json.loads(layout.read_text())['revision'] == 1
    fourth.send('\r')
    fourth.expect('unfinished')
    fourth.close()
    # Stage replacements in a private install, never in the build directory.
    install = root/'bin'
    install.mkdir()
    install.chmod(0o700)
    for name in ['bridleos', 'bridle-tui']:
        shutil.copy2(cli.with_name(name), install/name)
    manifest = json.loads((plugins/'tui-chat/surface.json').read_text())
    candidate = install/'bridle-alternate'
    manifest['executable'] = candidate.name
    (install/'tui-chat.surface.json').write_text(json.dumps(manifest))
    (install/'tui-chat.surface.json').chmod(0o600)
    before = layout.read_bytes()
    probe = f'''#!/bin/sh
if [ "$1" = --version ]; then echo "bridle-alternate {manifest['version']}"; exit; fi
'''
    candidate.write_text(probe + 'stty raw -echo; sleep 30 & echo $! > descendant; wait\n')
    candidate.chmod(0o700)
    failed = Client(install/'bridleos')
    failed.expect('fallback')
    failed.expect(session)
    failed.expect('Sidebar')
    descendant = Path('/proc')/Path('descendant').read_text().strip()/'stat'
    try:
        assert not descendant.exists() or descendant.read_text().split()[2] == 'Z'
    finally:
        if descendant.exists() and descendant.read_text().split()[2] != 'Z':
            os.kill(int(descendant.parent.name), signal.SIGKILL)
    failed.close()
    failure = call('--safe')['failures']['tui-chat']
    assert 'timed out' in failure, failure
    assert layout.read_bytes() == before
    candidate.chmod(0o722)
    unsafe = Client(install/'bridleos')
    unsafe.expect('untrusted')
    unsafe.expect('Sidebar')
    unsafe.close()
    candidate.chmod(0o700)
    candidate.write_text(probe + 'echo READY wrong-session-that-does-not-match-the-project >&2; exit 0\n')
    bad = Client(install/'bridleos')
    bad.expect('fallback')
    bad.expect('Sidebar')
    bad.close()
    failure = call('--safe')['failures']['tui-chat']
    assert 'invalid surface readiness' in failure, failure
    candidate.write_text(probe + '''exec python3 - "$@" <<'PY'
import os, sys
session = sys.argv[sys.argv.index('--session') + 1]
os.write(2, f'READY {session}\\n'.encode())
assert os.read(2, 3) == b'GO\\n'
os.write(2, b'z' * 1000000)
sys.exit(17)
PY
''')
    crashed = Client(install/'bridleos')
    crashed.expect('fallback')
    crashed.expect('Sidebar')
    crashed.close()
    failure = call('--safe')['failures']['tui-chat']
    assert '17' in failure, failure
    candidate.write_text(probe + 'echo alternate-started; exec "${0%/*}/bridle-tui" "$@"\n')
    replacement = Client(install/'bridleos')
    replacement.expect('alternate-started')
    replacement.expect(session)
    replacement.expect('unfinished')
    replacement.expect('Sidebar')
    replacement.close()
    assert call('--safe')['failures']['tui-chat'] == failure
    assert layout.read_bytes() == before
    fifth = Client()
    fifth.expect('Sidebar')
    fifth.layout('undo', 'Restored')
    fifth.close()
    assert json.loads(layout.read_text())['progress'] == 'bottom'
    sixth = Client()
    sixth.expect('progress')
    sixth.layout('inspect', 'saved')
    sixth.close()
finally:
    for client in clients:
        if client.process.poll() is None:
            os.killpg(client.process.pid, signal.SIGKILL)
            client.process.wait()
    sp.run([cli, '--no-autostart', 'shutdown'], timeout=5, stdout=sp.DEVNULL)
