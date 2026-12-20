"""Stateless MCP discovery provider. The host owns the transport and grants."""
import json
import sys


def tool(name, description, **fields):
    return dict(name=name, description=description, inputSchema=dict(
        type='object', properties=fields, required=list(fields), additionalProperties=False))


text = dict(type='string', minLength=1, maxLength=128)
server = dict(protocolVersion='2025-06-18', capabilities={'tools': {}},
              serverInfo=dict(name='bridle', version='0.1.0'))
tools = [
    tool('project.inspect', 'Describe the attached project'),
    tool('context.current', 'Inspect captured selection and dirty state, not the draft'),
    tool('ui.inspect', 'List permitted actions in the attached view'),
    tool('skill.search', 'Search scoped instructions by keyword', query=text),
    tool('skill.read', 'Read a discovered skill by id', id=text),
    tool('song.preview', 'Ask the editor for a one-time preview of this chart',
         theme=dict(type='string', enum=['dark', 'light'])),
]

for raw in sys.stdin:
    req = json.loads(raw)
    result = {'plugin.init': {'ok': True}, 'plugin.ping': 'pong',
              'command.run': dict(server=server, tools=tools)}[req['method']]
    print(json.dumps(dict(jsonrpc='2.0', id=req['id'], result=result)), flush=True)
