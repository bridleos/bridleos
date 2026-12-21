"""Synthetic Responses transport inside the network-isolated test namespace."""
import sys
import json
import subprocess
from http.server import HTTPServer, BaseHTTPRequestHandler


class Fixture(BaseHTTPRequestHandler):
    step = 0

    def do_GET(self):
        # Use the pinned client's bundled catalog.
        self.send_error(404)

    def do_POST(self):
        raw = self.rfile.read(int(self.headers['Content-Length']))
        if self.headers.get('Content-Encoding') == 'zstd':
            from compression import zstd
            raw = zstd.decompress(raw)
        body = json.loads(raw)
        assert self.path == '/v1/responses'
        # Codex 0.178's in-memory dummy ChatGPT identity, never a host login.
        assert self.headers.get('Authorization') == 'Bearer Access Token'
        assert body['model'] == 'gpt-6.3-astra' and 'Unsaved' not in json.dumps(body)
        assert 'tools' not in body
        additional = [i for i in body['input'] if i.get('type') == 'additional_tools']
        assert len(additional) == 1 and additional[0]['role'] == 'developer'
        namespaces = additional[0]['tools']
        assert len(namespaces) == 1 and namespaces[0]['type'] == 'namespace' and namespaces[0]['name'] == 'functions'
        assert sorted((item['type'], item['name']) for item in namespaces[0]['tools']) == [
            ('function', 'context_current'), ('function', 'song_preview')]
        outputs = {i['call_id']: json.dumps(i['output']) for i in body['input']
                   if i['type'] in ('function_call_output', 'custom_tool_call_output')}
        step = Fixture.step
        if sys.argv[1] == 'reject':
            Fixture.step += 1
            self.send_error(400, 'PRIVATE_CANARY')
            return
        if sys.argv[1] in ('model_not_found', 'invalid_prompt'):
            Fixture.step += 1
            payload = json.dumps({'error': {'code': sys.argv[1], 'message': 'PRIVATE_CANARY'}}).encode()
            self.send_response(400)
            self.send_header('Content-Type', 'application/json')
            self.send_header('Content-Length', str(len(payload)))
            self.end_headers()
            self.wfile.write(payload)
            return
        if sys.argv[1] == 'protocol':
            items = [dict(type='function_call', name='song_preview', call_id='bad',
                          arguments='{"theme":"PRIVATE_CANARY"}')]
        elif step == 0:
            assert 'Show this chart in dark mode' in json.dumps(body['input'])
            items = [dict(type='function_call', name='exec_command', call_id='shell',
                          arguments='{"cmd":"true"}'),
                     dict(type='custom_tool_call', name='apply_patch', call_id='patch',
                          input='*** Begin Patch\n*** End Patch')]
        elif step == 1:
            assert 'unsupported call: exec_command' in outputs['shell']
            assert 'unsupported custom tool call: apply_patch' in outputs['patch']
            items = [dict(type='function_call', name='context_current', call_id='read', arguments='{}')]
        elif step == 2:
            assert 'Dawn.txt' in outputs['read']
            items = [dict(type='function_call', name='song_preview', call_id='show',
                          arguments='{"theme":"dark"}')]
        else:
            assert step == 3 and 'show' in outputs
            items = [dict(type='message', id='done', role='assistant',
                          content=[dict(type='output_text', text='Done')])]
        Fixture.step += 1
        response = dict(id=f'resp_{step}')
        events = [dict(type='response.created', response=response)]
        events.extend(dict(type='response.output_item.done', item=i) for i in items)
        events.append(dict(type='response.completed', response=response))
        self.send_response(200)
        self.send_header('Content-Type', 'text/event-stream')
        self.end_headers()
        for e in events:
            self.wfile.write(f"event: {e['type']}\ndata: {json.dumps(e)}\n\n".encode())


with HTTPServer(('127.0.0.1', 18473), Fixture) as server, subprocess.Popen(['/core']) as child:
    server.timeout = 0.2
    while child.poll() is None:
        server.handle_request()
    if sys.argv[1] in ('protocol', 'reject', 'model_not_found', 'invalid_prompt'):
        assert Fixture.step == 1 and child.returncode > 0
        sys.exit(child.returncode)
    assert child.returncode == 0 and Fixture.step == 4
