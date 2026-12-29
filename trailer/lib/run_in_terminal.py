"""Runs a command in a new pseudo-terminal, connected to our own input and output.

Usage: run_in_terminal.py COLUMNS ROWS CELL_WIDTH CELL_HEIGHT COMMAND [ARGUMENTS...]
"""

import fcntl
import os
import pty
import select
import struct
import sys
import termios


def main():
    columns, rows, cell_width, cell_height = map(int, sys.argv[1:5])
    size = struct.pack("HHHH", rows, columns, columns * cell_width, rows * cell_height)
    # The child waits until the terminal has its size
    ready, start = os.pipe()
    pid, terminal = pty.fork()
    if pid == 0:
        os.read(ready, 1)
        os.execvp(sys.argv[5], sys.argv[5:])
    fcntl.ioctl(terminal, termios.TIOCSWINSZ, size)
    os.write(start, b".")
    inputs = [terminal, 0]
    while True:
        readable, _, _ = select.select(inputs, [], [])
        if terminal in readable:
            try:
                data = os.read(terminal, 65536)
            except OSError:
                break
            if not data:
                break
            os.write(1, data)
        if 0 in readable:
            data = os.read(0, 65536)
            if not data:
                break
            os.write(terminal, data)
    os.close(terminal)
    os.waitpid(pid, 0)


main()
