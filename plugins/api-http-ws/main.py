import json
import sys


def handle(req):
    method = req.get("method")
    params = req.get("params") or {}

    if method == "plugin.init":
        return {"ok": True}
    if method == "plugin.ping":
        return "pong"
    if method == "command.run":
        cmd = params.get("command")
        if cmd == "api.info":
            return {
                "service": "api.service",
                "endpoints": {
                    "rpc": "POST /api/rpc",
                    "events": "GET /api/events?after_seq=0",
                    "health": "GET /api/health",
                    "static": "GET /*",
                },
                "auth": "bearer-token + loopback-origin",
            }
        raise ValueError(f"unknown command: {cmd}")
    raise ValueError(f"unknown method: {method}")


def main():
    for raw in sys.stdin:
        raw = raw.strip()
        if not raw:
            continue
        req = json.loads(raw)
        req_id = req.get("id")
        try:
            result = handle(req)
            resp = {"jsonrpc": "2.0", "id": req_id, "result": result}
        except Exception as exc:
            resp = {
                "jsonrpc": "2.0",
                "id": req_id,
                "error": {"code": -32000, "message": str(exc)},
            }
        sys.stdout.write(json.dumps(resp) + "\n")
        sys.stdout.flush()


if __name__ == "__main__":
    main()
