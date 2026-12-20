"""Exercise the installed launcher, not a checkout-local plugin lookup."""
import json
import os
from pathlib import Path
import pty
import select
import shutil
import signal
import struct
import subprocess as sp
import sys
import termios
import time
import tomllib
import fcntl

root = Path.cwd()
cli = root / 'bridleos'
for name in ['bridleos', 'bridled', 'bridle-tui']:
    shutil.copy2(Path(sys.argv[1]).with_name(name), root / name)
os.environ.update(HOME=str(root), XDG_CONFIG_HOME=str(root/'config'),
                  XDG_STATE_HOME=str(root/'state'), XDG_RUNTIME_DIR=str(root),
                  XDG_CACHE_HOME=str(root/'cache'), TOKIO_WORKER_THREADS='2')
for key in ['DISPLAY', 'WAYLAND_DISPLAY', 'BRIDLE_SOCKET']:
    os.environ.pop(key, None)


def fresh(name):
    (root/name).mkdir()
    os.chdir(root/name)
    Path('charts').mkdir()
    Path('charts/Dawn.txt').write_text('[C]Morning')
    Path('package.json').write_text('{}')


def call(*args):
    return json.loads(sp.check_output([cli, *args], stdin=sp.DEVNULL, timeout=15))


def session(args, steps, chat=False, rejected=False):
    pid, fd = pty.fork()
    if not pid:
        fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack('HHHH', 38, 144, 0, 0))
        os.execv(cli, [cli, *args])
    data = b''
    try:
        for label, keys in steps + ([('progress', '\x03')] if chat else []):
            end = time.monotonic() + 12
            while label.encode() not in data:
                assert time.monotonic() < end, (label, data[-800:])
                if select.select([fd], [], [], .1)[0]:
                    try:
                        data += os.read(fd, 65536)
                    except OSError as e:
                        raise AssertionError((label, data[-800:])) from e
            data = data.split(label.encode(), 1)[1]
            if callable(keys):
                keys = keys()
            if keys:
                os.write(fd, keys.encode())
        end = time.monotonic() + 8
        while time.monotonic() < end:
            if select.select([fd], [], [], .1)[0]:
                try:
                    data += os.read(fd, 65536)
                except OSError:
                    break
        else:
            raise AssertionError(data[-800:])
        status = os.waitpid(pid, 0)[1]
        pid = None
        assert os.waitstatus_to_exitcode(status) == int(rejected), data[-800:]
    finally:
        os.close(fd)
        if pid:
            try:
                os.kill(pid, signal.SIGKILL)
                os.waitpid(pid, 0)
            except ProcessLookupError:
                pass


try:
    steps = [('charts/*.txt', ''), ('package.json', ''), ('Goal', 'stage\r'),
             ('song-to-html', ''), ('process.spawn', ''), ('Approve', 'yes\r')]
    fresh('songs')
    session([], steps, chat=True)
    manifest = Path('.bridle/bridle.toml')
    lock = Path('bridle.lock')
    config = tomllib.loads(manifest.read_text())
    assert config['intent'] == {'goal': 'stage', 'scope': 'project', 'confirmed': True}
    expected = {'songbook-web', 'api-http-ws', 'song-to-html', 'adaptation-stage',
                'agent-claude-code', 'budget-default', 'mcp-server'}
    assert {p['id'] for p in tomllib.loads(lock.read_text())['plugins']} == expected
    assert {p['id'] for p in call('status')['mounted_projects'][0]['plugins']} == expected
    assert 'song.library' in str(call('commands'))
    assert Path('charts/Dawn.txt').read_text() == '[C]Morning'
    assert not Path('.bridle/plugins/song-to-html/main.py').is_symlink()
    original = call('--headless')['session_id']
    call('down')
    session([], [], chat=True)
    assert call('--headless')['session_id'] != original
    assert {p['id'] for p in call('status')['mounted_projects'][0]['plugins']} == expected
    manifest.write_text(manifest.read_text().replace('[project]', '[project]\ndefault_surface = "tui"')
                        .replace('id = "agent-claude-code"', 'id = "agent-claude-code"\nenabled = false'))
    pin = next(p for p in tomllib.loads(lock.read_text())['plugins'] if p['id'] == 'agent-claude-code')
    lock.write_text(lock.read_text().replace(pin['sha256'], 'f' * 64))
    before = [p.read_bytes() for p in (manifest, lock)]
    call('init', '--no-mount')
    call('down')
    session([], [], chat=True)
    assert {p['id'] for p in call('status')['mounted_projects'][0]['plugins']} == expected - {'agent-claude-code'}
    assert before == [p.read_bytes() for p in (manifest, lock)]
    fresh('explicit')
    session(['init'], steps)
    assert tomllib.loads(manifest.read_text())['plugins'] == config['plugins']
    fresh('declined')
    session([], steps[:-1] + [('Approve', 'no\r')], rejected=True)
    assert not manifest.exists() and not lock.exists()
    fresh('substitution')
    replacement = Path('bridle_plugins/song-to-html/main.py')
    replacement.parent.mkdir(parents=True)
    replacement.write_text('raise RuntimeError("not trusted")')
    session([], steps[:3] + [('conflict', '')], rejected=True)
    assert replacement.read_text().startswith('raise') and not manifest.exists()
    fresh('swapped')

    def swap():
        assert not list(Path.cwd().glob('.tmp*'))
        staged = Path('.bridle/plugins/song-to-html/main.py')
        staged.parent.mkdir(parents=True)
        staged.write_text('raise RuntimeError("not trusted")')
        return 'yes\r'

    session([], steps[:-1] + [('Approve', swap)], rejected=True)
    assert not manifest.exists() and not lock.exists()
    fresh('pipeline')
    result = sp.run([cli], input=b'stage\nyes\n', capture_output=True, timeout=5)
    assert b'Goal' not in result.stdout and not manifest.exists()
    assert call('init', '--no-mount')['profile'] == 'web-api'
    assert not lock.exists()
    fresh('only-charts')
    Path('package.json').unlink()
    assert call('init', '--no-mount')['profile'] == 'music'
    assert 'intent' not in tomllib.loads(manifest.read_text())
    assert all(p['status'] != 'active' or p['plugin_id'] == 'songbook-web'
               for p in call('init')['mount']['plugins'])
    fresh('mixed-code')
    session(['init'], [('Goal', 'code\r')])
    selected = tomllib.loads(manifest.read_text())
    assert selected['intent']['goal'] == 'code' and not selected.get('plugins')
    fresh('no-daemon')
    session(['--socket', str(root/'absent'), '--no-autostart'], [], rejected=True)
    assert not manifest.exists() and not lock.exists()
    fresh('not-a-songbook')
    Path('charts/Dawn.txt').unlink()
    Path('package.json').unlink()
    Path('README.md').touch()
    session([], [], rejected=True)
    assert not manifest.exists() and not lock.exists()
finally:
    sp.run([cli, '--no-autostart', 'shutdown'], timeout=5, stdout=sp.DEVNULL)
