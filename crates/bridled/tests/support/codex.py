"""Synthetic Codex JSONL peer compiled only into Rust tests. No auth or network."""
import json
import os
import subprocess
import sys

assert sys.argv[2:] == ['exec', '--json', '--ephemeral', '--ignore-user-config', '--ignore-rules',
                       '--strict-config', '--sandbox', 'read-only', '--skip-git-repo-check', '-']
assert sys.stdin.read() == 'User objective: Show this chart in dark mode'
assert os.getcwd() == '/work' and not os.listdir('.')
assert not {'BRIDLE_SOCKET', 'OPENAI_API_KEY', 'CODEX_HOME'} & os.environ.keys()
assert not any(map(os.path.exists, ['/workspace', '/run/user', '/home/local/.codex']))
peer = subprocess.Popen(['/usr/bin/python3', '-I', '-S', '-c', sys.argv[1]],
                        stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)


def send(method, params, ident=1):
    assert peer.stdin and peer.stdout
    req = dict(jsonrpc='2.0', method=method, params=params)
    if ident is not None:
        req['id'] = ident
    print(json.dumps(req), file=peer.stdin, flush=True)
    if ident is not None:
        return json.loads(peer.stdout.readline())


def call(name, **args):
    return send('tools/call', dict(name=name, arguments=args))


print(json.dumps(dict(type='turn.started')))
send('initialize', dict(protocolVersion='2025-06-18', capabilities={}, clientInfo=dict(name='fixture', version='1')))
send('notifications/initialized', {}, None)
assert [t['name'] for t in send('tools/list', {})['result']['tools']] == ['context.current', 'song.preview']
assert 'error' in call('project.inspect')
assert 'error' in call('song.preview', theme='dark')
context = json.loads(call('context.current')['result']['content'][0]['text'])
assert set(context) == {'selection', 'dirty', 'revision'} and context['dirty'] and context['selection'] == 'Dawn.txt'
assert 'result' in call('song.preview', theme='dark')
assert 'error' in call('song.preview', theme='light')
assert peer.stdin
peer.stdin.close()
assert peer.wait() == 0
print(json.dumps(dict(type='turn.completed')))
