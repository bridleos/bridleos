"""No provider access here. Only the host can decide whether this plan is safe."""
import json
import sys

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
    elif method == 'command.run' and isinstance(params, dict) and params.get('command') == 'codex.plan':
        reply['result'] = dict(adapter='codex-chatgpt', resume=False,
                               tools=['context.current', 'song.preview'])
    else:
        reply['error'] = dict(code=-32601, message='unsupported method')
    print(json.dumps(reply), flush=True)
