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
        args = params.get("args") or {}
        if cmd == "budget.health":
            return {"ok": True}
        if cmd == "budget.check":
            steps = int(args.get("steps", 0))
            elapsed = int(args.get("elapsed_secs", 0))
            out_bytes = int(args.get("output_bytes", 0))
            max_steps = int(args.get("max_steps", 50))
            max_runtime = int(args.get("max_runtime_seconds", 900))
            max_output = int(args.get("max_output_bytes", 65536))

            if steps > max_steps:
                return {"allowed": False, "reason": f"steps {steps} > max_steps {max_steps}"}
            if elapsed > max_runtime:
                return {"allowed": False, "reason": f"elapsed {elapsed}s > max_runtime_seconds {max_runtime}s"}
            if out_bytes > max_output:
                return {"allowed": False, "reason": f"output {out_bytes}B > max_output_bytes {max_output}B"}
            return {"allowed": True, "reason": None}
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
