"""Offline intent recognizer. No editor buffer, host methods or mutation."""
import json
import re
import sys


def handle(request):
    if request['method'] == 'plugin.init':
        return {'ok': True}
    if request['method'] == 'plugin.ping':
        return 'pong'
    params = request.get('params', {})
    if params.get('command') != 'adaptation.plan':
        return None
    args = params['args']
    words = ' '.join(re.findall('[a-z]+', args['objective'].casefold()))
    if (args['view'] == 'songbook.editor' and 'song.preview' in args['actions']
            and re.fullmatch(r'(please )?(put|add|give me|create) (a )?stage preview button( here)?( so i can do that at rehearsal)?', words)):
        return dict(label='Stage preview', action='song.preview', binding='selection', theme='dark')
    return None


for line in sys.stdin:
    req = json.loads(line)
    print(json.dumps(dict(jsonrpc='2.0', id=req['id'], result=handle(req))), flush=True)
