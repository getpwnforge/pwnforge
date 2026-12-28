"""The stand-in backend and the clients of nginx-check.sh.

backend: answers every request with the address headers it was sent.
idle: stays up, for `docker exec`.
crowd TARGET OTHER CLIENT...: as a trusted proxy, starts 150 requests for these
    clients in turn, none of which it finishes, then sends one for OTHER.
    Prints how many of the 150 were refused, and OTHER's status.
seen HOST[:PORT] [HEADER...]: sends one request with these headers and prints
    what the backend received, "X-Real-IP values | X-Forwarded-For values".
"""

import http.server
import json
import os
import select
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


def crowd(target, other, *clients):
    held = []
    for number in range(150):
        client = clients[number % len(clients)]
        connection = connect(target)
        connection.sendall(
            "POST /api/v1/x HTTP/1.1\r\nHost: check\r\nContent-Length: 1000\r\n"
            f"X-Forwarded-For: {client}\r\n\r\nunfinished".encode()
        )
        held.append(connection)
    # A refusal is immediate; the others wait for a body that will not come.
    statuses = []
    while ready := select.select(held, [], [], 1)[0]:
        for connection in ready:
            statuses.append(connection.recv(4096).split(b" ")[1].decode())
            held.remove(connection)
    refused = ", ".join(f"{statuses.count(s)} got {s}" for s in sorted(set(statuses)))
    with connect(target) as connection:
        connection.sendall(
            "GET /api/v1/x HTTP/1.1\r\nHost: check\r\nConnection: close\r\n"
            f"X-Forwarded-For: {other}\r\n\r\n".encode()
        )
        status = connection.recv(4096).split(b" ")[1].decode()
    for connection in held:
        connection.close()
    return f"{refused or 'none refused'}, the other client {status}"


if __name__ == "__main__":
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(0))
    command, *arguments = sys.argv[1:]
    if command == "backend":
        http.server.ThreadingHTTPServer(("", 3000), Backend).serve_forever()
    elif command == "idle":
        signal.pause()
    elif command == "seen":
        print(seen(*arguments))
    elif command == "crowd":
        print(crowd(*arguments))
    else:
        sys.exit(__doc__)
