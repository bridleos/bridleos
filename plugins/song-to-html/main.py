import html
import json
import os
import re
import stat
import sys

MAX_SONG_BYTES = 1024 * 1024
CHORD_RE = re.compile(r"\[([A-G][#b]?[^\]]*)\]")
SECTION_RE = re.compile(r"^\[(Verse|Chorus|Bridge|Intro|Outro|Pre-Chorus|Solo|Coda|Interlude|Tag)[^\]]*\]$", re.I)


def read_safe_song_file(raw_path: str) -> tuple[str, str]:
    project_root = os.environ.get("BRIDLE_PROJECT_ROOT")
    if not project_root:
        raise ValueError("BRIDLE_PROJECT_ROOT is not set; refusing file read")
    real_root = os.path.realpath(project_root)
    candidate = raw_path if os.path.isabs(raw_path) else os.path.join(real_root, raw_path)
    real_target = os.path.realpath(candidate)
    if real_target != real_root and not real_target.startswith(real_root + os.sep):
        raise ValueError("song file path escapes project root")
    st = os.stat(real_target)
    if not stat.S_ISREG(st.st_mode):
        raise ValueError("song file must be a regular file")
    if st.st_size > MAX_SONG_BYTES:
        raise ValueError(f"song file exceeds {MAX_SONG_BYTES} byte limit")
    with open(real_target, "r", encoding="utf-8") as f:
        return real_target, f.read()


def render_song_html(text: str, title: str = "Untitled Song", theme: str = "light") -> str:
    bg = "#121216" if theme == "dark" else "#fafaf8"
    fg = "#eaeaf0" if theme == "dark" else "#1f2328"
    chord_fg = "#7cc7ff" if theme == "dark" else "#0969da"

    body_lines = []
    for raw_line in text.splitlines():
        line = raw_line.rstrip()
        if not line:
            body_lines.append("<div class=\"spacer\"></div>")
            continue
        if SECTION_RE.match(line.strip()):
            section = html.escape(line.strip().strip("[]"))
            body_lines.append(f"<h2>{section}</h2>")
            continue

        escaped = html.escape(line)
        rendered = CHORD_RE.sub(r'<span class="chord">\1</span>', escaped)
        body_lines.append(f"<p class=\"line\">{rendered}</p>")

    content = "\n    ".join(body_lines)
    safe_title = html.escape(title)
    return f"""<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <title>{safe_title}</title>
  <style>
    body {{ font-family: system-ui, sans-serif; background: {bg}; color: {fg}; max-width: 720px; margin: 2rem auto; line-height: 1.7; }}
    h1 {{ margin-bottom: 1.2rem; }}
    h2 {{ margin-top: 1.5rem; font-size: 0.95rem; text-transform: uppercase; letter-spacing: 0.08em; opacity: 0.7; }}
    .line {{ margin: 0.2rem 0; font-family: ui-monospace, monospace; }}
    .chord {{ color: {chord_fg}; font-weight: 700; margin-right: 0.15rem; }}
    .spacer {{ height: 0.8rem; }}
  </style>
</head>
<body>
  <article>
    <h1>{safe_title}</h1>
    {content}
  </article>
</body>
</html>
"""


def library():
    # No caller-selected paths. Pin the directory and each file before reading.
    flags = os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK
    directory = os.open(os.path.join(os.environ["BRIDLE_PROJECT_ROOT"], "charts"),
                        flags | os.O_DIRECTORY)
    charts = {}
    remaining = 256 * 1024
    try:
        with os.scandir(directory) as entries:
            for entry in entries:
                name = entry.name
                if (not name.endswith(".txt") or name.startswith(".") or
                        not name.isprintable() or not entry.is_file(follow_symlinks=False)):
                    continue
                if len(charts) >= 128:
                    raise ValueError("too many charts")
                fd = os.open(name, flags, dir_fd=directory)
                with os.fdopen(fd, "rb") as source:
                    meta = os.fstat(fd)
                    if not stat.S_ISREG(meta.st_mode) or meta.st_nlink != 1 or meta.st_size > 65536:
                        continue
                    data = source.read(65537)
                    if len(data) > 65536:
                        continue
                    try:
                        text = data.decode("utf-8")
                    except UnicodeDecodeError:
                        continue
                    if len(data) > remaining:
                        raise ValueError("chart library size limit exceeded")
                    remaining -= len(data)
                    charts[name] = text
    finally:
        os.close(directory)
    return charts


def handle(req: dict):
    method = req.get("method")
    params = req.get("params") or {}

    if method == "plugin.init":
        return {"ok": True}
    if method == "plugin.ping":
        return "pong"
    if method == "command.run":
        cmd = params.get("command")
        args = params.get("args") or {}
        if cmd == "song.library":
            return library()
        if cmd == "song.render":
            theme = args.get("theme", "light")
            if "file" in args:
                real_path, text = read_safe_song_file(args["file"])
                title = args.get("title") or os.path.splitext(os.path.basename(real_path))[0]
            elif "text" in args:
                text = args["text"]
                title = args.get("title", "Untitled Song")
            else:
                raise ValueError("song.render requires 'file' or 'text' in args")
            return {
                "title": title,
                "theme": theme,
                "html": render_song_html(text, title=title, theme=theme),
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
