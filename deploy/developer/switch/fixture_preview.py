"""Test-owned managed preview supervisor and env-clear listener."""
import http.server
import json
import os
from pathlib import Path
import signal
import subprocess
import sys


def serve(root):
    with (root / 'data/auth-marker').open() as auth:
        class Handler(http.server.BaseHTTPRequestHandler):
            def do_GET(self):
                self.send_response(200)
                self.end_headers()
                auth.seek(0)
                self.wfile.write(auth.read().encode())

        with http.server.HTTPServer(('127.0.0.1', 0), Handler) as server:
            (root / 'ready.tmp').write_text(json.dumps({
                'port': server.server_port, 'launcher': os.getppid(), 'listener': os.getpid(),
            }))
            (root / 'ready.tmp').replace(root / 'ready.json')
            server.serve_forever()


def supervise():
    owner = Path(os.environ['LVK_SWITCH_PREVIEW_OWNER'])
    root = Path(os.environ['LVK_INSTANCE_DIR'])
    pid = os.getpid()
    registry = owner / 'data/runtime/agent-process-registry.json'
    start = Path('/proc/self/stat').read_text().rsplit(')', 1)[1].split()[19]
    boot = Path('/proc/sys/kernel/random/boot_id').read_text().strip()
    registry.parent.mkdir()
    registry.write_text(json.dumps({'version': 1, 'processes': [{
        'pid': pid, 'process_group_id': pid, 'devserver_start': f'{boot}:{start}',
    }]}))
    child = subprocess.Popen([sys.executable, __file__, str(root)], env={})
    try:
        signal.signal(signal.SIGTERM, lambda *_: child.terminate())
        child.wait(timeout=60)
    finally:
        if child.poll() is None:
            child.kill()
        child.wait()


if __name__ == '__main__':
    if len(sys.argv) == 2:
        serve(Path(sys.argv[1]))
    else:
        supervise()
