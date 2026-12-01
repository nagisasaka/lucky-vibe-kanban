#!/bin/sh
exec /usr/bin/python3 - "$0" "$@" <<'PY'
import argparse
import json
import os
from pathlib import Path
import shutil
import signal
import sys
import tempfile
import time

script = Path(sys.argv.pop(1)).resolve()
parser = argparse.ArgumentParser(description="Apply built developer artifacts and start dev")
parser.add_argument("--instance", type=Path, default=script.parent.parent)
artifacts = parser.add_mutually_exclusive_group()
artifacts.add_argument("--bundle", type=Path)
artifacts.add_argument("--frontend", type=Path, help="Change only the external frontend selection")
args = parser.parse_args()
instance = args.instance.resolve()
current = instance / "current.json"
pid_file = instance / "server.pid"
os.umask(0o077)

if not args.frontend and pid_file.exists():
    pid = int(pid_file.read_text())
    if pid <= 0:
        raise ValueError("server.pid must contain a positive PID")
    try:
        os.kill(pid, signal.SIGTERM)
        stat = Path(f"/proc/{pid}/stat")
        while stat.read_text().rsplit(")", 1)[1].split()[0] != "Z":
            time.sleep(0.1)
    except (ProcessLookupError, FileNotFoundError):
        pass

try:
    selection = json.loads(current.read_text())
except FileNotFoundError:
    if not args.bundle:
        raise
    selection = {}
frontend = args.frontend
if args.bundle:
    bundle = args.bundle.resolve()
    manifest = json.loads((bundle / "bundle.json").read_text())
    releases = instance / "releases"
    releases.mkdir(exist_ok=True)
    release = Path(tempfile.mkdtemp(prefix="release-", dir=releases))
    shutil.copytree(bundle, release, ignore=shutil.ignore_patterns("frontend"), dirs_exist_ok=True)
    selection.update(release=str(release), manifest=manifest)
    if "frontend" in manifest:
        frontend = bundle / "frontend"
if frontend:
    manifest = json.loads((frontend / "frontend.json").read_text())
    target = instance / "frontend-releases" / manifest["revision"]
    target.parent.mkdir(exist_ok=True)
    if not target.exists():
        shutil.copytree(frontend, target)
    selection["frontend"] = json.loads((target / "frontend.json").read_text())
if args.bundle or frontend:
    with tempfile.NamedTemporaryFile(mode="w", dir=instance, delete=False) as output:
        json.dump(selection, output)
    os.replace(output.name, current)

if not args.frontend:
    settings = json.loads((instance / "launch.json").read_text())
    release = Path(selection["release"])
    env = dict(settings["environment"])
    env.update(
        LVK_INSTANCE_DIR=str(instance),
        LVK_REQUIRE_ISOLATED_INSTANCE="1",
        BACKEND_PORT=str(settings["port"]),
        HOST="127.0.0.1",
        VIBE_KANBAN_AGENT_PROCESS_HOST=str(release / "agent-process-host"),
        PATH=str(release) + ":" + env.get("PATH", "/usr/local/bin:/usr/bin:/bin"),
    )
    if "issue_embedding" in selection["manifest"]:
        env["LVK_EMBEDDING_ASSETS_DIR"] = str(release / "issue-embedding")
    os.chdir(instance)
    pid_file.write_text(str(os.getpid()))
    server = release / "server"
    os.execve(server, [str(server)], env)
PY
