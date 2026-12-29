#!/usr/bin/env python3
"""Stands between Picha and a real Immich server, and lets only a few uploads through.

    dev/upload-guard.py https://photos.example.com --limit 20

Then give Picha the address http://localhost:2285 with the server's own API key. What Picha reads is passed on, uploads
are passed on until the limit, and everything else is refused. Stopping it with Ctrl+C looks to Picha as if the server
went offline.

Uploaded files are listed in ~/.local/state/picha-dev/guard-uploads.tsv, to find them in Immich afterwards. They count
towards the limit until that file is deleted. The log beside it has no addresses, keys or file names.
"""

import argparse
import http.client
import json
import re
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import urlsplit

READS = {
    ("GET", "/api/users/me"),
    ("POST", "/api/assets/bulk-upload-check"),
    ("POST", "/api/search/metadata"),
}
UPLOAD = ("POST", "/api/assets")
# These are about one connection, not the request.
OWN_HEADERS = {"connection", "keep-alive", "transfer-encoding", "host", "content-length", "te", "trailer", "upgrade"}
CHUNK = 256 * 1024
STATE = Path.home() / ".local/state/picha-dev"
UPLOADS = STATE / "guard-uploads.tsv"
LOG = STATE / "guard.log"


class ClientGone(Exception):
    """Picha closed the connection, as it does for a pause."""


class Allowance:
    """How many more files and bytes may be uploaded."""

    def __init__(self, files, size):
        self.lock = threading.Lock()
        self.files, self.size = files, size
        if UPLOADS.exists():
            for line in UPLOADS.read_text().splitlines():
                self.files -= 1
                self.size -= int(line.split("\t")[1])

    def take(self, size):
        with self.lock:
            if self.files < 1 or self.size < size:
                return False
            self.files -= 1
            self.size -= size
            return True

    def give_back(self, size):
        with self.lock:
            self.files += 1
            self.size += size

    def record(self, asset, size, checksum, name):
        with self.lock, UPLOADS.open("a") as file:
            file.write(f"{asset}\t{size}\t{checksum}\t{name}\n")


class Guard(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    server_version = "picha-upload-guard"

    def do_GET(self):
        self.handle_request()

    do_POST = do_PUT = do_PATCH = do_DELETE = do_HEAD = do_OPTIONS = do_GET

    def handle_request(self):
        self.started = time.monotonic()
        wanted = (self.command, self.path)
        length = self.headers.get("Content-Length", "0")
        if "Transfer-Encoding" in self.headers or not length.isdecimal():
            self.close_connection = True
            return self.refuse(411, "the guard needs to know the length")
        self.left = int(length)
        try:
            if wanted in READS:
                self.forward()
            elif wanted == UPLOAD:
                self.upload()
            else:
                self.drain()
                self.refuse(403, "the guard only passes on what Picha needs")
        except ClientGone:
            self.close_connection = True
            self.note("stopped by Picha")

    def upload(self):
        size = self.left
        if not self.server.allowance.take(size):
            self.drain()
            return self.refuse(400, "the limit of the upload guard is reached")
        self.head = b""
        try:
            status, body = self.forward()
        except BaseException:
            # The server drops a file that didn't arrive in full.
            self.server.allowance.give_back(size)
            raise
        try:
            reply = json.loads(body)
        except ValueError:
            reply = {}
        if status is not None and reply.get("status") != "created":
            return self.server.allowance.give_back(size)
        if status is None and self.left:
            return self.server.allowance.give_back(size)
        # Without an answer, the server may still have kept the file.
        name = re.search(rb'filename="([^"\r\n]*)"', self.head)
        name = name[1].decode(errors="replace") if name else "?"
        asset = reply.get("id", "no answer")
        self.server.allowance.record(asset, size, self.headers.get("x-immich-checksum", "?"), name)

    def forward(self):
        """Passes the request on, and returns the status and body of the reply. The status is None without one."""
        total = self.left
        target = self.server.target
        kind = http.client.HTTPSConnection if target.scheme == "https" else http.client.HTTPConnection
        server = kind(target.hostname, target.port, timeout=600)
        try:
            try:
                server.putrequest(self.command, target.path.rstrip("/") + self.path, skip_accept_encoding=True)
                for name, value in self.headers.items():
                    if name.lower() not in OWN_HEADERS:
                        server.putheader(name, value)
                if total or self.command != "GET":
                    server.putheader("Content-Length", str(total))
                server.endheaders()
                try:
                    while chunk := self.read_chunk():
                        server.send(chunk)
                except (BrokenPipeError, ConnectionResetError):
                    # The server can answer before it has the whole file, if it knows it already.
                    pass
                reply = server.getresponse()
                body = reply.read()
            except (OSError, http.client.HTTPException) as error:
                self.close_connection = True
                self.note(f"no answer from the server: {type(error).__name__}")
                return None, b""
            self.drain()
            self.send_response_only(reply.status, reply.reason)
            for name, value in reply.getheaders():
                if name.lower() not in OWN_HEADERS:
                    self.send_header(name, value)
            self.finish_reply(body)
            self.note(f"{reply.status}, {total} bytes sent, {len(body)} received")
            return reply.status, body
        finally:
            server.close()

    def read_chunk(self):
        if not self.left:
            return b""
        try:
            # Passes on what has arrived, so that Picha's progress stays close to the truth.
            chunk = self.rfile.read1(min(CHUNK, self.left))
        except OSError as error:
            raise ClientGone from error
        if not chunk:
            raise ClientGone
        self.left -= len(chunk)
        if len(getattr(self, "head", b"")) < 4096:
            self.head = getattr(self, "head", b"") + chunk[:4096]
        return chunk

    def drain(self):
        while self.read_chunk():
            pass

    def refuse(self, status, message):
        self.send_response_only(status)
        self.send_header("Content-Type", "application/json")
        self.finish_reply(json.dumps({"message": message}).encode())
        self.note(f"{status}, refused: {message}")

    def finish_reply(self, body):
        self.send_header("Content-Length", str(len(body)))
        try:
            self.end_headers()
            if self.command != "HEAD":
                self.wfile.write(body)
        except OSError:
            self.close_connection = True

    def note(self, result):
        path = self.path if (self.command, self.path) in READS | {UPLOAD} else "something else"
        took = time.monotonic() - self.started
        line = f"{time.strftime('%Y-%m-%dT%H:%M:%S')} {self.command} {path}: {result}, {took:.2f} s"
        with self.server.log_lock, LOG.open("a") as file:
            print(line, flush=True)
            file.write(line + "\n")

    def log_message(self, *_):
        pass


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("server", help="address of the Immich server, as in a browser")
    parser.add_argument("--limit", type=int, default=20, help="how many files may be uploaded (default: 20)")
    parser.add_argument("--max-gb", type=float, default=5, help="how many GB they may have in all (default: 5)")
    parser.add_argument("--port", type=int, default=2285)
    args = parser.parse_args()
    target = urlsplit(args.server)
    if target.scheme not in ("http", "https") or not target.hostname:
        parser.error("the address must start with http:// or https://")

    STATE.mkdir(parents=True, exist_ok=True)
    guard = ThreadingHTTPServer(("127.0.0.1", args.port), Guard)
    guard.daemon_threads = True
    guard.target = target
    guard.log_lock = threading.Lock()
    guard.allowance = Allowance(args.limit, int(args.max_gb * 1e9))
    print(f"Give Picha the address http://localhost:{args.port}. {max(guard.allowance.files, 0)} uploads left.")
    try:
        guard.serve_forever()
    except KeyboardInterrupt:
        print(f"\nStopped. What was uploaded is listed in {UPLOADS}")


if __name__ == "__main__":
    main()
