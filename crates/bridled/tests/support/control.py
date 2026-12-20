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
    raise AssertionError(tokens)


try:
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
