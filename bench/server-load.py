#!/usr/bin/env python3
"""Load-test the reference PaferaFileServer and the shiba port.

Both serve one generated tree, one after the other: a listing of a
2,000-file folder, a 1 GiB download and a name search over the whole tree.
Prints a markdown table of throughput, p99 and peak RSS. Needs `oha`.

    bench/server-load.py --ref <binary> --new <binary> [--seconds 10] [--settle 15]
"""

import argparse
import json
import os
import re
import shutil
import socket
import subprocess
import tempfile
import threading
import time
import urllib.request

PASSWORD = "w"
GIB = 1 << 30


def make_tree(root):
    """2,000 files to list, 4,000 more to search through, and 1 GiB."""
    listing = os.path.join(root, "list")
    os.makedirs(listing)
    for index in range(2000):
        with open(os.path.join(listing, "file{:04}.txt".format(index)), "w") as handle:
            handle.write("line {}\n".format(index))
    for folder in range(20):
        path = os.path.join(root, "deep", "d{:02}".format(folder))
        os.makedirs(path)
        for index in range(200):
            name = "needle{:03}.md" if index % 40 == 0 else "note{:03}.md"
            with open(os.path.join(path, name.format(index)), "w") as handle:
                handle.write("note {} of folder {}\n".format(index, folder))
    block = os.urandom(1 << 20)
    with open(os.path.join(root, "big.bin"), "wb") as handle:
        for _ in range(GIB >> 20):
            handle.write(block)


def free_port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


class Server:
    def __init__(self, binary, root):
        self.binary = binary
        self.port = free_port()
        self.config = tempfile.mkdtemp(prefix="pfs-load-")
        settings = {"serverroot": root, "port": self.port, "writepassword": PASSWORD}
        with open(os.path.join(self.config, "paferafileserver.cfg"), "w") as handle:
            json.dump(settings, handle)
        self.base = "http://127.0.0.1:{}".format(self.port)
        self.peak = 0
        self.sampling = False

    def start(self):
        env = dict(os.environ, PAFERA_TLS_ENABLED="0")
        self.log = open(os.path.join(self.config, "server.log"), "wb")
        self.process = subprocess.Popen(
            [self.binary, "config=" + self.config, "port={}".format(self.port),
             "noopen", "disablemdns"],
            stdout=self.log, stderr=subprocess.STDOUT, env=env)
        deadline = time.time() + 20
        while time.time() < deadline:
            try:
                with urllib.request.urlopen(self.base + "/_fileapi/version", timeout=2):
                    break
            except OSError:
                time.sleep(0.05)
        else:
            raise SystemExit("{} never answered; see {}".format(self.binary, self.config))
        self.login()

    def login(self):
        """The page's CSRF token, then the session cookie a login sets."""
        with urllib.request.urlopen(self.base + "/") as page:
            cookies = [c.split(";", 1)[0] for c in page.headers.get_all("Set-Cookie") or []]
            body = page.read()
        token = re.search(rb'<meta name="csrf-token" content="([^"]+)"', body)
        if token is None:
            raise SystemExit("{}: the page carries no csrf token".format(self.binary))
        self.csrf = token.group(1).decode()
        request = urllib.request.Request(
            self.base + "/_fileapi/login",
            data=json.dumps({"password": PASSWORD, "logout": 0}).encode(),
            headers={"Content-Type": "application/json", "X-CSRF-Token": self.csrf,
                     "Cookie": "; ".join(cookies)})
        with urllib.request.urlopen(request) as answer:
            jar = dict(c.split("=", 1) for c in cookies)
            for cookie in answer.headers.get_all("Set-Cookie") or []:
                key, _, value = cookie.split(";", 1)[0].partition("=")
                jar[key] = value
        self.cookie = "; ".join("{}={}".format(k, v) for k, v in jar.items())

    def rss_kb(self):
        out = subprocess.run(["ps", "-o", "rss=", "-p", str(self.process.pid)],
                             capture_output=True, text=True).stdout.strip()
        return int(out) if out else 0

    def cpu_seconds(self):
        """The server's user plus system time so far."""
        out = subprocess.run(["ps", "-o", "time=", "-p", str(self.process.pid)],
                             capture_output=True, text=True).stdout.strip()
        seconds = 0.0
        for part in out.split(":"):
            seconds = seconds * 60 + float(part)
        return seconds

    def measure(self, args):
        """One `oha` run, with the server's peak RSS while it ran."""
        self.peak, self.sampling = self.rss_kb(), True
        cpu = self.cpu_seconds()

        def sample():
            while self.sampling:
                self.peak = max(self.peak, self.rss_kb())
                time.sleep(0.1)

        sampler = threading.Thread(target=sample)
        sampler.start()
        command = ["oha", "--no-tui", "--output-format", "json",
                   "-H", "Cookie: " + self.cookie, "-H", "X-CSRF-Token: " + self.csrf] + args
        result = subprocess.run(command, capture_output=True, text=True)
        self.sampling = False
        sampler.join()
        if result.returncode != 0:
            raise SystemExit("oha failed: " + result.stderr)
        report = json.loads(result.stdout)
        codes = report.get("statusCodeDistribution", {})
        if set(codes) != {"200"}:
            raise SystemExit("{}: statuses {} errors {}".format(
                " ".join(args), codes, report.get("errorDistribution")))
        self.cpu_ms = (self.cpu_seconds() - cpu) * 1000 / sum(codes.values())
        return report, self.peak

    def stop(self):
        self.process.terminate()
        try:
            self.process.wait(timeout=10)
        except subprocess.TimeoutExpired:
            self.process.kill()
        self.log.close()
        shutil.rmtree(self.config, ignore_errors=True)


def post(server, path, body):
    return ["-m", "POST", "-T", "application/json", "-d", json.dumps(body), server.base + path]


def run(label, binary, root, seconds, settle):
    server = Server(binary, root)
    server.start()
    rows = []
    try:
        # Startup work (probing media tools, first scans) is not the load.
        time.sleep(settle)
        idle = server.rss_kb()
        duration = "{}s".format(seconds)
        report, peak = server.measure(
            ["-z", duration, "-c", "32"]
            + post(server, "/_fileapi/getfolders", {"dirname": "/list", "includefiles": 1}))
        rows.append((label, "listing, 2,000 files, 32 connections",
                     "{:,.0f} req/s".format(report["summary"]["requestsPerSec"]),
                     report["latencyPercentiles"]["p99"], peak, server.cpu_ms))
        report, peak = server.measure(["-n", "8", "-c", "4", server.base + "/big.bin"])
        if report["summary"]["totalData"] != 8 * GIB:
            raise SystemExit("{}: downloaded {} bytes".format(label, report["summary"]["totalData"]))
        rows.append((label, "1 GiB download, 8 requests, 4 connections",
                     "{:,.0f} MiB/s".format(report["summary"]["sizePerSec"] / (1 << 20)),
                     report["latencyPercentiles"]["p99"], peak, server.cpu_ms))
        report, peak = server.measure(
            ["-z", duration, "-c", "8"]
            + post(server, "/_fileapi/search", {"foldername": "/", "searchterm": "needle"}))
        rows.append((label, "name search, 6,001 files, 8 connections",
                     "{:,.0f} req/s".format(report["summary"]["requestsPerSec"]),
                     report["latencyPercentiles"]["p99"], peak, server.cpu_ms))
    finally:
        server.stop()
    return idle, rows


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--ref", required=True)
    parser.add_argument("--new", required=True)
    parser.add_argument("--seconds", type=int, default=10)
    parser.add_argument("--settle", type=float, default=15,
                        help="seconds each server idles before it is measured")
    args = parser.parse_args()
    tree = tempfile.mkdtemp(prefix="pfs-load-tree-")
    try:
        make_tree(tree)
        results = [run("reference (Rust)", args.ref, tree, args.seconds, args.settle),
                   run("port (shiba)", args.new, tree, args.seconds, args.settle)]
    finally:
        shutil.rmtree(tree, ignore_errors=True)
    print("| server | load | throughput | p99 | peak RSS | CPU per request |")
    print("|---|---|---:|---:|---:|---:|")
    for _, rows in results:
        for label, load, throughput, p99, peak, cpu in rows:
            print("| {} | {} | {} | {:.1f} ms | {:.0f} MiB | {:.2f} ms |".format(
                label, load, throughput, p99 * 1000, peak / 1024, cpu))
    for (idle, rows) in results:
        print("idle RSS, {}: {:.0f} MiB".format(rows[0][0], idle / 1024))


if __name__ == "__main__":
    main()
