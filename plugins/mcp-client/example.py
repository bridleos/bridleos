"""Minimal offline MCP server for the mcp-stdio client example."""
import json
import sys

schema = {"type": "object", "required": ["text"], "additionalProperties": False,
          "properties": {"text": {"type": "string"}}}
tool = {"name": "echo", "description": "Echo text", "inputSchema": schema,
        "outputSchema": schema}
ready = False
for line in sys.stdin:
    request = json.loads(line)
    method = request["method"]
    if method == "notifications/initialized":
        ready = True
        continue
    if method == "initialize":
        result = {"protocolVersion": request["params"]["protocolVersion"],
                  "serverInfo": {"name": "offline-example", "version": "1"},
                  "capabilities": {"tools": {}}}
    elif method == "ping":
        result = {}
    elif ready and method == "tools/list":
        result = {"tools": [tool]}
    elif ready and method == "tools/call" and request["params"]["name"] == tool["name"]:
        data = request["params"]["arguments"]
        result = {"content": [{"type": "text", "text": data["text"]}],
                  "structuredContent": data}
    else:
        raise ValueError(method)
    print(json.dumps({"jsonrpc": "2.0", "id": request["id"], "result": result}), flush=True)
