import json
import os
import signal
import subprocess
import sys
import threading

ACTIVE = {}
ACTIVE_LOCK = threading.Lock()
STDOUT_LOCK = threading.Lock()


def isolated_env(workspace, objective):
    # Strip daemon socket / runtime dir so the runner subprocess cannot reach bridled directly.
    env = {
        k: v
        for k, v in os.environ.items()
        if k not in ("BRIDLE_SOCKET", "XDG_RUNTIME_DIR")
    }
    env["BRIDLE_WORKSPACE"] = workspace
    env["BRIDLE_OBJECTIVE"] = objective
    return env


def cmd_run(args):
    run_id = args["run_id"]
    workspace = args["workspace"]
    objective = args["objective"]
    runner_cmd = args["runner_cmd"]
    timeout_secs = int(args.get("timeout_secs", 300))
    max_bytes = int(args.get("max_output_bytes", 65536))

    proc = subprocess.Popen(
        runner_cmd,
        cwd=workspace,
        env=isolated_env(workspace, objective),
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        start_new_session=True,
    )
    with ACTIVE_LOCK:
        ACTIVE[run_id] = {"proc": proc, "cancelled": False}

    timed_out = False
    try:
        out_b, err_b = proc.communicate(timeout=timeout_secs)
    except subprocess.TimeoutExpired:
        timed_out = True
        try:
            os.killpg(proc.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        out_b, err_b = proc.communicate()
    finally:
        with ACTIVE_LOCK:
            entry = ACTIVE.pop(run_id, None)
            cancelled = bool(entry and entry["cancelled"])

    stdout = out_b[:max_bytes].decode("utf-8", errors="replace")
    stderr = err_b[:max_bytes].decode("utf-8", errors="replace")
    return {
        "exit_code": proc.returncode,
        "summary": stdout.strip(),
        "stderr": stderr.strip(),
        "timed_out": timed_out,
        "cancelled": cancelled,
        "truncated": len(out_b) > max_bytes or len(err_b) > max_bytes,
        "usage": "unknown",
    }


def cmd_cancel(args):
    run_id = args["run_id"]
    with ACTIVE_LOCK:
        entry = ACTIVE.get(run_id)
        if not entry:
            return {"cancelled": False}
        entry["cancelled"] = True
        proc = entry["proc"]
    try:
        os.killpg(proc.pid, signal.SIGKILL)
    except ProcessLookupError:
        pass
    return {"cancelled": True}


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
        if cmd == "runner.run":
            return cmd_run(args)
        if cmd == "runner.cancel":
            return cmd_cancel(args)
        raise ValueError(f"unknown command: {cmd}")
    raise ValueError(f"unknown method: {method}")


def process_line(raw):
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
    with STDOUT_LOCK:
        sys.stdout.write(json.dumps(resp) + "\n")
        sys.stdout.flush()


def main():
    for raw in sys.stdin:
        raw = raw.strip()
        if not raw:
            continue
        t = threading.Thread(target=process_line, args=(raw,), daemon=True)
        t.start()


if __name__ == "__main__":
    main()
