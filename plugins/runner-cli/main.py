"""Plan only. The host executes the returned argv exclusively in its sandbox."""
import json
import sys


def handle(req):
    if req['method'] == 'plugin.init':
        return {'ok': True}
    if req['method'] == 'plugin.ping':
        return 'pong'
    params = req['params']
    if req['method'] == 'command.run' and params['command'] == 'runner.plan':
        return {'argv': params['args']['runner_cmd'], 'resume': False}
    raise ValueError('unsupported request')


for raw in sys.stdin:
    try:
        request = json.loads(raw)
    except ValueError:
        continue
    if not isinstance(request, dict) or 'id' not in request:
        continue
    reply = {'jsonrpc': '2.0', 'id': request['id']}
    try:
        reply['result'] = handle(request)
    except (KeyError, ValueError, TypeError) as error:
        reply['error'] = {'code': -32602, 'message': str(error)}
    print(json.dumps(reply), flush=True)
