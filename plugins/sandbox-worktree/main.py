import json
import os
import shutil
import signal
import subprocess
import sys
import tempfile
import threading

PREPARED = set()
LOCK = threading.Lock()
STDOUT_LOCK = threading.Lock()


def minimal_env(workspace):
    tmp_dir = os.path.join(workspace, ".bridle-tmp")
    os.makedirs(tmp_dir, exist_ok=True)
    return {
        "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
        "HOME": workspace,
        "TMPDIR": tmp_dir,
        "LANG": "C.UTF-8",
    }


def require_prepared(workspace):
    real = os.path.realpath(workspace)
    with LOCK:
        if real not in PREPARED:
            raise ValueError(f"workspace not prepared by sandbox: {workspace}")
    return real


def cmd_health():
    git = shutil.which("git")
    bwrap = shutil.which("bwrap")
    return {
        "ok": git is not None,
        "git": git is not None,
        "bwrap": bwrap is not None,
    }


def cmd_prepare(args):
    repo_path = os.path.realpath(args["repo_path"])
    if not os.path.isdir(repo_path):
        raise ValueError(f"repo_path not found: {repo_path}")

    base_rev = ""
    try:
        r = subprocess.run(
            ["git", "-C", repo_path, "rev-parse", "HEAD"],
            capture_output=True,
            text=True,
            timeout=5,
        )
        if r.returncode == 0:
            base_rev = r.stdout.strip()
    except Exception:
        pass

    root = tempfile.mkdtemp(prefix="bridle-sandbox-")
    ws = os.path.join(root, "ws")
    shutil.copytree(
        repo_path,
        ws,
        symlinks=False,
        ignore=shutil.ignore_patterns(
            ".bridle", "bridle_plugins", "bridle.toml", "bridle.lock", "target", "__pycache__"
        ),
    )
    real_ws = os.path.realpath(ws)
    with LOCK:
        PREPARED.add(real_ws)

    return {
        "workspace": real_ws,
        "base_revision": base_rev,
    }


def cmd_exec(args):
    ws = require_prepared(args["workspace"])
    cmd = args["cmd"]
    timeout_secs = int(args.get("timeout_secs", 60))
    max_bytes = int(args.get("max_output_bytes", 65536))

    proc = subprocess.Popen(
        cmd,
        cwd=ws,
        env=minimal_env(ws),
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        start_new_session=True,
    )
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

    truncated = len(out_b) > max_bytes or len(err_b) > max_bytes
    return {
        "exit_code": proc.returncode,
        "stdout": out_b[:max_bytes].decode("utf-8", errors="replace"),
        "stderr": err_b[:max_bytes].decode("utf-8", errors="replace"),
        "timed_out": timed_out,
        "truncated": truncated,
    }


def cmd_diff(args):
    ws = require_prepared(args["workspace"])
    if os.path.isdir(os.path.join(ws, ".git")):
        st = subprocess.run(
            ["git", "-C", ws, "status", "--porcelain"],
            capture_output=True,
            text=True,
            timeout=10,
        )
        changed = []
        for line in st.stdout.splitlines():
            if len(line) > 3:
                path = line[3:].strip()
                if path != ".bridle-tmp/":
                    changed.append(path)
        diff = subprocess.run(
            ["git", "-C", ws, "diff"],
            capture_output=True,
            text=True,
            timeout=10,
        )
        return {
            "changed_files": changed,
            "diff": diff.stdout[:65536],
        }
    return {"changed_files": [], "diff": ""}


def cmd_cleanup(args):
    ws = require_prepared(args["workspace"])
    parent = os.path.dirname(ws)
    with LOCK:
        PREPARED.discard(ws)
    if os.path.basename(parent).startswith("bridle-sandbox-"):
        shutil.rmtree(parent, ignore_errors=True)
    return {"cleaned": True}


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
        if cmd == "sandbox.health":
            return cmd_health()
        if cmd == "sandbox.prepare":
            return cmd_prepare(args)
        if cmd == "sandbox.exec":
            return cmd_exec(args)
        if cmd == "sandbox.diff":
            return cmd_diff(args)
        if cmd == "sandbox.cleanup":
            return cmd_cleanup(args)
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
