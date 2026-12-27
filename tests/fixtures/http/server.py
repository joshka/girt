#!/usr/bin/env python3
"""Disposable loopback Git CGI bridge; original fixture, never a production server."""
import argparse
import http.server
import os
import signal
import socketserver
import ssl
import subprocess
import threading
import time
import urllib.parse

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("repository")
parser.add_argument("--fault", default="")
parser.add_argument("--authorization", default="")
parser.add_argument("--certificate")
parser.add_argument("--key")
parser.add_argument("--client-ca", help="require client certificates issued by this CA")
parser.add_argument("--requests")
parser.add_argument("--owner", type=int, required=True, help="test process whose exit stops this server")
args = parser.parse_args()
# A controlled slow-discovery case proves that a deadline can expire before a POST fault.
delayed_discovery = args.fault.startswith("delayed-discovery/")
args.fault = args.fault.removeprefix("delayed-discovery/")


class Handler(http.server.BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_GET(self):
        self.exchange()

    def do_POST(self):
        self.exchange()

    def exchange(self):
        if args.requests:
            with open(args.requests, "a") as log:
                log.write(self.command + "\n")
        if delayed_discovery and self.command == "GET":
            time.sleep(2)
        if args.fault == "stall" or (args.fault == "post-stall" and self.command == "POST"):
            time.sleep(10)
            return
        if args.authorization and self.headers.get("Authorization") != args.authorization:
            self.send_response(401)
            self.send_header("WWW-Authenticate", "Basic realm=\"synthetic\"")
            self.send_header("Content-Length", "0")
            self.end_headers()
            return
        fault = args.fault
        if fault == "bearer-challenge":
            self.send_response(401)
            self.send_header("WWW-Authenticate", "Bearer realm=\"synthetic\"")
            self.send_header("Content-Length", "0")
            self.end_headers()
            return
        if fault == "proxy-auth" and self.headers.get("Proxy-Authorization") != "Basic cHU6cHA=":
            self.send_response(407)
            self.send_header("Proxy-Authenticate", "Basic realm=\"synthetic\"")
            self.send_header("Content-Length", "0")
            self.end_headers()
            return
        if fault == "same-origin-redirect" and self.path.startswith("/repo/"):
            self.send_response(302)
            self.send_header("Location", self.path.replace("/repo/", "/alias/", 1))
            self.send_header("Content-Length", "0")
            self.end_headers()
            return
        if fault in ("redirect", "failure") or (fault == "post-failure" and self.command == "POST"):
            self.send_response(302 if fault == "redirect" else 503)
            self.send_header("Location", "http://127.0.0.1:1/credential-trap")
            self.send_header("Content-Length", "0")
            self.end_headers()
            return
        size = int(self.headers.get("Content-Length", "0"))
        if size > 512 * 1024 * 1024:
            self.send_error(413)
            return
        request = self.rfile.read(size)
        path = urllib.parse.urlsplit(self.path)
        prefix = "/alias" if fault == "same-origin-redirect" else "/repo"
        if not path.path.startswith(prefix + "/"):
            self.send_error(404)
            return
        env = {
            "PATH": os.environ["PATH"],
            "GIT_CONFIG_NOSYSTEM": "1",
            "GIT_CONFIG_GLOBAL": os.devnull,
            "GIT_HTTP_EXPORT_ALL": "1",
            "PATH_TRANSLATED": "." + path.path[len(prefix):],
            "REQUEST_METHOD": self.command,
            "QUERY_STRING": path.query,
            "CONTENT_TYPE": self.headers.get("Content-Type", ""),
            "CONTENT_LENGTH": str(size),
            "REMOTE_USER": "fixture",
        }
        # Like a CGI server, forward the Git-Protocol header unless emulating a server without v2.
        if self.headers.get("Git-Protocol") and fault != "strip-protocol":
            env["HTTP_GIT_PROTOCOL"] = self.headers["Git-Protocol"]
        # Emulate a server that answers v2 whatever the client requested.
        if fault == "force-v2":
            env["HTTP_GIT_PROTOCOL"] = "version=2"
        # Windows process startup needs SystemRoot; retain only these OS locations, not Git overrides.
        for key in ("SYSTEMROOT", "WINDIR", "TEMP", "TMP"):
            if key in os.environ:
                env[key] = os.environ[key]
        # Keep Git's CGI path relative to the process cwd; Rust's Windows verbatim path
        # is valid for process startup but is not a Git CGI path spelling.
        result = subprocess.run(["git", "http-backend"], input=request, capture_output=True,
                                cwd=args.repository, env=env, check=True, timeout=15)
        headers, body = result.stdout.split(b"\r\n\r\n", 1)
        status = 200
        fields = []
        for line in headers.split(b"\r\n"):
            name, value = line.decode("ascii").split(":", 1)
            if name.lower() == "status":
                status = int(value.split()[0])
            else:
                fields.append((name, value.strip()))
        if fault == "v2":
            body = b"001e# service=git-upload-pack\n0000000eversion 2\n0000"
        if fault == "prelude":
            body = body.replace(b"# service=git-upload-pack", b"# service=git-broken-pack", 1)
        if fault == "partial" and self.command == "POST":
            body = first_acknowledgement(body)
        if fault == "partial-stall" and self.command == "POST":
            # The client reports progress on arrival, so this notice, sent after the status, tells
            # the test that the client holds the status.
            report = first_acknowledgement(sideband_report(body))
            body = packet(b"\x01" + report) + packet(b"\x02first status sent\n")
        self.send_response(status)
        for name, value in fields:
            if name.lower() == "content-type" and (fault == "media" or (fault == "post-media" and self.command == "POST")):
                value = "text/plain"
            self.send_header(name, value)
        if fault == "duplicate-type":
            self.send_header("Content-Type", "text/plain")
        if fault == "encoding":
            self.send_header("Content-Encoding", "gzip")
        if fault == "headers":
            self.send_header("X-Large", "x" * 20000)
        if fault == "malformed-header":
            self.wfile.write(b"HTTP/1.1 200 OK\r\nbad header\r\n\r\n")
            return
        truncated = fault in ("truncate", "body-stall") or (fault == "post-truncate" and self.command == "POST") or (fault in ("partial", "partial-stall") and self.command == "POST")
        self.send_header("Content-Length", str(len(body) + (100 if truncated else 0)))
        self.end_headers()
        try:
            self.wfile.write(body)
            self.wfile.flush()
            if fault == "body-stall":
                time.sleep(10)
            if fault == "partial-stall" and self.command == "POST":
                self.rfile.read(1)  # stall until the client disconnects
        except ConnectionError:
            pass
        self.close_connection = True


def first_acknowledgement(report):
    """Retains unpack + first complete ref acknowledgement; the caller truncates HTTP framing."""
    first = int(report[:4], 16)
    second = int(report[first:first + 4], 16)
    return report[:first + second]


def sideband_report(body):
    """The status report that Git splits over channel-1 packets, without other channels."""
    report = b""
    while size := int(body[:4], 16):
        if body[4] == 1:
            report += body[5:size]
        body = body[size:]
    return report


def packet(data):
    return b"%04x" % (len(data) + 4) + data


class Server(http.server.ThreadingHTTPServer):
    def server_bind(self):
        # HTTPServer looks up its own host name here. On macOS CI that DNS query can outlast the
        # fixture's readiness deadline, and nothing uses the name.
        socketserver.TCPServer.server_bind(self)
        self.server_name, self.server_port = self.server_address[:2]


server = Server(("127.0.0.1", 0), Handler)
server.daemon_threads = True
if args.certificate:
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.load_cert_chain(args.certificate, args.key)
    if args.client_ca:
        context.verify_mode = ssl.CERT_REQUIRED
        context.load_verify_locations(args.client_ca)
    server.socket = context.wrap_socket(server.socket, server_side=True)


def watch_owner():
    # A killed test cannot stop this server; exit with the owner instead of serving forever.
    while os.getppid() == args.owner:
        time.sleep(0.05)
    if os.getpgrp() == os.getpid():
        # The test started this server as a group leader; include in-flight Git children.
        os.killpg(os.getpgrp(), signal.SIGKILL)
    os._exit(1)


# Parent reparenting on POSIX detects exit even while the owner remains a zombie.
if os.name == "posix":
    threading.Thread(target=watch_owner, daemon=True).start()
print(server.server_port, flush=True)
server.serve_forever()
