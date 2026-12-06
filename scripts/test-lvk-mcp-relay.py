"""Exercise the real lvk-mcp stdio binary against a loopback HTTP fixture."""
import collections
import json
import os
from pathlib import Path
import queue
import socket
import subprocess
import sys
import tempfile
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

ROOT = Path(__file__).resolve().parents[1]
VERSION = "2025-03-26"
COUNTS = collections.Counter()
FAST = threading.Event()
HOLD = threading.Event()
CLOSED = threading.Event()
ERRORS = queue.Queue()
CONTENT = {"content": [
    {"type": "text", "text": "日本語"},
    {"type": "image", "mimeType": "image/png", "data": "AQI="},
    {"type": "resource", "resource": {"uri": "fixture://note", "text": "資料"}},
], "structuredContent": {"extra": [None, True]}, "isError": True}


class Fixture(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_POST(self):
        try:
            assert self.path == "/api/mcp/native"
            assert self.headers["X-LVK-Internal-Token"] == "fixture-token"
            assert self.headers["Content-Type"] == "application/json"
            assert "application/json" in self.headers["Accept"]
            assert "text/event-stream" in self.headers["Accept"]
            msg = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            method = msg["method"]
            COUNTS[method] += 1
            assert self.headers.get("MCP-Protocol-Version") == (None if method == "initialize" else VERSION)
            if method == "notifications/initialized":
                self.send_response(202)
                self.end_headers()
                return
            if method == "in-flight":
                HOLD.set()
                assert CLOSED.wait(8)
                return
            if method in ("disconnect","tools/call"):
                self.connection.shutdown(socket.SHUT_RDWR)
                self.connection.close()
                return
            result = {"jsonrpc": "2.0", "id": msg["id"], "result": CONTENT}
            status, media = 200, "application/json"
            if method == "initialize":
                result["result"] = {"protocolVersion": VERSION, "capabilities": {"tools": {}},
                                    "serverInfo": {"name": "fixture", "version": "1"}, "instructions": "fixture"}
            elif method == "attachment-text":
                result["result"] = {"content":[{"type":"text","text":"\0" * (2*1024*1024)}]}
            elif method == "slow":
                assert FAST.wait(5)
            elif method == "http-error":
                status = 403
            elif method == "sse":
                media = "text/event-stream"
            elif method == "wrong-id":
                result["id"] = "another-call"
            elif method == "redirect":
                status = 307
            elif method == "rpc-error":
                status = 400
                del result["result"]
                result["error"] = {"code": -32602, "message": "fixture"}
            self.send_response(status)
            self.send_header("content-type", media)
            if status == 307:
                self.send_header("location", "/unexpected-redirection")
            self.end_headers()
            self.wfile.write(json.dumps(result).encode())
        except Exception as exc:
            ERRORS.put(exc)
            raise


def main():
    with tempfile.TemporaryDirectory() as directory, ThreadingHTTPServer(("127.0.0.1", 0), Fixture) as server:
        threading.Thread(target=server.serve_forever, daemon=True).start()
        token = Path(directory) / "token"
        token.write_text("fixture-token")
        env = {k: v for k, v in os.environ.items() if not k.startswith(("LVK_", "VK_"))}
        env.update(LVK_MCP_BACKEND_URL=f"http://127.0.0.1:{server.server_port}", LVK_MCP_TOKEN_FILE=str(token))
        with subprocess.Popen([sys.argv[1] if len(sys.argv) > 1 else ROOT / "target/debug/lvk-mcp"], env=env, stdin=subprocess.PIPE,
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True) as proc:
            replies = queue.Queue()
            def read():
                for line in proc.stdout:
                    replies.put(json.loads(line))
            reader = threading.Thread(target=read, daemon=True)
            reader.start()
            def send(method, ident=None, params=None):
                msg = {"method": method, "jsonrpc": "2.0"}
                if params is not None:
                    msg["params"] = params
                if ident is not None:
                    msg["id"] = ident
                proc.stdin.write(json.dumps(msg) + "\n")
                proc.stdin.flush()
            try:
                send("initialize", 0)
                assert replies.get(timeout=8)["result"]["instructions"] == "fixture"
                send("notifications/initialized")
                send("slow", "a")
                send("fast", 2)
                assert replies.get(timeout=8) == {"jsonrpc": "2.0", "id": 2, "result": CONTENT}
                FAST.set()
                assert replies.get(timeout=8) == {"jsonrpc": "2.0", "id": "a", "result": CONTENT}
                for method in ["disconnect", "http-error", "sse", "wrong-id", "redirect", "rpc-error"]:
                    send(method, method)
                    reply = replies.get(timeout=8)
                    assert reply["id"] == method
                    assert reply["error"]["code"] == (-32602 if method == "rpc-error" else -32603)
                send("tools/call", 12, {"name":"create_issue","arguments":{"request_id":"saved-key"}})
                failure = replies.get(timeout=8)["error"]["data"]
                assert failure["error"]["outcome"] == "unknown" and failure["request_id"] == "saved-key"
                send("attachment-text", 13)
                assert replies.get(timeout=12)["result"]["content"][0]["text"] == "\0"*(2*1024*1024)
                send("in-flight", 11)
                assert HOLD.wait(5)
                proc.stdin.close()
                assert proc.wait(timeout=8) == 0
                CLOSED.set()
                reader.join(2)
                assert replies.empty() and ERRORS.empty()
                assert all(count == 1 for count in COUNTS.values()) and len(COUNTS) == 13, COUNTS
                diagnostics = proc.stderr.read()
                assert "fixture-token" not in diagnostics and "HTTP 403" in diagnostics
            finally:
                FAST.set()
                CLOSED.set()
                proc.kill()
                server.shutdown()
    print("PASS initialize/version, 202 empty, headers, concurrent IDs, structured/image/resource, error/EOF/redirect, no replay")


if __name__ == "__main__":
    main()
