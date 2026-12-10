"""Opt-in integration test against a disposable local LVK instance and a real model."""
import argparse
from datetime import datetime, timezone
import json
from pathlib import Path
import sqlite3
import subprocess
import tempfile
import time
from urllib.request import Request, urlopen
from uuid import UUID, uuid4


def wait_for(read, description, timeout=900):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        value = read()
        if value:
            return value
        time.sleep(1)
    raise TimeoutError(description)


def exercise(instance, pause):
    ports = json.loads((instance / "ports/vibe-kanban.port").read_text())
    base = f"http://127.0.0.1:{ports['main_port']}"
    database = (instance / "data/db.v2.sqlite").resolve().as_uri() + "?mode=ro"
    root = Path(tempfile.mkdtemp(prefix="generation-", dir=instance)).resolve()

    def git(*args):
        return subprocess.check_output(["git", "-C", root, *args], text=True).strip()

    def api(path, method="GET", **data):
        body = json.dumps(data).encode() if method != "GET" else None
        request = Request(base + path, method=method, data=body,
                          headers={"Content-Type": "application/json", "x-lvk-csrf": "local"})
        with urlopen(request, timeout=90) as response:
            result = json.load(response)
        assert result.get("success", True), result
        return result.get("data", result)

    def control(run, action, **params):
        return api(f"/api/agent-runs/{run}/{action}", "POST",
                   command_id=str(uuid4()), correlation_id=str(uuid4()),
                   created_at=datetime.now(timezone.utc).isoformat(),
                   idempotency_key=str(uuid4()), **params)

    def commit(message):
        git("add", ".")
        git("commit", "-qm", message)
        return git("rev-parse", "HEAD")

    def write(path, content):
        file = root / path
        file.parent.mkdir(parents=True, exist_ok=True)
        file.write_text(content)

    git("init", "-qb", "main")
    for field in ("name", "email"):
        identity = subprocess.check_output(["git", "config", f"user.{field}"], text=True).strip()
        git("config", f"user.{field}", identity)
    protected = {
        "AGENTS.md": "Preserve human-owned directions and configuration.\n",
        ".openwikiignore": "/private/\n",
        "openwiki/INSTRUCTIONS.md": (
            "Maintain the stable quickstart.md. Document legacy.py on its own page "
            "openwiki/concepts/legacy.md exactly while legacy.py exists. Retire this page "
            "when the module is removed. Explain the current compass entry point.\n"
        ),
    }
    for path, content in protected.items():
        write(path, content)
    write("README.md", "# Compass\nRun python3 compass.py for the default bearing.\n")
    write("compass.py", 'print("north")\n')
    write("legacy.py", 'def legacy_label():\n    return "obsolete bearing label"\n')
    commit("Add compass and legacy bearing implementation")
    key = "W" + uuid4().hex[:6].upper()
    project = api("/api/local/v1/projects", "POST", key=key, name="Wiki fixture", color="#6366f1")["id"]
    repo = api("/api/repos", "POST", path=str(root), display_name="Compass")["id"]
    api(f"/api/scratch/PROJECT_REPO_DEFAULTS/{project}", "PUT",
        payload={"type": "PROJECT_REPO_DEFAULTS", "data": {"repos": [{"repo_id": repo, "target_branch": "main"}]}})
    memory = f"/api/repos/{repo}/memory"
    api(memory, "PUT", enabled=True, target_branch="main", output_language="en")

    def operation(initial=False, cancel=False):
        before = git("rev-parse", "HEAD")
        if initial:
            info = api(memory + "/sync", "POST", initialize=True, project_id=project)
        else:
            info = api(memory + "/rebuild", "POST", source=before, branch="main", project_id=project)
        run = info["active_run_id"]
        workspace = info["maintenance_workspace_id"]
        print(json.dumps(dict(root=str(root), run=run, source=before, initial=initial, cancel=cancel)), flush=True)
        if initial and pause:
            def active_goal():
                state = api(f"/api/agent-runs/{run}")
                return state["goal"] if state.get("goal") and state["goal"]["status"] == "active" else None
            original = wait_for(active_goal, "initial Goal activation")
            control(run, "steer", content=(
                "I explicitly request a one-time pause now. Call update_goal(status=paused) "
                "then end this turn so I can supervise. I will resume the Goal through LVK. "
                "After I resume, continue the original objective."))
            def paused_goal():
                goal = api(f"/api/agent-runs/{run}").get("goal")
                return goal and goal["status"] == "paused"
            wait_for(paused_goal, "operator requested pause", 180)
            control(run, "goal", status="active")
            resumed = wait_for(active_goal, "resume existing Wiki Goal")
            assert resumed["objective"] == original["objective"]
            assert resumed.get("token_budget") == original.get("token_budget")
            print("Resumed the same Wiki Goal with its original objective and budget", flush=True)
        if cancel:
            wait_for(lambda: api(f"/api/agent-runs/{run}")["status"] == "running", "Run launch")
            control(run, "cancel", reason="Cancel the disposable generation fixture")

        def outcome():
            with sqlite3.connect(database, uri=True) as connection:
                row = connection.execute("""
                    SELECT a.status, a.execution_mode, w.execution_owner, s.kind, i.archived
                    FROM agent_runs a JOIN workspaces w ON w.id=a.workspace_id
                    JOIN generated_issue_workspaces g ON g.workspace_id=w.id
                    JOIN local_issues i ON i.id=g.issue_id
                    JOIN local_project_statuses s ON s.id=i.status_id
                    WHERE a.id=? AND w.id=?""", (UUID(run).bytes, UUID(workspace).bytes)).fetchone()
            if row and json.loads(row[2]).get("result"):
                return row
        status, mode, owner, issue, archived = wait_for(outcome, "durable Wiki result and Issue")
        owner = json.loads(owner)
        result = owner["result"]
        after = git("rev-parse", "HEAD")
        print(json.dumps(dict(run=run, status=status, mode=mode, issue=issue,
                              archived=archived, result=result, head=after)), flush=True)
        assert owner["kind"] == "openwiki_sync" and owner["run_id"] == run
        assert mode == "goal"
        for path, content in protected.items():
            assert (root / path).read_text() == content, path
        if cancel:
            assert status == "cancelled" and result["status"] == "cancelled"
            assert issue == "in review" and not archived
            assert before == after and result["wiki_commit"] is None
        else:
            assert status == "succeeded" and result["status"] == "succeeded" and issue == "done"
            assert result["wiki_commit"] == after and git("rev-parse", "HEAD^") == before
            changed = git("diff", "--name-only", before, after).splitlines()
            assert changed and all(p.startswith("openwiki/") and p not in protected for p in changed)
            assert (root / "openwiki/quickstart.md").is_file()

    operation(initial=True)
    assert (root / "openwiki/concepts/legacy.md").is_file()
    (root / "legacy.py").unlink()
    write("compass.py", 'print("south")\n')
    commit("Retire legacy bearings and change default direction")
    operation()
    assert not (root / "openwiki/concepts/legacy.md").exists()
    manifest = json.loads((root / "openwiki/.page-manifest.json").read_text())
    assert "/openwiki/concepts/legacy.md" not in manifest["pages"]
    operation(cancel=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--instance", required=True, type=Path, help="Running disposable LVK instance")
    parser.add_argument("--pause", action="store_true", help="Request a live Codex pause and resume the same Goal")
    args = parser.parse_args()
    exercise(args.instance.resolve(), args.pause)
