"""Real MCP client inside the disposable bwrap workspace. No host RPC."""
import json
import os
import socket


assert 'BRIDLE_SOCKET' not in os.environ and not os.path.exists('/run/user')
assert os.environ['HOME'] == '/workspace'
channel = socket.socket(fileno=0).makefile('rwb', buffering=0)


def send(method, params, ident=1):
    request = dict(jsonrpc='2.0', method=method, params=params)
    if ident is not None:
        request['id'] = ident
    channel.write(json.dumps(request).encode() + b'\n')
    if ident is not None:
        reply = json.loads(channel.readline())
        assert reply['id'] == ident and reply['jsonrpc'] == '2.0'
        return reply


def call(name, **args):
    return send('tools/call', dict(name=name, arguments=args))


def read(reply):
    return json.loads(reply['result']['content'][0]['text'])


assert send('initialize', dict(protocolVersion='2025-06-18', capabilities={}, clientInfo=dict(name='fixture',version='1')))['result']['capabilities'] == {'tools': {}}
send('notifications/initialized', {}, None)
tools = send('tools/list', {})['result']['tools']
if os.environ['BRIDLE_OBJECTIVE'] == 'read-only':
    assert [t['name'] for t in tools] == ['context.current']
    assert read(call('context.current'))['selection'] == 'Dawn.txt'
    assert 'error' in call('song.preview', theme='dark')
    print('read-only')
    raise SystemExit
assert {t['name'] for t in tools} == {'project.inspect','context.current','ui.inspect','skill.search','skill.read','song.preview'}
assert all(t['inputSchema']['additionalProperties'] is False for t in tools)
assert read(call('project.inspect'))['name'] == 'Songbook'
assert read(call('ui.inspect'))['actions'] == ['song.preview']
context = read(call('context.current'))
assert context['selection'] == 'Dawn.txt' and context['dirty'] and 'Unsaved' not in str(context)
assert 'error' in call('context.current', path='../other')
assert 'error' in call('song.preview', theme=True)
assert 'error' in call('song.preview', theme='dark', revision=1)
for method in ['plugin.approve','agent.approve','agent.start','command.run','sandbox.exec']:
    assert 'error' in call(method)
skill = read(call('skill.search', query='music'))[0]
assert skill['source'] == 'skills-music' and skill['version']
assert 'song.preview' in read(call('skill.read', id=skill['id']))['body']
assert 'error' in call('skill.read', id='../other')
if os.environ['BRIDLE_OBJECTIVE'] == 'expire':
    try:
        call('song.preview', theme='dark')
    except json.JSONDecodeError:
        assert channel.read(1) == b''
        print('channel closed')
        raise SystemExit
    raise AssertionError('expired bridge still open')
result = call('song.preview', theme='dark')
if os.environ['BRIDLE_OBJECTIVE'] == 'unavailable':
    assert result['error']['message'] == 'preview unavailable'
    print('no editor')
elif os.environ['BRIDLE_OBJECTIVE'] == 'stale':
    assert 'error' in result
    print('stale rejected')
else:
    assert os.environ['BRIDLE_OBJECTIVE'] == 'Show this chart in dark mode'
    assert read(result)['revision'] == context['revision']
    print('preview acknowledged')
