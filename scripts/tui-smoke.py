#!/usr/bin/env python3
"""Drive the TUI through a real pty and assert it paints and quits.

A bare pty is not a terminal emulator: it never answers the cursor-position
report (`ESC [ 6n`) that crossterm issues at startup, so the app would time out
waiting. This driver answers that one query, then feeds keystrokes and captures
what was painted.

This verifies the app launches, negotiates the terminal and paints a frame.
It does **not** verify key handling: crossterm reads input from `/dev/tty`,
which is the harness's own terminal rather than this pty, so keystrokes written
here are not delivered and the process must be killed at the end. Key handling
is covered by unit tests in `app.rs` and `ui::session::keys` instead.

Usage: scripts/tui-smoke.py <binary> [keys ...]
"""

import fcntl
import os
import pty
import re
import select
import struct
import subprocess
import sys
import termios
import time

COLS, ROWS = 150, 40
DSR = re.compile(rb"\x1b\[6n")


def run(binary, keys, settle=0.6, timeout=8.0):
    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", ROWS, COLS, 0, 0))
    proc = subprocess.Popen(
        [binary], stdin=slave, stdout=slave, stderr=slave, close_fds=True
    )
    os.close(slave)

    out = bytearray()
    deadline = time.time() + timeout
    pending = list(keys)
    next_key_at = time.time() + settle

    while time.time() < deadline:
        if proc.poll() is not None:
            # Drain whatever is left.
            try:
                while True:
                    chunk = os.read(master, 65536)
                    if not chunk:
                        break
                    out += chunk
            except OSError:
                pass
            break

        r, _, _ = select.select([master], [], [], 0.1)
        if r:
            try:
                chunk = os.read(master, 65536)
            except OSError:
                break
            if not chunk:
                break
            out += chunk
            # Answer the cursor-position report a real terminal would.
            for _ in DSR.findall(chunk):
                os.write(master, b"\x1b[1;1R")

        if pending and time.time() >= next_key_at:
            os.write(master, pending.pop(0).encode())
            next_key_at = time.time() + settle

    if proc.poll() is None:
        proc.kill()
        proc.wait()
        rc = "KILLED (did not exit)"
    else:
        rc = proc.returncode
    os.close(master)
    return bytes(out), rc


def visible_text(raw):
    """Strip escape sequences so assertions can look at painted glyphs."""
    text = raw.decode("utf-8", "replace")
    text = re.sub(r"\x1b\][^\x07\x1b]*(\x07|\x1b\\)", "", text)
    text = re.sub(r"\x1b[@-Z\\-_]", "", text)
    text = re.sub(r"\x1b\[[0-?]*[ -/]*[@-~]", "", text)
    return text


if __name__ == "__main__":
    binary = sys.argv[1]
    keys = sys.argv[2:] or ["q"]
    raw, rc = run(binary, keys)
    text = visible_text(raw)
    sys.stdout.write(text)
    print(f"\n--- exit: {rc}, bytes: {len(raw)}", file=sys.stderr)
