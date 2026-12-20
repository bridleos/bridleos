"""Advisory only. No objective, chart, command line or sign-in information."""
import json
import sys


def route(args):
    eligible = [p for p in args['candidates'] if p['available'] and p['tools'] == args['tools']]
    if args['preference'] is not None:
        eligible = [p for p in eligible if p['provider'] == args['preference']]
    if not eligible:
        return None
    best = min(eligible, key=lambda p: (p['cost_rank'] is None, p['cost_rank'], p['provider']))
    return best['provider']


for line in sys.stdin:
    try:
        request = json.loads(line)
    except (ValueError, RecursionError):
        continue
    if not isinstance(request, dict) or 'id' not in request:
        continue
    params = request.get('params')
    reply = dict(jsonrpc='2.0', id=request['id'])
    method = request.get('method')
    if method == 'plugin.init':
        reply['result'] = {'ok': True}
    elif method == 'plugin.ping':
        reply['result'] = 'pong'
    elif method == 'command.run' and isinstance(params, dict) and params.get('command') == 'route.preview':
        try:
            reply['result'] = {'provider': route(params['args'])}
        except (KeyError, TypeError):
            reply['error'] = dict(code=-32602, message='invalid candidates')
    else:
        reply['error'] = dict(code=-32601, message='unsupported method')
    print(json.dumps(reply), flush=True)
