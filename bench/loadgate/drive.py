#!/usr/bin/env python3
"""Drive bench/loadgate's server and fail when its memory does not stay put.

    drive.py <server-binary> [--seconds 20] [--connections 8]
             [--ceiling-mib 96] [--growth-mib 16]

Kept-alive connections ask for the listing and the file (copied, and by
`sendfile`) in turn and check every answer. RSS is read a third of the way in
and at the end: the gate fails when the end is over the ceiling, or more than
the tolerance above the first reading. A leak per request shows as growth; one
large enough shows as both. Python's standard library only.
"""

import argparse
import http.client
import os
import subprocess
import sys
import tempfile
import threading
import time

FILE_BYTES = 3 * (1 << 20) + 12345
PATHS = ["/list", "/file", "/list", "/sendfile"]


def rss_mib(pid):
    out = subprocess.run(["ps", "-o", "rss=", "-p", str(pid)],
                         capture_output=True, text=True).stdout.strip()
    return int(out) / 1024 if out else 0.0


class Worker(threading.Thread):
    def __init__(self, port, deadline, expected):
        super().__init__()
        self.port, self.deadline, self.expected = port, deadline, expected
        self.requests = 0
        self.error = None

    def run(self):
        try:
            conn = http.client.HTTPConnection("127.0.0.1", self.port, timeout=30)
            turn = 0
            while time.time() < self.deadline:
                path = PATHS[turn % len(PATHS)]
                turn += 1
                conn.request("GET", path)
                answer = conn.getresponse()
                body = answer.read()
                if answer.status != 200:
                    raise RuntimeError("{}: status {}".format(path, answer.status))
                if path == "/list":
                    if not (body.startswith(b'{"files":[') and body.endswith(b"]}")):
                        raise RuntimeError("/list: not the listing ({} bytes)".format(len(body)))
                elif body != self.expected:
                    raise RuntimeError("{}: {} bytes, not the file".format(path, len(body)))
                self.requests += 1
            conn.close()
        except Exception as why:  # reported by the main thread
            self.error = why


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server")
    parser.add_argument("--seconds", type=float, default=20)
    parser.add_argument("--connections", type=int, default=8)
    parser.add_argument("--ceiling-mib", type=float, default=96)
    parser.add_argument("--growth-mib", type=float, default=16)
    args = parser.parse_args()

    work = tempfile.mkdtemp(prefix="shiba-loadgate-")
    path = os.path.join(work, "file.bin")
    expected = os.urandom(FILE_BYTES)
    with open(path, "wb") as handle:
        handle.write(expected)
    server = subprocess.Popen([args.server, path], stdout=subprocess.PIPE, text=True)
    try:
        line = server.stdout.readline().split()
        if len(line) != 2 or line[0] != "port":
            raise SystemExit("loadgate: the server did not print its port: {!r}".format(line))
        port = int(line[1])
        start = time.time()
        workers = [Worker(port, start + args.seconds, expected) for _ in range(args.connections)]
        for worker in workers:
            worker.start()
        time.sleep(args.seconds / 3)
        early = rss_mib(server.pid)
        for worker in workers:
            worker.join()
        late = rss_mib(server.pid)
        if server.poll() is not None:
            raise SystemExit("loadgate: the server exited with {}".format(server.returncode))
    finally:
        server.terminate()
        try:
            server.wait(timeout=10)
        except subprocess.TimeoutExpired:
            server.kill()
        os.remove(path)
        os.rmdir(work)
    for worker in workers:
        if worker.error is not None:
            raise SystemExit("loadgate: a request failed: {}".format(worker.error))
    total = sum(worker.requests for worker in workers)
    print("loadgate: {} requests in {:.0f} s on {} connections; RSS {:.1f} MiB at {:.0f} s, "
          "{:.1f} MiB at the end".format(total, args.seconds, args.connections, early,
                                         args.seconds / 3, late))
    failed = False
    if total < args.connections * 4:
        print("loadgate: too few requests to say anything", file=sys.stderr)
        failed = True
    if late > args.ceiling_mib:
        print("loadgate: RSS {:.1f} MiB is over the ceiling of {:.0f} MiB".format(
            late, args.ceiling_mib), file=sys.stderr)
        failed = True
    if late - early > args.growth_mib:
        print("loadgate: RSS grew {:.1f} MiB between the readings; {:.0f} MiB is allowed".format(
            late - early, args.growth_mib), file=sys.stderr)
        failed = True
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
