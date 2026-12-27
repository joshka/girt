#!/usr/bin/env python3
"""Original disposable CONNECT relay; routes only to a fixed loopback TLS fixture."""
import argparse
import http.server
import os
import threading
import time
import select
import socket
import socketserver

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("port", type=int)
parser.add_argument("requests")
parser.add_argument("--authorization", default="")
parser.add_argument("--owner", type=int, required=True)
args = parser.parse_args()


class Handler(http.server.BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_CONNECT(self):
        with open(args.requests, "a") as log:
            log.write("CONNECT\n")
        if self.path != f"localhost:{args.port}":
            self.send_error(403)
            return
        if self.headers.get("Proxy-Authorization", "") != args.authorization:
            self.send_error(407)
            return
        with socket.create_connection(("127.0.0.1", args.port), timeout=10) as upstream:
            self.send_response(200)
            self.end_headers()
            self.connection.settimeout(10)
            while True:
                readable, _, _ = select.select([self.connection, upstream], [], [], 10)
                if not readable:
                    return
                for source in readable:
                    data = source.recv(65536)
                    if not data:
                        return
                    target = upstream if source is self.connection else self.connection
                    target.sendall(data)


class Server(http.server.ThreadingHTTPServer):
    def server_bind(self):
        # HTTPServer looks up its own host name here. On macOS CI that DNS query can outlast the
        # fixture's readiness deadline, and nothing uses the name.
        socketserver.TCPServer.server_bind(self)
        self.server_name, self.server_port = self.server_address[:2]


server = Server(("127.0.0.1", 0), Handler)
def watch_owner():
    while os.getppid() == args.owner:
        time.sleep(.05)
    os._exit(1)


if os.name == "posix":
    threading.Thread(target=watch_owner, daemon=True).start()
print(server.server_port, flush=True)
server.serve_forever()
