"""Confirm the visible diff through the real terminal, not an RPC shortcut."""
import fcntl
import os
import pty
import select
import struct
import subprocess
import sys
import termios
import time

master, slave = pty.openpty()
fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack('HHHH', 40, 154, 0, 0))
tui = subprocess.Popen([os.environ['TUI'], '--socket', os.environ['SOCKET'],
                        '--project', os.environ['PROJECT']], stdin=slave, stdout=slave, stderr=slave)


def wait(*tokens):
    data = b''
    deadline = time.monotonic() + 6
    while time.monotonic() < deadline:
        if select.select([master], [], [], .1)[0]:
            data += os.read(master, 65536)
            if all(token in data for token in tokens):
                return
    raise AssertionError([token for token in tokens if token not in data])


try:
    phase = sys.argv[1]
    if phase == 'remove':
        wait(os.environ['SESSION'].encode(), b'Ctrl-G', b'Ping')
        os.write(master, b'/remove-shortcut\r')
        wait(b'reconsider')
        os.write(master, b'\x03')
        assert tui.wait(timeout=5) == 0
        sys.exit(0)
    if phase == 'shortcut':
        wait(os.environ['SESSION'].encode(), b'Ctrl-G', b'Ping')
        os.write(master, b'\x07')
        wait(b'Palette', b'api.health')
        os.write(master, b'\r')
        wait(b'healthy')
        os.write(master, b'\x03')
        assert tui.wait(timeout=5) == 0
        sys.exit(0)
    if phase in ('decline', 'api-deny', 'api-apply'):
        api = phase.startswith('api-')
        wait(os.environ['SESSION'].encode(), b'Suggestion', b'/reflect', b'checks' if api else b'previews', b'sessions')
        os.write(master, b'/reflect\r')
        wait(b'/apply', b'/deny', b'Ping' if api else b'Stage', b'api.health' if api else b'song.preview', b'permissions')
        os.write(master, b'/apply\r' if phase == 'api-apply' else b'/deny\r')
        wait(b'Chat', b'/remove-shortcut' if phase == 'api-apply' else b'changed')
        os.write(master, b'\x03')
        assert tui.wait(timeout=5) == 0
        sys.exit(0)
    wait(b'Chat')
    if sys.argv[1] == 'chat':
        os.write(master, b'Hello world\r')
        wait(b'Offline')
        os.write(master, b'\x03')
        assert tui.wait(timeout=5) == 0
        sys.exit(0)
    request = b'Put a Stage preview button here so I can do that at rehearsal\r'
    undo = sys.argv[1] == 'undo'
    os.write(master, b'/undo\r' if undo else request)
    wait(b'/apply', b'songbook.editor', b'Stage', b'dark', b'Remove' if undo else b'Add')
    os.write(master, b'/apply\r')
    wait(b'Restored' if undo else b'Installed')
    if not undo:
        os.write(master, request)
        wait(b'unchanged')
    os.write(master, b'\x03')
    assert tui.wait(timeout=5) == 0
finally:
    if tui.poll() is None:
        tui.kill()
        tui.wait()
    os.close(master)
    os.close(slave)
