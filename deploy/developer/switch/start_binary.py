"""Developer artifact cutover; builds and migration compatibility belong to callers."""

import argparse
import hashlib
import json
import os
from pathlib import Path as P
import select
import shutil
import signal
import subprocess
import sys
import time
import uuid
import start_support as s
import frontend_bundle as frontend

DEV = P(__file__).resolve().parent.parent
TERMINAL = {"succeeded", "failed", "interrupted"}
PAYLOAD = {"server", "agent-process-host", "vibe-kanban-mcp"}


def path(value):
    p = P(value).absolute()
    s.need(p.resolve() == p, "Use a canonical path without symlinks")
    return p


def configure(instance):
    global DEV, CONFIG
    DEV = path(instance)
    s.need(DEV.is_dir() and DEV.stat().st_uid == os.getuid(), "Instance owner mismatch")
    filename = DEV / "launch.json"
    s.need(
        not filename.is_symlink() and not (DEV / "data").is_symlink(),
        "Instance alias refused",
    )
    s.need(filename.stat().st_mode & 0o077 == 0, "Launch settings must be owner-only")
    CONFIG = s.readjson(filename)
    s.need(
        set(CONFIG) == {"port", "environment"},
        "launch.json requires port and environment",
    )
    s.need(
        isinstance(CONFIG["port"], int) and 1024 <= CONFIG["port"] <= 65535,
        "Invalid port",
    )
    s.need(
        isinstance(CONFIG["environment"], dict)
        and all(
            isinstance(k, str) and isinstance(v, str)
            for k, v in CONFIG["environment"].items()
        ),
        "Invalid launch environment",
    )
    for name in ["launcher.py", "start_binary.py", "start_support.py", "process_drain.py", "start.sh", "frontend_bundle.py", "frontend_switch.py"]:
        helper = DEV / "switch" / name
        s.need(
            helper.is_file()
            and helper.resolve() == helper
            and not helper.stat().st_mode & 0o022,
            "Fixed launcher kit missing, aliased or writable by others",
        )
    s.configure(DEV, CONFIG["port"])
    return filename


def current():
    s.need(not (DEV / "current.json").is_symlink(), "Current selection alias refused")
    selection = s.readjson(DEV / "current.json")
    release = path(selection["release"])
    s.need(
        release.parent == DEV / "releases" and release.is_dir(),
        "Current release outside instance",
    )
    return selection


def inspect(a):
    bundle = path(a.bundle)
    s.need(bundle.is_dir(), "Bundle missing")
    s.need(
        not any(p.is_symlink() for p in bundle.rglob("*")), "Bundle symlinks refused"
    )
    manifest = s.readjson(bundle / "bundle.json")
    s.need(
        manifest.get("format") == 1 and set(manifest["files"]) == PAYLOAD,
        "Bundle requires server, agent-process-host and vibe-kanban-mcp",
    )
    expected = PAYLOAD | {"bundle.json"}
    if "frontend" in manifest:
        expected.add("frontend")
    if "issue_embedding" in manifest:
        expected.add("issue-embedding")
    s.need(set(p.name for p in bundle.iterdir()) == expected, "Unexpected bundle payload")
    for name, digest in manifest["files"].items():
        f = bundle / name
        s.need(f.is_file() and os.access(f, os.X_OK), "Executable missing")
        s.need(not f.stat().st_mode & 0o022, "Writable executable refused")
        s.need(s.digest(f) == digest, "Bundle executable hash mismatch")
    if "issue_embedding" in manifest:
        s.verify_embedding_payload(bundle / "issue-embedding", manifest["issue_embedding"])
    if "frontend" in manifest:
        s.need(CONFIG["environment"].get("LVK_DEV_EXTERNAL_FRONTEND") == "1",
               "Paired dist requires external dev frontend mode")
        s.need(frontend.inspect(bundle / "frontend") == manifest["frontend"],
               "Paired frontend differs from manifest")
        s.need(manifest.get("backend_revision") == manifest["frontend"]["revision"],
               "Paired update requires the same target commit")
    return {"bundle": str(bundle), "manifest": manifest}


def probe(release, manifest):
    # This command exits before DB/auth/listener initialisation. It verifies actual
    # embedded bytes, including SoundAssets and ScriptAssets, not manifest claims.
    result = subprocess.run(
        [str(release / "server"), "runtime-payload"],
        cwd=DEV,
        env={"PATH": "/usr/bin:/bin"},
        capture_output=True,
        timeout=20,
    )
    s.need(
        result.returncode == 0 and len(result.stdout) <= 4 * 1024 * 1024,
        "Candidate payload probe failed",
    )
    payload = json.loads(result.stdout)
    s.need(payload["embedded"] is True, "Candidate assets are not embedded")
    if CONFIG["environment"].get("LVK_DEV_EXTERNAL_FRONTEND") == "1":
        s.need(payload.get("external_frontend") is True, "Candidate does not support external frontend")
    s.need(payload["assets"] == manifest["assets"], "Embedded payload hash mismatch")
    s.need(payload.get("issue_embedding") == manifest.get("issue_embedding"),
           "Embedding payload differs from server pins")
    if "backend_revision" in manifest:
        s.need(payload.get("revision") == manifest["backend_revision"], "Backend revision differs from binary")
    s.need(
        "frontend/index.html" in payload["assets"]
        and any(k.startswith("sounds/") for k in payload["assets"])
        and any(k.startswith("scripts/") for k in payload["assets"]),
        "Runtime payload incomplete",
    )
    for name in ["agent-process-host", "vibe-kanban-mcp"]:
        result = subprocess.run(
            [str(release / name), "runtime-payload"],
            cwd=DEV,
            env={"PATH": "/usr/bin:/bin"},
            capture_output=True,
            timeout=20,
        )
        s.need(
            result.returncode == 0
            and json.loads(result.stdout) == {"component": name, "protocol": 1},
            "Runtime executable probe failed",
        )
    return payload


def observation():
    s.need(
        s.listeners(),
        "Expected running instance; use the fixed launcher for initial startup",
    )
    pid = int((DEV / "server.pid").read_text())
    want = s.identity(pid)
    selection = current()
    release = P(selection["release"])
    s.need(
        want["exe"] == str(release / "server") and want["cwd"] == str(DEV),
        "PID differs from current selection",
    )
    s.need(s.owns_port(pid), "Recorded PID does not own configured loopback port")
    s.need(
        s.digest(f"/proc/{pid}/exe") == selection["manifest"]["files"]["server"],
        "Running executable hash differs",
    )
    env = dict(
        x.split(b"=", 1)
        for x in P(f"/proc/{pid}/environ").read_bytes().split(b"\0")
        if b"=" in x
    )
    s.need(env.get(b"LVK_INSTANCE_DIR") == str(DEV).encode(), "PID instance mismatch")
    s.need(
        env.get(b"LVK_LAUNCH_CONFIG_SHA256") == s.digest(DEV / "launch.json").encode(),
        "Launch settings differ from running process",
    )
    s.need(
        env.get(b"VIBE_KANBAN_AGENT_PROCESS_HOST")
        == str(release / "agent-process-host").encode(),
        "PID agent host mismatch",
    )
    return want


def snapshot():
    return {
        "identity": observation(),
        "instance": str(DEV),
        "data": str(DEV / "data"),
        "port": CONFIG["port"],
        "current": current(),
        "launch_hash": s.digest(DEV / "launch.json"),
    }


def channel_guard(a):
    """Revalidate runtime settings and, for stdio, local project binding.

    Remote admission also requests runtime-setting revalidation here.
    OAuth principals stay in remote MCP. No token, claimed owner or permissions
    are accepted from stdio tool input, and operator CLI policy is unchanged.
    """
    project = getattr(a, "stdio_project", None)
    if project is None and not getattr(a, "require_execution_enabled", False):
        return
    with s.ro(DEV / "data/db.v2.sqlite") as db:
        row = db.execute("SELECT settings FROM runtime_access_settings WHERE id=1").fetchone()
        # Match Rust RuntimeAccessSettings::default only when no row is saved.
        # Saved OFF/malformed values and DB errors must never use this fallback.
        settings = json.loads(row[0]) if row is not None else {"execution_enabled": True}
        s.need(settings.get("execution_enabled") is True, "Program execution disabled")
        if project is None:
            return
        project_id = uuid.UUID(project)
        s.need(getattr(a, "stdio_port", None) == CONFIG["port"], "Stdio instance/port mismatch")
        s.need(db.execute("SELECT 1 FROM projects WHERE id=?", (project_id.bytes,)).fetchone(), "Unknown stdio project")
        workspace = getattr(a, "stdio_workspace", None)
        if workspace is not None:
            s.need(db.execute("SELECT 1 FROM local_workspace_links l JOIN local_issues i ON i.id=l.issue_id WHERE l.workspace_id=? AND i.project_id=?", (uuid.UUID(workspace).bytes, project_id.bytes)).fetchone(), "Workspace is outside stdio project")


def stdio_owner(project):
    return "stdio-" + hashlib.sha256(json.dumps([os.getuid(), str(uuid.UUID(project))]).encode()).hexdigest()


BUSY_RECHECK_SECONDS = 30


def preflight(a, *, dry_run=False, expected=None):
    channel_guard(a)
    selected = inspect(a)
    selected["snapshot"] = snapshot()
    if expected is not None:
        s.need(selected["snapshot"] == expected, "Running instance changed after admission")
    s.need(
        not any(p.is_symlink() for p in (DEV / "data").rglob("*")),
        "Data symlinks refused",
    )
    size = sum(p.stat().st_size for p in (DEV / "data").rglob("*") if p.is_file())
    artifact_size = sum(p.stat().st_size for p in P(selected["bundle"]).rglob("*") if p.is_file())
    settings_size = sum(p.stat().st_size for p in (DEV / "switch").rglob("*") if p.is_file())
    settings_size += sum((DEV / name).stat().st_size for name in ("launch.json", "current.json"))
    selected["backup"] = {
        "scope": ["data/", "launch.json", "current.json", "switch/"],
        "data_bytes": size,
        "artifact_bytes": artifact_size,
        "required_free_bytes": size + artifact_size + settings_size,
    }
    enough_space = shutil.disk_usage(DEV).free >= selected["backup"]["required_free_bytes"]
    pid = selected["snapshot"]["identity"]["pid"]
    if dry_run:
        selected["status"] = "validated"
        selected["warnings"] = []
        if not enough_space:
            selected["warnings"].append("Insufficient backup space")
        selected["observed_children"] = sorted(s.descendants(pid))
        try:
            selected["stop_plan"] = s.idle(pid)
        except s.Refuse as error:
            selected["warnings"].append(str(error))
    else:
        s.need(enough_space, "Insufficient backup space")
        s.idle(pid)
    return selected


def initial_preflight(a, op, expected, stage):
    # Only read-only preflight is repeated. Never drain, stop or recover twice.
    try:
        return preflight(a, expected=expected)
    except s.Busy as busy:
        s.save(op / "busy-recheck.json", {
            "reason": str(busy),
            "wait_seconds": BUSY_RECHECK_SECONDS,
            "observed_at": time.time(),
        })
        stage("busy-wait")
        time.sleep(BUSY_RECHECK_SECONDS)
    stage("preflight")
    return preflight(a, expected=expected)


def preserve(selected, op):
    release = DEV / "releases" / op.name
    release.mkdir(mode=0o700)
    for name, digest in selected["manifest"]["files"].items():
        shutil.copy2(P(selected["bundle"]) / name, release / name)
        s.need(s.digest(release / name) == digest, "Candidate changed while copying")
        (release / name).chmod(0o500)
    if "issue_embedding" in selected["manifest"]:
        shutil.copytree(P(selected["bundle"]) / "issue-embedding", release / "issue-embedding", symlinks=True)
        s.verify_embedding_payload(release / "issue-embedding", selected["manifest"]["issue_embedding"])
    probe(release, selected["manifest"])
    selected["release"] = str(release)
    # From here onward only copied payloads are consulted.
    result = {"release": str(release), "manifest": selected["manifest"]}
    if "frontend" in selected["manifest"]:
        result["frontend"] = frontend.install(DEV, P(selected["bundle"]) / "frontend")
    elif "frontend" in current():
        result["frontend"] = current()["frontend"]
    return result


def verify_release(selection):
    if "frontend" in selection:
        frontend.verify_selection(DEV, selection)
    for name, digest in selection["manifest"]["files"].items():
        f = P(selection["release"]) / name
        s.need(not f.is_symlink() and s.digest(f) == digest, "Release changed")
    if "issue_embedding" in selection["manifest"]:
        s.verify_embedding_payload(P(selection["release"]) / "issue-embedding",
                                   selection["manifest"]["issue_embedding"])


def sync_tree(root):
    for f in root.rglob("*"):
        if f.is_file():
            with f.open("rb") as stream:
                os.fsync(stream.fileno())
    for d in sorted(
        [root.parent, root] + [p for p in root.rglob("*") if p.is_dir()],
        key=lambda p: len(p.parts),
        reverse=True,
    ):
        fd = os.open(d, os.O_DIRECTORY)
        try:
            os.fsync(fd)
        finally:
            os.close(fd)


def prune_success(op, previous, selected):
    # Keep recovery material from failed and interrupted operations.
    keep = {previous["release"], selected["release"]}
    superseded = []
    prune_releases = True
    for prior in (DEV / "switch-operations").iterdir():
        if prior == op or prior.name.startswith(".pending-") or not prior.is_dir():
            continue
        try:
            succeeded = s.readjson(prior / "result.json")["status"] == "succeeded"
        except (OSError, ValueError, KeyError, TypeError):
            succeeded = False
        if succeeded and not prior.is_symlink():
            superseded.append(prior)
        else:
            keep.add(str(DEV / "releases" / prior.name))
            try:
                keep.add(s.readjson(prior / "settings/current.json")["release"])
            except FileNotFoundError:
                pass
            except (OSError, ValueError, KeyError, TypeError):
                # An unreadable recovery reference cannot authorize pruning.
                prune_releases = False
    if prune_releases:
        for release in (DEV / "releases").iterdir():
            if str(release) not in keep and not release.is_symlink() and release.is_dir():
                shutil.rmtree(release)
    for prior in superseded:
        for name in ["data", "settings"]:
            if (prior / name).exists():
                shutil.rmtree(prior / name)


def write_state(op, state):
    state["updated_at"] = time.time()
    s.atomic(op / "result.json", (json.dumps(state, indent=2) + "\n").encode())


def retire_previous_receipt():
    """Called under start.lock once a different cutover can be admitted."""
    root = DEV / "switch-operations"
    latest = root / ".latest-receipt"
    try:
        op = root / str(uuid.UUID(latest.read_text()))
    except FileNotFoundError:
        return
    if op.exists():
        s.need(op.is_dir() and not op.is_symlink(), "Invalid current receipt directory")
        try:
            succeeded = s.readjson(op / "result.json")["status"] == "succeeded"
        except (FileNotFoundError, ValueError, KeyError, TypeError):
            succeeded = False
        if not succeeded:
            recovery = op / ".recovery-only"
            s.atomic(recovery, b"")
            transient = {
                "request.json", "result.json", "selection.json", "worker.json",
                "worker.log", "busy-recheck.json", "child-stop.json",
            }
            for entry in op.iterdir():
                if entry.name.split(".switch-", 1)[0] in transient:
                    entry.unlink()
            if not (DEV / "releases" / op.name).exists() and list(op.iterdir()) == [recovery]:
                recovery.unlink()
                op.rmdir()
            else:
                fd = os.open(op, os.O_DIRECTORY)
                try:
                    os.fsync(fd)
                finally:
                    os.close(fd)
    latest.unlink()
    fd = os.open(root, os.O_DIRECTORY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def status(request_id, owner):
    op = DEV / "switch-operations" / str(uuid.UUID(request_id))
    missing = {"operation_id": op.name, "status": "not_found", "accepted": False}

    def expired():
        try:
            # lstat preserves permission/I/O failures and dangling symlinks.
            op.lstat()
        except FileNotFoundError:
            return True
        return (op / ".recovery-only").exists()

    if expired():
        return missing
    request_file = op / "request.json"
    try:
        if not request_file.is_file():
            raise FileNotFoundError
        request = s.readjson(request_file)
    except (FileNotFoundError, NotADirectoryError):
        if expired():
            return missing
        raise s.Refuse("Incomplete operation admission; operator inspection required")
    s.need(request["owner"] == owner, "Operation owner mismatch")
    accepted = {
        "operation_id": op.name,
        "status": "accepted",
        "stage": "admission",
        "result_path": str(op / "result.json"),
    }

    def read_result():
        try:
            return s.readjson(op / "result.json")
        except FileNotFoundError:
            return missing if expired() else accepted

    result = read_result()
    if result["status"] not in TERMINAL and result is not missing:
        # A vanished worker is not success and must never cause automatic replay.
        with (DEV / "start.lock").open("a") as lock:
            try:
                s.fcntl.flock(lock, s.fcntl.LOCK_EX | s.fcntl.LOCK_NB)
            except BlockingIOError:
                return missing if expired() else result
            result = read_result()
            if result["status"] not in TERMINAL and result is not missing:
                result.update(
                    status="interrupted",
                    reason="Worker no longer holds lock; inspect preserved state before recovery",
                )
                write_state(op, result)
    return result


def health(proc, selected):
    deadline = time.monotonic() + 90
    while time.monotonic() < deadline:
        s.need(proc.poll() is None, "New server exited; inspect protected server log")
        try:
            s.need(
                s.get("/api/health").get("success") is True, "Health endpoint refused"
            )
            s.need(s.owns_port(proc.pid), "New process does not own configured port")
            s.need(s.identity(proc.pid)["cwd"] == str(DEV), "Launched cwd mismatch")
            s.need(
                s.digest(f"/proc/{proc.pid}/exe")
                == selected["manifest"]["files"]["server"],
                "Launched binary hash mismatch",
            )
            verify_release(selected)
            if "frontend" in selected:
                frontend.health(selected["frontend"])
            for name, digest in selected["manifest"]["assets"].items():
                if "frontend" not in selected and name.startswith("frontend/") and (
                    name == "frontend/index.html" or name.endswith((".js", ".css"))
                ):
                    s.need(
                        hashlib.sha256(
                            s.get_bytes("/" + name.removeprefix("frontend/"))
                        ).hexdigest()
                        == digest,
                        "Served frontend differs from bundle",
                    )
            return s.get("/api/info")["data"].get("build_info", {})
        except (ConnectionError, TimeoutError, s.urllib.error.URLError):
            time.sleep(0.2)
    raise s.Refuse("Health timeout")


def execute(op, request, config_path):
    a = argparse.Namespace(**request["arguments"])
    state = s.readjson(op / "result.json")

    def stage(name):
        state.update(status="running", stage=name)
        write_state(op, state)

    def interrupted(signum, frame):
        raise s.Refuse("Worker termination requested")

    signal.signal(signal.SIGTERM, interrupted)
    signal.signal(signal.SIGINT, interrupted)
    try:
        stage("preflight")
        channel_guard(a)
        inspect(a)
        expected = request.get("snapshot")
        s.need(snapshot() == expected, "Running instance changed after admission")
        stage("preflight")
        selected = initial_preflight(a, op, expected, stage)
        expected = request.get("snapshot")
        if expected:
            s.need(
                selected["snapshot"] == expected,
                "Running instance changed after admission",
            )
        s.save(op / "selection.json", selected)
        previous = current()
        verify_release(previous)
        selected = preserve(selected, op)
        sync_tree(P(selected["release"]))
        s.save(op / "launch-selection.json", selected)
        stage("stopping")
        s.need(snapshot() == expected, "Launch settings or running identity changed")
        verify_release(selected)
        verify_release(previous)
        channel_guard(a)
        s.idle(expected["identity"]["pid"])
        s.stop(expected["identity"], previous["manifest"]["files"]["server"], operation=op)
        stage("backup")
        s.stopped()
        (op / "settings").mkdir(mode=0o700)
        for name in ["launch.json", "current.json"]:
            shutil.copy2(DEV / name, op / "settings" / name)
        shutil.copytree(DEV / "switch", op / "settings/switch")
        manifest = s.backup_data(DEV / "data", op / "data")
        s.verify_tree(op / "data", manifest)
        s.save(op / "data-manifest.json", manifest)
        sync_tree(op)
        s.atomic(
            op / "backup-complete.json",
            json.dumps(
                {"manifest_sha256": s.digest(op / "data-manifest.json")}
            ).encode(),
        )
        stage("switching")
        s.stopped()
        s.need(
            s.digest(DEV / "launch.json") == expected["launch_hash"]
            and current() == previous,
            "Launch settings changed after backup",
        )
        verify_release(selected)
        s.atomic(DEV / "current.json", json.dumps(selected).encode())
        stage("starting")
        with (op / "server.log").open("xb") as log:
            proc = subprocess.Popen(
                ["/usr/bin/python3", str(DEV / "switch/launcher.py"), str(DEV)],
                cwd=DEV,
                env={"PATH": "/usr/local/bin:/usr/bin:/bin"},
                stdin=subprocess.DEVNULL,
                stdout=log,
                stderr=log,
                start_new_session=True,
            )
        s.save(op / "launch.json", {"pid": proc.pid})
        stage("health")
        info = health(proc, selected)
        with s.ro(DEV / "data/db.v2.sqlite") as db:
            s.need(
                db.execute("PRAGMA integrity_check").fetchall() == [("ok",)]
                and not db.execute("PRAGMA foreign_key_check").fetchall(),
                "Post-start DB integrity failure",
            )
        stage("retention")
        prune_success(op, previous, selected)
        state.update(
            status="succeeded",
            stage="complete",
            process=s.identity(proc.pid),
            build_info=info,
            checks={
                "health": True,
                "artifact_identity": True,
                "frontend_assets": True,
                "db_integrity": True,
                "auth0_ui_mcp": "not_verified",
            },
        )
    except BaseException as error:
        state.update(
            status="failed",
            reason=str(error) if isinstance(error, s.Refuse) else type(error).__name__,
        )
    finally:
        write_state(op, state)
    return state


def submit(a, config_path):
    args = {
        k: v
        for k, v in vars(a).items()
        if k
        not in [
            "instance",
            "snapshot_stdin",
            "asynchronous",
            "status",
            "dry_run",
            "request_id",
            "owner",
            "worker",
            "lock_fd",
            "admission_fd",
        ]
        and not (k == "require_execution_enabled" and not v)
        and not (k in ["stdio_project", "stdio_workspace", "stdio_port", "purpose"] and v is None)
    }
    request = {"owner": a.owner, "arguments": args}
    root = DEV / "switch-operations"
    root.mkdir(mode=0o700, exist_ok=True)
    op = root / str(uuid.UUID(a.request_id))
    if (op / "request.json").exists():
        s.need(
            {
                k: v
                for k, v in s.readjson(op / "request.json").items()
                if k != "snapshot"
            }
            == request,
            "Request ID reused with different input",
        )
        return status(a.request_id, a.owner)
    with (DEV / "start.lock").open("a") as lock:
        try:
            s.fcntl.flock(lock, s.fcntl.LOCK_EX | s.fcntl.LOCK_NB)
        except BlockingIOError:
            raise s.Refuse("Another switch or preview launch holds start.lock")
        if op.exists():
            s.need(not (op / ".recovery-only").exists(), "Request ID belongs to expired recovery data")
            s.need(
                {
                    k: v
                    for k, v in s.readjson(op / "request.json").items()
                    if k != "snapshot"
                }
                == request,
                "Request ID reused with different input",
            )
            return s.readjson(op / "result.json")
        request["snapshot"] = json.load(sys.stdin) if a.snapshot_stdin else snapshot()
        pending = root / (".pending-" + uuid.uuid4().hex)
        pending.mkdir(mode=0o700)
        state = {
            "operation_id": op.name,
            "status": "accepted",
            "stage": "accepted",
            "result_path": str(op / "result.json"),
        }
        try:
            s.atomic(pending / "request.json", (json.dumps(request) + "\n").encode())
            write_state(pending, state)
            retire_previous_receipt()
            # Publish the pointer first so a crash cannot leave an untracked receipt.
            s.atomic(root / ".latest-receipt", op.name.encode())
            os.rename(pending, op)
        finally:
            if pending.exists():
                shutil.rmtree(pending)
        directory = os.open(root, os.O_DIRECTORY)
        try:
            os.fsync(directory)
        finally:
            os.close(directory)
        if a.asynchronous:
            # A dedicated worker owns the ENTIRE transaction, not just server startup.
            # The lock descriptor is passed to that worker only (never the new server).
            admission_fd = os.pidfd_open(os.getpid())
            with (op / "worker.log").open("xb") as log:
                worker = subprocess.Popen(
                    [
                        sys.executable,
                        str(P(__file__).resolve()),
                        "--instance",
                        str(DEV),
                        "--worker",
                        op.name,
                        "--lock-fd",
                        str(lock.fileno()),
                        "--admission-fd",
                        str(admission_fd),
                    ],
                    stdin=subprocess.DEVNULL,
                    stdout=log,
                    stderr=log,
                    start_new_session=True,
                    pass_fds=(lock.fileno(), admission_fd),
                    env={"PATH": "/usr/local/bin:/usr/bin:/bin", "LANG": "C.UTF-8"},
                )
            os.close(admission_fd)
            state["worker_pid"] = worker.pid
            # Worker owns subsequent state writes. Do not overwrite its progress here.
            return state
        return execute(op, request, config_path)


def main():
    p = argparse.ArgumentParser(
        description="Switch externally tested embedded dev bundles. No automatic rollback."
    )
    p.add_argument(
        "--instance",
        default=str(P(__file__).resolve().parent.parent),
        help="Defaults to the instance containing this installed switch kit",
    )
    p.add_argument("--bundle")
    p.add_argument("--no-new-work", action="store_true")
    p.add_argument("--request-id")
    p.add_argument("--owner", default="operator")
    p.add_argument("--async", dest="asynchronous", action="store_true")
    p.add_argument("--require-execution-enabled", action="store_true", help=argparse.SUPPRESS)
    p.add_argument("--stdio-project", help=argparse.SUPPRESS)
    p.add_argument("--stdio-workspace", help=argparse.SUPPRESS)
    p.add_argument("--stdio-port", type=int, help=argparse.SUPPRESS)
    p.add_argument("--purpose", help=argparse.SUPPRESS)
    p.add_argument("--status", action="store_true")
    p.add_argument("--dry-run", action="store_true")
    p.add_argument("--snapshot-stdin", action="store_true", help=argparse.SUPPRESS)
    p.add_argument("--worker", help=argparse.SUPPRESS)
    p.add_argument("--lock-fd", type=int, help=argparse.SUPPRESS)
    p.add_argument("--admission-fd", type=int, help=argparse.SUPPRESS)
    a = p.parse_args()
    os.umask(0o077)
    config = configure(a.instance)
    if a.stdio_project is not None:
        s.need(a.owner == "operator" and not a.worker and not a.snapshot_stdin and not a.dry_run, "Invalid stdio invocation")
        channel_guard(a)
        a.owner = stdio_owner(a.stdio_project)
        if not a.status:
            s.need(a.asynchronous, "Stdio switch requires asynchronous execution")
    else:
        s.need(a.stdio_workspace is None and a.stdio_port is None, "Missing stdio project")
    if a.worker:
        s.need(
            a.lock_fd is not None
            and os.path.samefile(f"/proc/self/fd/{a.lock_fd}", DEV / "start.lock"),
            "Missing inherited switch lock",
        )
        s.fcntl.flock(a.lock_fd, s.fcntl.LOCK_EX | s.fcntl.LOCK_NB)
        s.need(
            a.admission_fd is not None
            and bool(select.select([a.admission_fd], [], [], 30)[0]),
            "Admission process did not exit",
        )
        os.close(a.admission_fd)
        op = DEV / "switch-operations" / str(uuid.UUID(a.worker))
        s.save(op / "worker.json", s.identity(os.getpid()))
        result = execute(op, s.readjson(op / "request.json"), config)
    elif a.status:
        result = status(a.request_id, a.owner)
    elif a.dry_run:
        s.need(a.bundle, "--bundle required")
        result = preflight(a, dry_run=True)
    else:
        s.need(a.bundle and a.request_id, "--bundle and --request-id required")
        result = submit(a, config)
    print(json.dumps(result), flush=True)
    return 2 if result.get("status") in {"failed", "interrupted"} else 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except Exception as error:
        print(
            json.dumps(
                {
                    "status": "refused",
                    "reason": (
                        str(error)
                        if isinstance(error, s.Refuse)
                        else type(error).__name__
                    ),
                }
            ),
            flush=True,
        )
        sys.exit(2)
