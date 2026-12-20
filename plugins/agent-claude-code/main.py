"""Plan only. The host owns disclosure, authentication, transport and verification."""
import json
import sys

for line in sys.stdin:
    request = json.loads(line)
    if "id" not in request:
        continue
    response = dict(jsonrpc="2.0", id=request["id"])
    method = request.get("method")
    if method == "plugin.init":
        response["result"] = {"ok": True}
    elif method == "plugin.ping":
        response["result"] = "pong"
    elif method == "command.run" and request.get("params", {}).get("command") == "runner.plan":
        response["result"] = {"adapter": "claude-subscription", "resume": False,
                              "tools": ["context.current", "song.preview"]}
    else:
        response["error"] = {"code": -32601, "message": "unsupported method"}
    print(json.dumps(response), flush=True)