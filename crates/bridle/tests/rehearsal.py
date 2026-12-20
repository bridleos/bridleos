"""Run two bare launches in separate bubblewrap PID/network namespaces.

Build with cargo build --workspace before running. Default: after first-use
assembly, remount with a confined deterministic runner and reopen via bare
launch. Only the transient objective uses trusted RPC instead of /claude + /send.
BRIDLE_LIVE_CLAUDE=synthetic-rehearsal with the live_claude_rehearsal test
opts into the stock subscription adapter on first launch only (both layouts).
"""
from contextlib import closing
import json
import os
from pathlib import Path
import select
import shutil
import socket
import sqlite3
import subprocess as sp
import sys
import time

ROOT = Path('/test')
TESTS = Path('/repo/crates/bridle/tests')
DB = ROOT/'.local/share/bridle/global.db'
MANIFEST = Path('.bridle/bridle.toml')
REQUEST = 'Put a Stage preview button here so I can do that at rehearsal.\r'
GOAL = 'Show me this chart in dark mode.'


def launch(root, layout, mode, phase):
    # Exiting the namespace tears down even setsid descendants. Only the
    # disposable home survives. Only the explicit live first phase shares
    # host networking (including loopback) and read-only subscription auth.
    if not Path(os.environ.get('NODE_PATH') or '/nonexistent').is_dir():
        raise RuntimeError('set NODE_PATH to one node_modules directory containing Playwright')
    args = ['bwrap', '--unshare-all', '--die-with-parent', '--ro-bind', '/usr', '/usr',
            '--ro-bind', '/etc', '/etc', '--dev', '/dev', '--proc', '/proc', '--tmpfs', '/tmp',
            '--symlink', 'usr/bin', '/bin', '--symlink', 'usr/lib', '/lib',
            '--symlink', 'usr/lib', '/lib64', '--bind', root, ROOT, '--chdir', ROOT,
            '--ro-bind', os.environ['NODE_PATH'], '/modules']
    for script in ('terminal.py', 'rehearsal.py', 'rehearsal.cjs'):
        args += ['--ro-bind', Path(__file__).with_name(script), TESTS/script]
    if phase == 'first' and mode == 'live':
        if os.environ.get('BRIDLE_LIVE_CLAUDE') != 'synthetic-rehearsal':
            raise RuntimeError('subscription not authorized')
        auth = Path('.claude/.credentials.json')
        # The native adapter mounts auth read-only. Don't risk a refresh
        # against a nearly expired subscription during the synthetic run.
        expires = json.loads((Path.home()/auth).read_bytes())['claudeAiOauth']['expiresAt']
        if expires / 1000 < time.time() + 1800:
            raise RuntimeError('renew Claude login outside this test first')
        args += ['--share-net', '--tmpfs', ROOT/'.claude', '--ro-bind', Path.home()/auth, ROOT/auth]
        dns = Path('/etc/resolv.conf').resolve(strict=True)
        if dns.is_relative_to('/run'):
            args += ['--ro-bind', dns, dns]
    else:
        # Claude is addressed by absolute path; Jev uses curl. Mask both,
        # and trip on any PATH-based attempts even if the app falls back.
        if Path('/usr/lib/claude-code').is_dir():
            args += ['--tmpfs', '/usr/lib/claude-code']
        for name in ('claude', 'codex', 'ollama', 'curl'):
            args += ['--ro-bind', root/'deny', ROOT/name]
            binary = (Path('/usr/bin')/name).resolve()
            if binary.is_file() and binary.is_relative_to('/usr') and not binary.is_relative_to('/usr/lib/claude-code'):
                args += ['--ro-bind', root/'deny', binary]
    if mode == 'fixture' and phase == 'first':
        args += ['--ro-bind', Path(__file__).with_name('rehearsal_agent.py'), TESTS/'rehearsal_agent.py']
        for name in ('runner-cli', 'sandbox-worktree'):
            args += ['--ro-bind', Path(__file__).parents[3]/'plugins'/name, '/plugins/'+name]
    try:
        sp.run([*args, 'python3', '-B', TESTS/'terminal.py', '/test/bridleos',
                'rehearsal', layout, mode, phase], check=True, timeout=180,
               env=dict(PATH='/test:/usr/bin', NODE_PATH='/modules', LANG='C.UTF-8'))
    finally:
        assert not (root/'attempts').exists(), 'unexpected agent or inference process'
    # Scan after shutdown too. Only the private draft sidecar may hold edits.
    views = root/'.local/share/bridle/global.db.views'
    for file in root.rglob('*'):
        if file.is_file() and not file.is_symlink() and file.parent != views:
            data = file.read_bytes()
            assert b'Private sunrise' not in data and b'Private twilight' not in data, file


def rpc(method, **params):
    with socket.socket(socket.AF_UNIX) as conn:
        conn.settimeout(10)
        conn.connect(str(ROOT/'bridle.sock'))
        data = dict(jsonrpc='2.0', id=1, method=method, params=dict(path=str(Path.cwd()), **params))
        conn.sendall(json.dumps(data).encode() + b'\n')
        reply = json.loads(conn.makefile().readline())
        assert 'error' not in reply, (method, reply)
        return reply['result']


def transient(chat, mode):
    target = rpc('context.current')
    assert target['dirty'] and target['selection'] == 'Dawn.txt'
    if mode == 'live':
        chat.send('/claude ' + GOAL + '\r')
        chat.expect('Anthropic')
        chat.expect('Dawn.txt')
        chat.expect('/send')
        run, = rpc('agent.list')['runs']
        assert run['status'] == 'blocked' and run['objective'] == GOAL
        chat.expect(run['run_id'])
        chat.send('/send ' + run['run_id'] + '\r')
    else:
        run = rpc('agent.start', objective=GOAL, bridge=dict(
            client=target['client'], revision=target['revision'], tools=['context.current', 'song.preview']))
    deadline = time.monotonic() + 100
    while True:
        result = rpc('agent.result', run_id=run['run_id'])
        if result['status'] != 'running' and not (mode == 'live' and result['status'] == 'blocked'):
            break
        assert time.monotonic() < deadline, result['status']
        time.sleep(.05)
    assert result['status'] == 'completed' and not result['changed_files'], result
    if mode == 'live':
        assert result['verification'][0]['editor_ack'] and result['verification'][0]['theme'] == 'dark'
    history = rpc('agent.events', run_id=run['run_id'])
    callbacks = [e['payload'] for e in history['events'] if e['kind'] == 'run.callback']
    assert all(c['ok'] for c in callbacks)
    tools = [c['tool'] for c in callbacks]
    if mode == 'fixture':
        assert tools == ['context.current', 'song.preview'], tools
    assert tools and tools[-1] == 'song.preview' and set(tools[:-1]) == {'context.current'}, tools
    assert 'Private sunrise' not in str(history)


def conversation(chat, mode, phase):
    steps = ['transient', 'review', 'apply'] if phase == 'first' else ['repeat', 'undo']
    with sp.Popen(['node', TESTS/'rehearsal.cjs', phase], stdin=sp.PIPE,
                  stdout=sp.PIPE, text=True) as browser:
        try:
            assert browser.stdin and browser.stdout
            for step in steps:
                assert select.select([browser.stdout], [], [], 20)[0], step
                assert browser.stdout.readline().strip() == step, step
                if step == 'transient':
                    transient(chat, mode)
                if step in ('review', 'undo'):
                    chat.send('/undo\r' if step == 'undo' else REQUEST)
                    for word in ('songbook.editor', 'Remove' if step == 'undo' else 'Add',
                                 'dark', 'selection', '[]', '/apply'):
                        chat.expect(word)
                if step in ('apply', 'undo'):
                    chat.send('/apply\r')
                    chat.expect('Installed' if step == 'apply' else 'Restored')
                if step == 'repeat':
                    chat.send(REQUEST)
                    chat.expect('unchanged')
                print(step, file=browser.stdin, flush=True)
            assert browser.wait(timeout=20) == 0
        finally:
            if browser.poll() is None:
                browser.kill()


def configure_fixture(call):
    # The stock bundle contains only the Claude planner. Select the real
    # offline planner and sandbox explicitly, before the rehearsal starts.
    call('down')
    shutil.copyfile(Path(__file__).with_name('rehearsal_agent.py'), 'agent.py')
    sp.run(['git', 'init', '-q'], check=True)
    sp.run(['git', 'add', 'charts', 'agent.py'], check=True)
    sp.run(['git', '-c', 'user.name=Fixture', '-c', 'user.email=test@example.org',
            'commit', '-qm', 'fixture'], check=True)
    Path('agent.py').unlink()  # the sandbox runs only the committed copy
    with MANIFEST.open('a') as config:
        config.write('''
[agent]
runner_cmd = ["python3", "-I", "agent.py"]
verify_cmd = ["python3", "-I", "-c", "assert open('charts/Dawn.txt').read() == '[C]Morning' and open('charts/Dusk.txt').read() == '[G]Night'"]
[[plugins]]
id = "sandbox-worktree"
role = "host"
source = "/plugins/sandbox-worktree"
[[plugins]]
id = "runner-cli"
source = "/plugins/runner-cli"
''')
    call('mount')
    call('plugin', 'approve', 'sandbox-worktree', 'process.spawn', 'fs.write', 'service.provide.host')
    call('plugin', 'approve', 'runner-cli', 'process.spawn')


def authority():
    with closing(sqlite3.connect(f'file:{DB}?mode=ro', uri=True)) as db:
        grants = db.execute('SELECT * FROM project_plugin_grants ORDER BY plugin_id, capability').fetchall()
        assert grants
        return grants, db.execute('SELECT * FROM project_plugin_trust ORDER BY plugin_id').fetchall()


def preserved():
    # Include user settings, sources, bundled code and pins; exclude Git
    # bookkeeping and the project's mutable run database.
    files = {p: p.read_bytes() for p in Path.cwd().rglob('*') if p.is_file()
             and '.git' not in p.parts and not p.name.startswith('state.db')}
    layout = ROOT/'config/bridle/tui-chat.json'
    return files, layout.read_bytes() if layout.exists() else None, authority()


def verify_private_state(first):
    views = DB.with_suffix('.db.views')
    assert not views.stat().st_mode & 0o077
    for file in views.glob('*.json'):
        assert not file.stat().st_mode & 0o077
    snapshots = [json.loads(file.read_text()) for file in views.glob('*.json')]
    drafts, = [s['drafts'] for s in snapshots if 'drafts' in s]
    assert drafts == {'Dawn.txt': '[Em]Private sunrise', 'Dusk.txt': '[Am]Private twilight'}
    layout, = [s['layout'] for s in snapshots if 'layout' in s]
    assert layout['revision'] == (1 if first else 2)
    assert bool(layout['button']) == first


def wait_opened():
    deadline = time.monotonic() + 5
    while not (ROOT/'opened').exists() or not (ROOT/'opened').stat().st_size:
        assert time.monotonic() < deadline, 'no URL from xdg-open'
        time.sleep(.02)


def exercise(Client, call, layout, mode, phase):
    first = phase == 'first'
    if not first or mode == 'fixture':
        assert [name for _, name in socket.if_nameindex()] == ['lo']
        assert not Path('/usr/lib/claude-code/claude').exists()
        assert not (ROOT/'.claude/.credentials.json').exists() and 'TYPESAFE_API_KEY' not in os.environ
    if not first:
        assert not Path('/plugins/runner-cli').exists() and not (TESTS/'rehearsal_agent.py').exists()
        baseline = preserved()
        runs = json.loads((ROOT/'runs').read_text())
    os.environ['DISPLAY'] = ':99'
    (ROOT/'opened').unlink(missing_ok=True)
    if first:
        Path('charts').mkdir()
        Path('charts/Dawn.txt').write_text('[C]Morning')
        Path('charts/Dusk.txt').write_text('[G]Night')
    chat = Client()
    if first:
        chat.expect('Goal')
        chat.send('stage\r')
        chat.expect('Approve')
        chat.send('yes\r')
    assert (b'Sidebar' in chat.expect('progress')) == (not first and layout == 'sidebar')
    wait_opened()
    if first:
        offline = MANIFEST.read_text().replace('id = "agent-claude-code"',
                                               'id = "agent-claude-code"\nenabled = false')
        assert offline != MANIFEST.read_text()
        if mode == 'fixture':
            chat.close()
            MANIFEST.write_text(offline)
            configure_fixture(call)
            (ROOT/'opened').unlink()
            chat = Client()
            assert b'Sidebar' not in chat.expect('progress')
            wait_opened()
    if first and layout == 'sidebar':
        chat.layout('preview sidebar', 'Sidebar')
        chat.layout('apply', 'Appl')
        assert json.loads((ROOT/'config/bridle/tui-chat.json').read_text())['progress'] == 'sidebar'
    if first:
        baseline = preserved()
        assert rpc('agent.list')['runs'] == []
    else:
        assert all(s['service'] not in ('agent.runner', 'llm.provider')
                   for s in rpc('service.list')['services'])
        assert rpc('agent.list')['runs'] == runs
    conversation(chat, mode, phase)
    chat.close()
    assert preserved() == baseline
    assert Path('charts/Dawn.txt').read_text() == '[C]Morning'
    assert Path('charts/Dusk.txt').read_text() == '[G]Night'
    verify_private_state(first)
    if first:
        runs = rpc('agent.list')['runs']
        assert len(runs) == 1 and runs[0]['status'] == 'completed'
        (ROOT/'runs').write_text(json.dumps(runs))
        MANIFEST.write_text(offline)
    else:
        assert rpc('agent.list')['runs'] == runs


if __name__ == '__main__':
    cli, mode = sys.argv[1:]
    for layout in ['bottom', 'sidebar']:
        root = Path.cwd()/layout
        root.mkdir()
        for binary in ('bridleos', 'bridled', 'bridle-tui'):
            shutil.copy2(Path(cli).with_name(binary), root/binary)
        opener = root/'xdg-open'
        opener.write_text('#!/bin/sh\nprintf %s "$1" > /test/opened\n')
        opener.chmod(0o700)
        deny = root/'deny'
        deny.write_text('#!/bin/sh\nprintf "%s\\n" "$0" >> /test/attempts\nexit 126\n')
        deny.chmod(0o700)
        for phase in ['first', 'restart']:
            launch(root, layout, mode, phase)
            print(layout, phase, 'passed', flush=True)
