"""The stand-in backend and the clients of nginx-check.sh.

backend: answers every request with the address headers it was sent. A POST is
    answered with how much of its body came and with its X-Filename, as soon as
    the first bytes are there when `X-Answer: early` asks for it.
idle: stays up, for `docker exec`.
crowd TARGET OTHER CLIENT...: as a trusted proxy, starts CROWD_SIZE requests (150) for these
    clients in turn, none of which it finishes, then sends one for OTHER.
    Prints how many of them were refused, and OTHER's status.
post TARGET PATH SIZE [HEADER...]: sends a body of that many bytes and prints
    the status, how many came through, and the length of X-Filename.
early TARGET PATH SIZE [HEADER...]: the same, but sends half the body and waits
    for the answer before the rest. Prints "answered" or "nothing".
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

    def do_POST(self):
        left = int(self.headers["content-length"])
        early = self.headers["x-answer"] == "early"
        read = 0
        while left and (chunk := self.rfile.read1(min(left, 65536))):
            read += len(chunk)
            left -= len(chunk)
            if early:
                break
        name = self.headers["x-filename"] or ""
        body = json.dumps([read, len(name)]).encode()
        self.send_response(200)
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
        while left and (chunk := self.rfile.read1(min(left, 65536))):
            left -= len(chunk)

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


def start(connection, path, size, headers):
    lines = [
        f"POST {path} HTTP/1.1",
        "Host: check",
        "Connection: close",
        f"Content-Length: {size}",
        *headers,
        "",
        "",
    ]
    connection.sendall("\r\n".join(lines).encode())


def post(target, path, size, *headers):
    with connect(target) as connection:
        start(connection, path, size, headers)
        try:
            for _ in range(0, int(size), 65536):
                connection.sendall(bytes(65536))
        except (BrokenPipeError, ConnectionResetError):
            pass  # Refused before the end: the answer says why.
        answer = b""
        try:
            while chunk := connection.recv(4096):
                answer += chunk
        except ConnectionResetError:
            pass
    head, _, body = answer.partition(b"\r\n\r\n")
    status = head.split(b" ")[1].decode()
    return " ".join([status, *map(str, json.loads(body))]) if status == "200" else status


def early(target, path, size, *headers):
    with connect(target) as connection:
        start(connection, path, size, ["X-Answer: early", *headers])
        connection.sendall(bytes(int(size) // 2))
        connection.settimeout(3)
        try:
            return "answered" if connection.recv(4096) else "nothing"
        except TimeoutError:
            return "nothing"


def crowd(target, other, *clients):
    path = os.environ.get("CROWD_PATH", "/api/v1/x")
    size = int(os.environ.get("CROWD_SIZE", "150"))
    held = []
    for number in range(size):
        client = clients[number % len(clients)]
        connection = connect(target)
        connection.sendall(
            f"POST {path} HTTP/1.1\r\nHost: check\r\nContent-Length: 1000\r\n"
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
    elif command == "post":
        print(post(*arguments))
    elif command == "early":
        print(early(*arguments))
    elif command == "crowd":
        print(crowd(*arguments))
    else:
        sys.exit(__doc__)
