"""Package already-built, externally tested artifacts; does not build or judge migrations."""

import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import frontend_bundle as frontend_bundle


def verify_embedding_payload(root, manifest):
    frontend_bundle.require(isinstance(manifest, dict) and bool(manifest), "Invalid embedding payload")
    frontend_bundle.require(root.is_dir() and not root.is_symlink(), "Embedding payload directory missing")
    files = {}
    for entry in root.rglob("*"):
        frontend_bundle.require(not entry.is_symlink() and not entry.stat().st_mode & 0o022,
             "Aliased or writable embedding payload")
        if entry.is_dir():
            continue
        frontend_bundle.require(entry.is_file(), "Unexpected embedding payload entry")
        files[entry.relative_to(root).as_posix()] = entry
    frontend_bundle.require(files.keys() == manifest.keys(), "Embedding payload files differ from manifest")
    for name, entry in files.items():
        frontend_bundle.require(frontend_bundle.digest(entry) == manifest[name], "Embedding payload hash mismatch")


def package(server, host, mcp, output, frontend=None, native=None):
    output.mkdir(mode=0o700)
    executables = {"server": server, "agent-process-host": host, "vibe-kanban-mcp": mcp}
    if native is not None:
        executables["lvk-mcp"] = native
    for name, source in executables.items():
        if not source.is_file() or not os.access(source, os.X_OK):
            raise ValueError("Missing executable")
        shutil.copy2(source, output / name)
        (output / name).chmod(0o500)
    result = subprocess.run(
        [str(output / "server"), "runtime-payload"],
        check=True,
        cwd=output,
        env={"PATH": "/usr/bin:/bin"},
        capture_output=True,
        timeout=20,
    )
    payload = json.loads(result.stdout)
    if payload["embedded"] is not True:
        raise ValueError("Payload must be embedded")
    manifest = {
        "format": 1,
        "assets": payload["assets"],
        "files": {
            name: frontend_bundle.digest(output / name)
            for name in executables
        },
    }
    if payload.get("revision"):
        manifest["backend_revision"] = payload["revision"]
    if embedding := payload.get("issue_embedding"):
        source = Path(__file__).resolve().parents[3]
        subprocess.run(
            ["/usr/bin/python3", str(source / "deploy/server/fetch-issue-embedding.py"),
             "--pins", str(source / "assets/issue-embedding.json"), "--output", str(output / "issue-embedding")],
            check=True,
        )
        verify_embedding_payload(output / "issue-embedding", embedding)
        manifest["issue_embedding"] = embedding
    if frontend is not None:
        manifest["frontend"] = frontend_bundle.inspect(frontend)
        frontend_bundle.require(manifest.get("backend_revision") == manifest["frontend"]["revision"],
               "Paired artifacts must be built from the same commit")
        shutil.copytree(frontend, output / "frontend", symlinks=True)
        frontend_bundle.validate(output / "frontend", manifest["frontend"])
    (output / "bundle.json").write_text(json.dumps(manifest, indent=2))
    return manifest


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    for name in ["server", "agent-host", "mcp", "output"]:
        p.add_argument("--" + name, type=Path, required=True)
    p.add_argument("--native-mcp", type=Path)
    p.add_argument("--frontend", type=Path)
    a = p.parse_args()
    os.umask(0o077)
    package(
        a.server.resolve(), a.agent_host.resolve(), a.mcp.resolve(), a.output.absolute(), a.frontend.absolute() if a.frontend else None, a.native_mcp
    )
