"""One reviewed local endpoint. No URL input, proxies, redirects or response bodies."""
import http.client
import json
import sys

PORT = int(sys.argv[1]) if len(sys.argv) == 2 else None


def handle(request):
    method = request['method']
    if method == 'plugin.init':
        return {'ok': True}
    if method == 'plugin.ping':
        return 'pong'
    params = request['params']
    if (PORT is None or method != 'command.run' or params['command'] != 'api.health'
            or params.get('args', {}) != {}):
        raise ValueError()
    connection = http.client.HTTPConnection('127.0.0.1', PORT, timeout=2)
    try:
        connection.request('GET', '/health')
        with connection.getresponse() as response:
            if response.status != 200:
                raise ValueError()
            return {'healthy': True}
    finally:
        connection.close()


for line in sys.stdin:
    try:
        request = json.loads(line)
    except ValueError:
        print(json.dumps({'jsonrpc': '2.0', 'id': None,
                          'error': {'code': -32700, 'message': 'Parse error'}}), flush=True)
        continue
    if not isinstance(request, dict) or 'id' not in request:
        continue
    reply = {'jsonrpc': '2.0', 'id': request.get('id')}
    try:
        if request.get('method') not in ('plugin.init', 'plugin.ping', 'command.run'):
            raise NotImplementedError()
        reply['result'] = handle(request)
    except NotImplementedError:
        reply['error'] = {'code': -32601, 'message': 'Unknown method'}
    except (KeyError, TypeError, ValueError, OSError, http.client.HTTPException):
        reply['error'] = {'code': -32000, 'message': 'Local API check failed'}
    print(json.dumps(reply), flush=True)
