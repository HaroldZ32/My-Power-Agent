"""V27 ACP subprocess. Only carry AGY's own MCP discovery messages.

The parent owns the disposable channel. Neither its launch environment nor
its credential path is passed to this process or to the ACP host.
"""
import json
import socket
import sys


def main(path):
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as conn:
        conn.connect(path)
        with conn.makefile("rb") as replies:
            for line in sys.stdin.buffer:
                conn.sendall(line)
                if "id" in json.loads(line):
                    reply = replies.readline()
                    if not reply:
                        return 1
                    sys.stdout.buffer.write(reply)
                    sys.stdout.buffer.flush()
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1]))
