#!/usr/bin/env python3
"""Isolated Linux cutover check with old and candidate server executables."""
import argparse
from contextlib import closing, contextmanager
import json
import os
from pathlib import Path
import shutil
import sqlite3
import subprocess
import tempfile
import time
from urllib.error import HTTPError, URLError
from urllib.request import Request, urlopen
from uuid import UUID

PORT = "ports/vibe-kanban.port"
DB = "data/db.v2.sqlite"


class Server:
    def __init__(self, port):
        self.port = port
        self.csrf = None

    def request(self, path, data=None, method=None):
        headers = {"content-type": "application/json"}
        if self.csrf:
            headers["x-lvk-csrf"] = self.csrf
        req = Request(
            f"http://127.0.0.1:{self.port}/api{path}",
            None if data is None else json.dumps(data).encode(),
            headers,
            method=method,
        )
        try:
            with urlopen(req, timeout=8) as response:
                return json.load(response)
        except HTTPError as error:
            raise AssertionError(
                f"{req.method} {path}: {error.code} {error.read().decode()}"
            ) from error

    def api(self, path, data=None, method=None):
        body = self.request(path, data, method)
        assert body.get("success", True), body
        return body.get("data", body)


@contextmanager
def serve(binary, fixture, env, instance, override=None):
    selected = {**env}
    if override:
        selected["LVK_INSTANCE_DIR"] = str(override)
    ports = instance / PORT
    ports.unlink(missing_ok=True)
    with tempfile.TemporaryFile(dir=fixture) as log:
        with subprocess.Popen([binary], cwd=fixture, env=selected, stdout=log, stderr=log) as process:
            try:
                deadline = time.monotonic() + 45
                while time.monotonic() < deadline and process.poll() is None:
                    if ports.is_file():
                        server = Server(json.loads(ports.read_text())["main_port"])
                        try:
                            server.csrf = server.request("/access/status")["csrf"]
                        except (AssertionError, URLError):
                            pass
                        else:
                            yield server
                            return
                    time.sleep(0.1)
                log.seek(0)
                raise AssertionError(f"Server startup failed: {log.read().decode()[-8000:]}")
            finally:
                if process.poll() is None:
                    process.terminate()
                    try:
                        process.wait(timeout=25)
                    except subprocess.TimeoutExpired:
                        process.kill()
                        process.wait()
                        raise


def git(repo, *args):
    return subprocess.check_output(["git", "-C", repo, *args], text=True).strip()


def create_workspace(server, name, project, issue, repo, branch):
    ws = server.api("/workspaces", {"name": name})
    path = f"/workspaces/{ws['id']}"
    server.api(path + "/links", {"project_id": project, "issue_id": issue})
    server.api(path + "/repos", {"repo_id": repo, "target_branch": branch})
    return server.api(path)


def check_database(path):
    with closing(sqlite3.connect(path.as_uri() + "?mode=ro", uri=True)) as db:
        assert db.execute("PRAGMA integrity_check").fetchall() == [("ok",)]
        assert not db.execute("PRAGMA foreign_key_check").fetchall()


def verify_history(server, workspace, session, issue, language):
    assert server.api(f"/workspaces/{workspace['id']}")["worktree_deleted"]
    assert server.api(f"/sessions/{session}")["name"] == "Retained session"
    assert server.api(f"/local/v1/issues/{issue}")["issue"]["title"] == "Retained Issue"
    assert server.api("/info")["config"]["language"] == language


def check_mcp(binary, fixture, env):
    requests = [
        {"id": 1, "method": "initialize", "params": {
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "instance-fixture", "version": "1"},
        }},
        {"method": "notifications/initialized"},
    ]
    lines = "".join(json.dumps({"jsonrpc": "2.0", **request}) + "\n" for request in requests)
    result = subprocess.run(
        [binary], cwd=fixture, env=env, input=lines, text=True, capture_output=True, timeout=15,
    )
    return result


def run(old, candidate, mcp, fixture):
    home = fixture / "home"
    temp = fixture / "tmp"
    xdg = fixture / "xdg"
    for path in (home, temp, xdg):
        path.mkdir()
    env = {
        "HOME": str(home), "TMPDIR": str(temp), "XDG_DATA_HOME": str(xdg),
        "XDG_CACHE_HOME": str(fixture / "cache"),
        "PATH": f"{candidate.parent}:/usr/local/bin:/usr/bin:/bin",
        "HOST": "127.0.0.1", "BACKEND_PORT": "0", "LVK_ACCESS_DEPLOYMENT": "local",
        "LVK_AUTH_MODE": "local", "BROWSER": "true", "DISABLE_WORKTREE_CLEANUP": "1",
        "GIT_CONFIG_NOSYSTEM": "1",
    }
    other = xdg / "vibe-kanban"
    other.mkdir()
    (other / "db.v2.sqlite").write_bytes(b"upstream sentinel")
    (temp / "vibe-kanban").mkdir()
    (temp / "vibe-kanban/vibe-kanban.port").write_text("42")
    stable = xdg / "lucky-vibe-kanban"
    mcp_env = {key: value for key, value in env.items() if key != "BACKEND_PORT"}
    before = check_mcp(mcp, fixture, mcp_env)
    assert before.returncode and not stable.exists(), before.stderr
    assert "Using port from port file" not in before.stderr, before.stderr
    with serve(candidate, fixture, env, stable) as app:
        assert (stable / DB).is_file()
        discovered = check_mcp(mcp, fixture, mcp_env)
        assert discovered.returncode == 0 and f"Using port from port file: {app.port}" in discovered.stderr
        alias = fixture / "stable-alias"
        alias.symlink_to(stable)
        rejected = check_mcp(mcp, fixture, {**mcp_env, "LVK_INSTANCE_DIR": str(alias)})
        assert rejected.returncode and "overlaps the default stable" in rejected.stderr
        guarded = check_mcp(mcp, fixture, {
            **mcp_env, "LVK_INSTANCE_DIR": str(stable), "LVK_REQUIRE_ISOLATED_INSTANCE": "1",
        })
        assert guarded.returncode and "overlaps the default stable" in guarded.stderr
        preview = fixture / "preview"
        with serve(candidate, fixture, env, preview, preview) as preview_app:
            assert (preview / DB).is_file()
            assert preview_app.api("/workspaces") == []
            assert app.port != preview_app.port
    no_xdg = {key: value for key, value in env.items() if key != "XDG_DATA_HOME"}
    home_default = home / ".local/share/lucky-vibe-kanban"
    with serve(candidate, fixture, no_xdg, home_default):
        assert (home_default / DB).is_file()
    assert tuple(other.iterdir()) == (other / "db.v2.sqlite",)
    assert (other / "db.v2.sqlite").read_bytes() == b"upstream sentinel"
    assert (temp / "vibe-kanban/vibe-kanban.port").read_text() == "42"
    print("Default/explicit roots, upstream sentinels and read-only stdio port discovery passed")

    # Run the old executable with an isolated root so it cannot access any of
    # its built-in host paths. Data and runtime are copied separately below,
    # as they would be when the old deployment stored them on different mounts.
    old_root = fixture / "old-instance"
    source = fixture / "source"
    source.mkdir()
    git(source, "init", "-b", "main")
    git(source, "config", "user.name", "Cutover Fixture")
    git(source, "config", "user.email", "fixture@example.invalid")
    (source / "retained.txt").write_text("original\n")
    git(source, "add", ".")
    git(source, "commit", "-m", "Initial fixture")
    with serve(old, fixture, env, old_root, old_root) as app:
        config = app.api("/info")["config"]
        app.api("/config", {**config, "language": "JA"}, "PUT")
        old_language = app.api("/info")["config"]["language"]
        assert old_language in {"JA", "ja"}
        project = app.api("/local/v1/projects", {
            "organization_id": str(UUID(int=0)), "name": "Retained Project",
            "key": "FIXTURE", "color": "blue",
        })["id"]
        with closing(sqlite3.connect(old_root / DB)) as db:
            status = str(UUID(bytes=db.execute(
                "SELECT id FROM local_project_statuses WHERE project_id=? LIMIT 1",
                (UUID(project).bytes,),
            ).fetchone()[0]))
        issue = app.api("/local/v1/issues", {
            "project_id": project, "status_id": status, "title": "Retained Issue",
            "sort_order": 0, "extension_metadata": None,
        })["id"]
        repo = app.api("/repos", {"path": str(source)})["id"]
        workspace = create_workspace(app, "Released fixture", project, issue, repo, "main")
        session = app.api("/sessions", {
            "workspace_id": workspace["id"], "executor": "CODEX", "name": "Retained session",
        })["id"]
        tree = Path(workspace["container_ref"])
        assert tree.is_relative_to(old_root / "runtime/worktrees")
        checkout = tree / source.name
        (checkout / "retained.txt").write_text("committed before cutover\n")
        git(checkout, "add", ".")
        git(checkout, "commit", "-m", "Retained branch")
        persistent = (tree / ".lvk/shared/persistent").resolve(strict=True)
        (persistent / "retained").write_text("project history")
        (tree / ".lvk/shared/cache/discard").write_text("regenerable")
        path = f"/workspaces/{workspace['id']}/archive"
        token = app.api(path + "/prepare", method="POST")["confirmation_token"]
        app.api(path + "/confirm", {"confirmation_token": token})
        verify_history(app, workspace, session, issue, old_language)
        assert not tree.exists()

    files = {"attachments/fixture": b"attachment bytes", "pets/fixture": b"pet bytes"}
    for name, content in files.items():
        target = old_root / "data" / name
        target.parent.mkdir(exist_ok=True)
        target.write_bytes(content)
    legacy_data = fixture / "legacy-home/.local/share/vibe-kanban"
    legacy_data.parent.mkdir(parents=True)
    shutil.move(old_root / "data", legacy_data)
    check_database(legacy_data / "db.v2.sqlite")
    internal_token = (legacy_data / "access-internal.token").read_bytes()
    backup = fixture / "backup"
    shutil.copytree(legacy_data, backup / "data")
    relative_persistent = persistent.relative_to(old_root)
    shutil.copytree(persistent, backup / relative_persistent)

    new = fixture / "new-instance"
    shutil.copytree(backup, new)
    check_database(new / DB)
    assert not (new / PORT).exists()
    assert not (new / "runtime/worktrees").exists()
    assert not (new / relative_persistent.with_name("cache")).exists()
    with serve(candidate, fixture, env, new, new) as app:
        verify_history(app, workspace, session, issue, "ja")
        assert not tree.exists()
        assert (new / "data/access-internal.token").read_bytes() == internal_token
        for name, content in files.items():
            assert (new / "data" / name).read_bytes() == content
        rebuilt = create_workspace(app, "Recreated fixture", project, issue, repo, workspace["branch"])
        rebuilt_root = Path(rebuilt["container_ref"])
        assert rebuilt_root.is_relative_to(new / "runtime/worktrees")
        assert (rebuilt_root / source.name / "retained.txt").read_text() == "committed before cutover\n"
        new_link = rebuilt_root / ".lvk/shared/persistent"
        assert new_link.is_symlink() and new_link.resolve() == new / relative_persistent
        assert (new_link / "retained").read_text() == "project history"
        config = app.api("/info")["config"]
        override = fixture / "other-disk"
        override.mkdir()
        app.api("/config", {**config, "workspace_dir": str(override)}, "PUT")
    with serve(candidate, fixture, env, new, new) as app:
        placed = create_workspace(app, "Override fixture", project, issue, repo, "main")
        placed_root = Path(placed["container_ref"])
        assert placed_root.is_relative_to(override)
        assert (placed_root / ".lvk/shared/persistent").resolve() == new / relative_persistent
        verify_history(app, workspace, session, issue, "ja")
        assert not tree.exists()
    check_database(new / DB)
    print("Cutover retained settings, Issue/Session history, attachment/Pet bytes and Project persistent")
    print("Recreated a Workspace from the retained branch with new links; workspace_dir override passed")

    # Restore the retained old backup with the old executable at the old root.
    assert (legacy_data / "access-internal.token").read_bytes() == internal_token
    shutil.copytree(backup / "data", old_root / "data")
    with serve(old, fixture, env, old_root, old_root) as app:
        verify_history(app, workspace, session, issue, old_language)
        assert not tree.exists()
        app.api(f"/workspaces/{workspace['id']}", {"archived": False}, "PUT")
        assert (tree / source.name / "retained.txt").read_text() == "committed before cutover\n"
        assert (tree / ".lvk/shared/persistent/retained").read_text() == "project history"
    check_database(old_root / DB)
    print("Rollback with matching old executable, settings and data passed")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("old", "candidate", "mcp"):
        parser.add_argument(name, type=lambda value: Path(value).resolve(strict=True))
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="lvk-instance-cutover-", dir="/tmp") as directory:
        run(args.old, args.candidate, args.mcp, Path(directory))
