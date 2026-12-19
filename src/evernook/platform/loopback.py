"""Numeric loopback listeners for the RPC and the read-only viewer."""

from http.server import ThreadingHTTPServer
from socketserver import TCPServer
from typing import cast


class LoopbackHTTPServer(ThreadingHTTPServer):
    allow_reuse_address = False
    allow_reuse_port = False

    def server_bind(self) -> None:
        # HTTPServer also does a reverse lookup. Neither endpoint needs a DNS
        # name, and waiting on the system resolver can block desktop startup.
        TCPServer.server_bind(self)
        self.server_name, self.server_port = cast(tuple[str, int], self.server_address)
