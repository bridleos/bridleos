import json
import sys
from pathlib import Path

metadata = dict(id='music.chart-preview', source='skills-music', version='0.1.0',
                description='Preview a chart in light or dark mode using the live music editor')
body = Path(__file__).with_name('chart-preview.md').read_text(encoding='utf-8')


def handle(req):
    if req['method'] == 'plugin.init':
        return {'ok': True}
    if req['method'] == 'plugin.ping':
        return 'pong'
    command = req['params']['command']
    args = req['params']['args']
    if command == 'skill.search':
        return [metadata] if args['query'].casefold() in ' '.join(metadata.values()).casefold() else []
    if command == 'skill.read' and args['id'] == metadata['id']:
        return dict(metadata, body=body)
    return None


for raw in sys.stdin:
    request = json.loads(raw)
    print(json.dumps(dict(jsonrpc='2.0', id=request['id'], result=handle(request))), flush=True)
