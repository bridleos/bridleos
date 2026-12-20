import json
import os
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import threading

PREPARED = set()
ACTIVE_EXECS = {}
CANCELLED_RUNS = set()
LOCK = threading.Lock()
STDOUT_LOCK = threading.Lock()


def bwrap_cmd_for(workspace, cmd, objective=None):
    args = [
        "bwrap",
        "--die-with-parent",
        "--unshare-net",
        "--unshare-pid",
        "--proc", "/proc",
        "--dev", "/dev",
        "--tmpfs", "/tmp",
    ]
    for ro_path in (
        "/usr",
        "/bin",
        "/sbin",
        "/lib",
        "/lib64",
        "/etc/alternatives",
        "/etc/ld.so.cache",
        "/etc/ld.so.conf",
        "/etc/ld.so.conf.d",
    ):
        if os.path.exists(ro_path):
            args.extend(["--ro-bind", ro_path, ro_path])

    args.extend([
        "--bind", workspace, "/workspace",
        "--chdir", "/workspace",
        "--clearenv",
        "--setenv", "PATH", "/usr/bin:/bin",
        "--setenv", "HOME", "/workspace",
        "--setenv", "TMPDIR", "/tmp",
        "--setenv", "LANG", "C.UTF-8",
    ])
    if objective is not None:
        args.extend(["--setenv", "BRIDLE_OBJECTIVE", objective])
    args.append("--")
    args.extend(cmd)
    return args


def require_prepared(workspace):
    real = os.path.realpath(workspace)
    with LOCK:
        if real not in PREPARED:
            raise ValueError(f"workspace not prepared by sandbox: {workspace}")
    return real


def cmd_health():
    git = shutil.which("git")
    bwrap = shutil.which("bwrap")
    if not git or not bwrap:
        return {"ok": False, "git": bool(git), "bwrap": bool(bwrap)}

    # Fail-closed probe: verify bwrap can actually create a confined namespace here.
    probe_dir = tempfile.mkdtemp(prefix="bridle-probe-")
    try:
        r = subprocess.run(
            bwrap_cmd_for(probe_dir, ["/bin/true"]),
            capture_output=True,
            timeout=5,
        )
        ok = r.returncode == 0
        return {
            "ok": ok,
            "git": True,
            "bwrap": True,
            "probe_stderr": r.stderr.decode("utf-8", errors="replace").strip() if not ok else "",
        }
    except Exception as exc:
        return {"ok": False, "git": True, "bwrap": True, "error": str(exc)}
    finally:
        shutil.rmtree(probe_dir, ignore_errors=True)


def cmd_prepare(args):
    repo_path = os.path.realpath(args["repo_path"])
    if not os.path.isdir(repo_path):
        raise ValueError(f"repo_path not found: {repo_path}")

    rev = subprocess.run(
        ["git", "-C", repo_path, "rev-parse", "HEAD"],
        capture_output=True,
        text=True,
        timeout=5,
    )
    if rev.returncode != 0:
        raise ValueError(f"repo_path must be a git repository with a valid HEAD: {rev.stderr.strip()}")
    base_rev = rev.stdout.strip()

    root = tempfile.mkdtemp(prefix="bridle-sandbox-")
    ws = os.path.join(root, "ws")
    os.makedirs(ws, exist_ok=True)

    # Extract clean HEAD via `git archive` (no dirty edits, no .bridle, no host symlinks).
    arch = subprocess.Popen(
        ["git", "-C", repo_path, "archive", "--format=tar", "HEAD"],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )
    untar = subprocess.Popen(
        ["tar", "-xf", "-", "-C", ws],
        stdin=arch.stdout,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )
    arch.stdout.close()
    _, untar_err = untar.communicate(timeout=30)
    _, arch_err = arch.communicate(timeout=30)
    if arch.returncode != 0 or untar.returncode != 0:
        shutil.rmtree(root, ignore_errors=True)
        raise ValueError(
            f"failed to archive HEAD: {arch_err.decode('utf-8', 'replace')} {untar_err.decode('utf-8', 'replace')}"
        )

    # Remove any repo-level bridle config from the disposable workspace.
    for drop in ("bridle.toml", "bridle.lock", ".bridle", "bridle_plugins"):
        p = os.path.join(ws, drop)
        if os.path.isdir(p):
            shutil.rmtree(p, ignore_errors=True)
        elif os.path.exists(p):
            os.remove(p)

    # Initialize clean baseline git repo with GIT_DIR *outside* the mounted workspace
    # so the confined runner can never tamper with `.git` config or hide edits via `git commit`!
    git_dir = os.path.join(root, "base.git")
    git_base = ["git", f"--git-dir={git_dir}", f"--work-tree={ws}", "-c", "core.fsmonitor=false"]
    subprocess.run(git_base + ["init", "-q"], check=True, timeout=10)
    subprocess.run(git_base + ["config", "user.email", "sandbox@bridleos.local"], check=True, timeout=5)
    subprocess.run(git_base + ["config", "user.name", "BridleOS Sandbox"], check=True, timeout=5)
    subprocess.run(git_base + ["add", "-A"], check=True, timeout=10)
    subprocess.run(git_base + ["commit", "-q", "--allow-empty", "-m", "base"], check=True, timeout=10)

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
    run_id = args.get("run_id")
    objective = args.get("objective")
    timeout_secs = int(args.get("timeout_secs", 60))
    max_bytes = int(args.get("max_output_bytes", 65536))

    with LOCK:
        if run_id and run_id in CANCELLED_RUNS:
            return {
                "exit_code": -9,
                "stdout": "",
                "stderr": "cancelled before spawn",
                "timed_out": False,
                "cancelled": True,
                "truncated": False,
            }

    bwrap_argv = bwrap_cmd_for(ws, cmd, objective=objective)
    # Connect once, before entering the namespace. Only this private duplex
    # descriptor survives as fd 0; no listener or host path is mounted.
    bridge = None
    try:
        if 'mcp_endpoint' in args:
            endpoint = args['mcp_endpoint']
            parent, filename = os.path.split(endpoint)
            nonce = args['mcp_nonce']
            if (not run_id or not os.path.isabs(endpoint) or filename != 'mcp'
                    or not os.path.basename(parent).startswith('bridle-mcp-')
                    or os.path.realpath(endpoint) != endpoint
                    or len(nonce) != 32 or any(c not in '0123456789abcdef' for c in nonce)):
                raise ValueError('invalid private bridge endpoint')
            bridge = socket.socket(socket.AF_UNIX)
            bridge.connect(endpoint)
            bridge.sendall(nonce.encode('ascii'))
        proc = subprocess.Popen(
            bwrap_argv,
            stdin=bridge.fileno() if bridge else subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            start_new_session=True,
        )
    finally:
        if bridge:
            bridge.close()

    with LOCK:
        if run_id:
            if run_id in CANCELLED_RUNS:
                try:
                    os.killpg(proc.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                out_b, err_b = proc.communicate()
                return {
                    "exit_code": proc.returncode,
                    "stdout": out_b[:max_bytes].decode("utf-8", errors="replace"),
                    "stderr": err_b[:max_bytes].decode("utf-8", errors="replace"),
                    "timed_out": False,
                    "cancelled": True,
                    "truncated": False,
                }
            ACTIVE_EXECS[run_id] = proc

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
        with LOCK:
            if run_id:
                ACTIVE_EXECS.pop(run_id, None)
                cancelled = run_id in CANCELLED_RUNS
            else:
                cancelled = False

    truncated = len(out_b) > max_bytes or len(err_b) > max_bytes
    return {
        "exit_code": proc.returncode,
        "stdout": out_b[:max_bytes].decode("utf-8", errors="replace"),
        "stderr": err_b[:max_bytes].decode("utf-8", errors="replace"),
        "timed_out": timed_out,
        "cancelled": cancelled,
        "truncated": truncated,
    }


def cmd_cancel(args):
    run_id = args["run_id"]
    with LOCK:
        CANCELLED_RUNS.add(run_id)
        proc = ACTIVE_EXECS.get(run_id)
    if proc is not None:
        try:
            os.killpg(proc.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        return {"cancelled": True}
    return {"cancelled": True}


def cmd_diff(args):
    ws = require_prepared(args["workspace"])
    git_dir = os.path.join(os.path.dirname(ws), "base.git")
    git_safe = [
        "git",
        f"--git-dir={git_dir}",
        f"--work-tree={ws}",
        "-c", "core.fsmonitor=false",
        "-c", "core.hooksPath=/dev/null",
        "-c", "core.quotepath=false",
    ]
    # Mark untracked new files with intent-to-add so `git diff` includes them!
    subprocess.run(git_safe + ["add", "-N", "."], capture_output=True, timeout=10)
    st = subprocess.run(
        git_safe + ["status", "--porcelain"],
        capture_output=True,
        text=True,
        timeout=10,
        check=True,
    )
    changed = []
    for line in st.stdout.splitlines():
        if len(line) > 3:
            changed.append(line[3:].strip())

    diff = subprocess.run(
        git_safe + ["diff", "--no-ext-diff", "--no-textconv", "HEAD"],
        capture_output=True,
        timeout=10,
        check=True,
    )
    diff_text = diff.stdout.decode("utf-8", errors="replace")
    max_diff = 65536
    truncated = len(diff_text) > max_diff
    return {
        "changed_files": changed,
        "diff": diff_text[:max_diff],
        "truncated": truncated,
    }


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
        if cmd == "sandbox.cancel":
            return cmd_cancel(args)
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
