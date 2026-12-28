"""The stand-in backend and the clients of nginx-check.sh.

backend: answers every request with the address headers it was sent.
idle: stays up, for `docker exec`.
seen HOST[:PORT] [HEADER...]: sends one request with these headers and prints
    what the backend received, "X-Real-IP values | X-Forwarded-For values".
"""

import http.server
import json
import os
import signal
import socket
import sys


class Backend(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def do_GET(self):
        body = json.dumps(
            [self.headers.get_all(name) or [] for name in ("x-real-ip", "x-forwarded-for")]
        ).encode()
        self.send_response(200)
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *args):
        pass


def connect(target):
    host, _, port = target.partition(":")
    return socket.create_connection((host, int(port or 8080)), timeout=10)


def seen(target, *headers):
    path = os.environ.get("SEEN_PATH", "/api/v1/x")
    lines = [f"GET {path} HTTP/1.1", "Host: check", "Connection: close", *headers, "", ""]
    with connect(target) as connection:
        connection.sendall("\r\n".join(lines).encode())
        answer = b""
        while chunk := connection.recv(4096):
            answer += chunk
    head, _, body = answer.partition(b"\r\n\r\n")
    if not head.startswith(b"HTTP/1.1 200 "):
        return head.split(b"\r\n")[0].decode()
    return " | ".join(" ".join(values) for values in json.loads(body))


if __name__ == "__main__":
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(0))
    command, *arguments = sys.argv[1:]
    if command == "backend":
        http.server.ThreadingHTTPServer(("", 3000), Backend).serve_forever()
    elif command == "idle":
        signal.pause()
    elif command == "seen":
        print(seen(*arguments))
    else:
        sys.exit(__doc__)
