import json
import os
import shutil
import sys


def detect_backend():
    has_cactus = False
    try:
        import cactus  # noqa: F401
        has_cactus = True
    except ImportError:
        pass
    return {
        "cactus_installed": has_cactus,
        "pw_record": shutil.which("pw-record") is not None,
        "arecord": shutil.which("arecord") is not None,
    }


def transcribe_file(audio_path: str, language: str = "en", mock: bool = False):
    if mock:
        return {
            "text": f"[mock whistle transcript for {os.path.basename(audio_path)}]",
            "language": language,
            "backend": "mock",
        }
    if not os.path.exists(audio_path):
        raise FileNotFoundError(f"audio file not found: {audio_path}")

    try:
        import cactus  # type: ignore
    except ImportError as exc:
        raise RuntimeError(
            "cactus-compute is not installed. Install it locally with `pip install cactus-compute` "
            "to enable offline Cactus Whistle transcription."
        ) from exc

    with cactus.Cactus() as agent:
        result = agent.transcribe(audio=audio_path, language=language)
        return {
            "text": result.get("text", ""),
            "language": language,
            "backend": "cactus-whistle",
        }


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
        if cmd == "voice.status":
            return detect_backend()
        if cmd == "voice.transcribe":
            audio = args.get("file")
            if not audio:
                raise ValueError("voice.transcribe requires 'file' in args")
            return transcribe_file(
                audio,
                language=args.get("language", "en"),
                mock=bool(args.get("mock", False)),
            )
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
