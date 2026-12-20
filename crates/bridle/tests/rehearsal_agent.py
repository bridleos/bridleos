"""Deterministic two-tool MCP client inside runner-cli's disposable checkout."""
import json
import os
import socket

assert os.environ['BRIDLE_OBJECTIVE'] == 'Show me this chart in dark mode.'
channel = socket.socket(fileno=0).makefile('rwb', buffering=0)


def send(method, params, ident):
    request = dict(jsonrpc='2.0', method=method, params=params)
    if ident is not None:
        request['id'] = ident
    channel.write(json.dumps(request).encode() + b'\n')
    if ident is not None:
        reply = json.loads(channel.readline())
        assert reply['id'] == ident
        return reply['result']


def tool(name, args, ident):
    result = send('tools/call', dict(name=name, arguments=args), ident)
    return json.loads(result['content'][0]['text'])


send('initialize', dict(protocolVersion='2025-06-18', capabilities={},
                        clientInfo=dict(name='rehearsal', version='1')), 1)
send('notifications/initialized', {}, None)
assert {t['name'] for t in send('tools/list', {}, 2)['tools']} == {'context.current', 'song.preview'}
context = tool('context.current', {}, 3)
assert context['selection'] == 'Dawn.txt' and context['dirty'] and 'Private' not in str(context)
assert tool('song.preview', {'theme': 'dark'}, 4)['revision'] == context['revision']
print('preview acknowledged')
