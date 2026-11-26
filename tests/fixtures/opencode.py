#!/usr/bin/env python3
"""Local HTTP fixture for OpenCode; never invokes a model."""
import base64
import json
import os
import sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import urlparse

password = os.environ["OPENCODE_SERVER_PASSWORD"]
expected = "Basic " + base64.b64encode(("opencode:" + password).encode()).decode()
config = json.loads(os.environ["OPENCODE_CONFIG_CONTENT"])
assert config["mcp"]["fabric"]["environment"]["FABRIC_TASK_ID"]


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def respond(self, value):
        data = json.dumps(value).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        assert self.headers["Authorization"] == expected
        assert urlparse(self.path).path == "/global/health"
        self.respond({"healthy": True, "version": "fixture"})

    def do_POST(self):
        assert self.headers["Authorization"] == expected
        value = json.loads(self.rfile.read(int(self.headers.get("Content-Length", 0))) or "{}")
        path = urlparse(self.path).path
        if path == "/session":
            self.respond({"id": "ses_fixture"})
        elif path.endswith("/message"):
            self.respond({"info": {}, "parts": [{"type": "text", "text": "OPENCODE_FIXTURE_OK: " + value["parts"][0]["text"].split("\n\n", 1)[-1]}]})
        elif path.endswith("/abort"):
            self.respond(True)
        else:
            raise AssertionError(path)


port = int(sys.argv[sys.argv.index("--port") + 1])
ThreadingHTTPServer(("127.0.0.1", port), Handler).serve_forever()
