"""Linux isolation/fault tests. All processes, ports and DBs are test-owned."""

import argparse
import contextlib
import json
import hashlib
import shutil
import os
from pathlib import Path
import signal
import socket
import sqlite3
import subprocess
import sys
import tempfile
import time
import unittest
import urllib.request
import uuid
from unittest.mock import patch

import start_binary as engine
import start_support as support
import process_drain

HERE = Path(__file__).resolve().parent


class SwitchTest(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix="lvk-switch-")
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.instance = self.root / "instance"
        self.instance.mkdir()
        (self.instance / "data").mkdir()
        (self.instance / "data/config.json").write_text("{}")
        (self.instance / "data/access-internal.token").write_text(
            "fixture-private-token"
        )
        (self.instance / "data/auth-secret").write_text("fixture-auth-secret")
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            self.port = sock.getsockname()[1]
        self.config = self.instance / "launch.json"
        self.config.write_text(json.dumps({"environment": {}, "port": self.port}))
        self.config.chmod(0o600)
        shutil.copytree(
            HERE, self.instance / "switch", ignore=shutil.ignore_patterns("__pycache__")
        )
        # Production remains 30 seconds. Scale only this copied fixture kit.
        worker = self.instance / "switch/start_binary.py"
        text = worker.read_text()
        assert "BUSY_RECHECK_SECONDS = 30" in text
        worker.write_text(text.replace("BUSY_RECHECK_SECONDS = 30", "BUSY_RECHECK_SECONDS = 0.01"))
        self.db = self.instance / "data/db.v2.sqlite"
        with contextlib.closing(sqlite3.connect(self.db)) as db, db:
            for table, column in [
                ("agent_runs", "status"),
                ("agent_run_attempts", "status"),
                ("execution_processes", "status"),
                ("workflow_runs", "status"),
                ("workflow_attempts", "status"),
                ("agent_run_commands", "delivery_status"),
                ("orchestration_outbox", "delivery_status"),
                ("agent_process_registry", "registry_status"),
                ("integration_runs", "status"),
            ]:
                db.execute(f"CREATE TABLE {table}({column} TEXT)")
            db.executescript(
                'CREATE TABLE scheduled_tasks(enabled INTEGER); CREATE TABLE integration_reservations(id TEXT); CREATE TABLE workspaces(container_ref TEXT); CREATE TABLE user_data(value TEXT); INSERT INTO user_data VALUES("committed");'
            )
        self.builds = []
        for rev in [1, 2]:
            bundle = self.root / f"build-{rev}"
            bundle.mkdir()
            html = f"frontend-{rev}"
            assets = {
                "frontend/index.html": hashlib.sha256(html.encode()).hexdigest(),
                "sounds/fixture": "fixture",
                "scripts/fixture": "fixture",
            }
            payload = json.dumps({"embedded": True, "assets": assets})
            subprocess.run(
                [
                    "cc",
                    "-Wall",
                    "-Wextra",
                    f"-DREVISION={rev}",
                    "-DHTML=" + json.dumps(html),
                    "-DPAYLOAD=" + json.dumps(payload),
                    str(HERE / "fixture_server.c"),
                    "-l:libsqlite3.so.0",
                    "-o",
                    str(bundle / "server"),
                ],
                check=True,
                capture_output=True,
            )
            for name in ["agent-process-host", "vibe-kanban-mcp"]:
                shutil.copy2(bundle / "server", bundle / name)
            manifest = {
                "format": 1,
                "assets": assets,
                "files": {
                    name: support.digest(bundle / name) for name in engine.PAYLOAD
                },
            }
            (bundle / "bundle.json").write_text(json.dumps(manifest))
            self.builds.append({"bundle": str(bundle)})
        (self.instance / "releases").mkdir()
        self.write_run(self.builds[0])
        self.old = subprocess.Popen(
            [
                sys.executable,
                str(self.instance / "switch/launcher.py"),
                str(self.instance),
            ],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        self.wait_port()
        engine.configure(self.instance)

    def tearDown(self):
        # Do not signal raw PIDs from untrusted files. Record pidfds while processes
        # are known test children, or verify instance+exe before opening their handle.
        for op in (self.instance / "switch-operations").glob("*/result.json"):
            if not (op.parent / "request.json").exists():
                continue  # Synthetic historical receipts have no fixture worker.
            result = json.loads(op.read_text())
            if result["status"] not in engine.TERMINAL:
                self.fail("test left an active switch worker")
        for p in Path("/proc").iterdir():
            if not p.name.isdigit():
                continue
            try:
                exe = os.readlink(p / "exe")
                if exe.startswith(str(self.instance) + "/"):
                    fd = os.pidfd_open(int(p.name))
                    try:
                        if os.readlink(p / "exe") == exe:
                            signal.pidfd_send_signal(fd, signal.SIGTERM)
                    finally:
                        os.close(fd)
            except (ProcessLookupError, FileNotFoundError, PermissionError):
                pass
        self.old.wait(timeout=5)
        # Wait for all test-owned sockets to disappear before deleting fixture data.
        deadline = time.monotonic() + 5
        while support.listeners() and time.monotonic() < deadline:
            time.sleep(0.02)
        self.assertFalse(support.listeners())
        self.temp.cleanup()

    def write_run(self, selection, extra=None):
        bundle = Path(selection["bundle"])
        release = self.instance / "releases/initial"
        if not release.exists():
            shutil.copytree(bundle, release)
        manifest = json.loads((bundle / "bundle.json").read_text())
        (self.instance / "current.json").write_text(
            json.dumps({"release": str(release), "manifest": manifest})
        )
        env = {
            "PATH": "/usr/local/bin:/usr/bin:/bin",
            "FIXTURE_SECRET": "do-not-print-this",
        }
        env.update(extra or {})
        self.config.write_text(json.dumps({"port": self.port, "environment": env}))
        self.config.chmod(0o600)

    def wait_port(self):
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline:
            with socket.socket() as sock:
                if sock.connect_ex(("127.0.0.1", self.port)) == 0:
                    return
            self.assertIsNone(self.old.poll())
            time.sleep(0.02)
        self.fail("fixture did not listen")

    def remote_execution_setting(self, enabled, *, create=False):
        with contextlib.closing(sqlite3.connect(self.db)) as db, db:
            if create:
                db.execute("CREATE TABLE runtime_access_settings(id INTEGER PRIMARY KEY,settings TEXT)")
                db.execute("INSERT INTO runtime_access_settings VALUES(1,'{}')")
            db.execute("UPDATE runtime_access_settings SET settings=? WHERE id=1", (json.dumps({"execution_enabled": enabled}),))

    def test_runtime_guard_unsaved_and_saved_values(self):
        self.remote_execution_setting(True, create=True)
        a = self.args(require_execution_enabled=True)
        cases = [
            (None, True),
            ('{"execution_enabled":true}', True),
            ('{"execution_enabled":false}', False),
            ('{}', False),
            ('{"execution_enabled":"true"}', False),
            ('{"execution_enabled":1}', False),
            ('{"execution_enabled":null}', False),
            ('{bad json', False),
            ('null', False),
            ('[]', False),
        ]
        for saved, allowed in cases:
            with self.subTest(saved=saved):
                with contextlib.closing(sqlite3.connect(self.db)) as db, db:
                    db.execute("DELETE FROM runtime_access_settings")
                    if saved is not None:
                        db.execute("INSERT INTO runtime_access_settings VALUES(1,?)", (saved,))
                if allowed:
                    engine.channel_guard(a)
                else:
                    with self.assertRaises((support.Refuse, ValueError, AttributeError)):
                        engine.channel_guard(a)
                with contextlib.closing(sqlite3.connect(self.db)) as db:
                    self.assertEqual(db.execute("SELECT settings FROM runtime_access_settings").fetchall(), [] if saved is None else [(saved,)])

    def test_runtime_settings_read_failure_prevents_stop_without_retry(self):
        # No settings table: an actual SQLite read error must not become default ON.
        a = self.args(request_id=str(uuid.uuid4()), owner="remote-owner", asynchronous=False, require_execution_enabled=True)
        with patch.object(engine.time, "sleep") as sleep, patch.object(process_drain, "terminate") as drain, patch.object(support, "stop") as stop:
            result = engine.submit(a, self.config)
        self.assertEqual(result["status"], "failed", result)
        self.assertEqual(result["reason"], "OperationalError")
        self.assertFalse(any(call.args == (30,) for call in sleep.call_args_list))
        drain.assert_not_called()
        stop.assert_not_called()
        self.assertIsNone(self.old.poll())

    def test_remote_execution_disabled_is_not_busy(self):
        self.remote_execution_setting(False, create=True)
        a = self.args(request_id=str(uuid.uuid4()), owner="remote-owner", asynchronous=False, require_execution_enabled=True)
        with patch.object(engine.time, "sleep") as sleep, patch.object(process_drain, "terminate") as drain, patch.object(support, "stop") as stop:
            result = engine.submit(a, self.config)
        self.assertEqual(result["status"], "failed", result)
        self.assertEqual(result["reason"], "Program execution disabled")
        self.assertFalse(any(call.args == (30,) for call in sleep.call_args_list))
        drain.assert_not_called()
        stop.assert_not_called()
        self.assertIsNone(self.old.poll())

    def test_remote_execution_revoked_during_busy_wait(self):
        self.check_runtime_revocation_during_busy_wait(unsaved=False)

    def test_unsaved_runtime_revoked_during_busy_wait(self):
        self.check_runtime_revocation_during_busy_wait(unsaved=True)

    def check_runtime_revocation_during_busy_wait(self, *, unsaved):
        self.remote_execution_setting(True, create=True)
        if unsaved:
            with contextlib.closing(sqlite3.connect(self.db)) as db, db:
                db.execute("DELETE FROM runtime_access_settings")
        a = self.args(request_id=str(uuid.uuid4()), owner="remote-owner", asynchronous=False, require_execution_enabled=True)
        real_idle = support.idle
        calls = 0
        def idle(pid, **kwargs):
            nonlocal calls
            calls += 1
            if calls == 1:
                raise support.Busy("requesting Run settling")
            return real_idle(pid, **kwargs)
        real_sleep = time.sleep
        def wait(seconds):
            if seconds == 30:
                if unsaved:
                    with contextlib.closing(sqlite3.connect(self.db)) as db, db:
                        db.execute("INSERT INTO runtime_access_settings VALUES(1,?)", ('{"execution_enabled":false}',))
                else:
                    self.remote_execution_setting(False)
            else:
                real_sleep(seconds)
        with patch.object(support, "idle", side_effect=idle), patch.object(engine.time, "sleep", side_effect=wait) as sleep, patch.object(process_drain, "terminate", wraps=process_drain.terminate) as drain, patch.object(support, "stop") as stop:
            result = engine.submit(a, self.config)
        self.assertEqual(result["status"], "failed", result)
        self.assertEqual(result["stage"], "preflight", result)
        self.assertEqual(result["reason"], "Program execution disabled")
        self.assertEqual(sum(call.args == (30,) for call in sleep.call_args_list), 1)
        drain.assert_not_called()
        stop.assert_not_called()
        self.assertIsNone(self.old.poll())
        request = json.loads((Path(result["result_path"]).parent / "request.json").read_text())
        self.assertTrue(request["arguments"]["require_execution_enabled"])

    def test_remote_execution_revoked_immediately_before_stop(self):
        self.remote_execution_setting(True, create=True)
        a = self.args(request_id=str(uuid.uuid4()), owner="remote-owner", asynchronous=False, require_execution_enabled=True)
        real_preserve = engine.preserve
        def preserve(*args):
            selected = real_preserve(*args)
            self.remote_execution_setting(False)
            return selected
        with patch.object(engine, "preserve", side_effect=preserve), patch.object(engine.time, "sleep") as sleep, patch.object(support, "stop") as stop:
            result = engine.submit(a, self.config)
        self.assertEqual(result["status"], "failed", result)
        self.assertEqual(result["stage"], "stopping", result)
        self.assertEqual(result["reason"], "Program execution disabled")
        self.assertFalse(any(call.args == (30,) for call in sleep.call_args_list))
        stop.assert_not_called()
        self.assertIsNone(self.old.poll())

    def test_busy_recheck_drains_once_and_does_not_retry_later_failure(self):
        a = self.args(request_id=str(uuid.uuid4()), owner="operator", asynchronous=False)
        real_preflight = engine.preflight
        calls = 0
        def preflight(*args, **kwargs):
            nonlocal calls
            calls += 1
            if calls == 1:
                raise support.Busy("requesting worker settling")
            return real_preflight(*args, **kwargs)
        with patch.object(engine, "preflight", side_effect=preflight), patch.object(engine.time, "sleep") as sleep, patch.object(process_drain, "terminate", wraps=process_drain.terminate) as drain, patch.object(engine, "preserve", side_effect=support.Refuse("copy hash changed")) as preserve, patch.object(support, "stop") as stop:
            result = engine.submit(a, self.config)
        self.assertEqual(result["status"], "failed", result)
        self.assertEqual(result["reason"], "copy hash changed")
        self.assertEqual(calls, 2)
        sleep.assert_called_once_with(30)
        self.assertEqual(drain.call_count, 0)
        preserve.assert_called_once()
        stop.assert_not_called()
        self.assertIsNone(self.old.poll())

    def test_busy_retry_stops_once_and_never_retries_backup(self):
        a = self.args(request_id=str(uuid.uuid4()), owner="operator", asynchronous=False)
        real_preflight = engine.preflight
        calls = 0
        def preflight(*args, **kwargs):
            nonlocal calls
            calls += 1
            if calls == 1:
                raise support.Busy("worker settling")
            return real_preflight(*args, **kwargs)
        real_sleep = time.sleep
        def sleep(seconds):
            if seconds != 30: real_sleep(seconds)
        with patch.object(engine, "preflight", side_effect=preflight), patch.object(engine.time, "sleep", side_effect=sleep) as wait, patch.object(process_drain, "terminate", wraps=process_drain.terminate) as drain, patch.object(support, "stop", wraps=support.stop) as stop, patch.object(support, "backup_data", side_effect=support.Refuse("backup failed")) as backup:
            result = engine.submit(a, self.config)
        self.assertEqual(result["stage"], "backup", result)
        self.assertEqual(calls, 2)
        self.assertEqual(drain.call_count, 1)
        self.assertEqual(stop.call_count, 1)
        backup.assert_called_once()
        self.assertEqual(sum(c.args == (30,) for c in wait.call_args_list), 1)

    def test_busy_settles_then_real_switch_succeeds(self):
        self.old.terminate()
        self.old.wait(timeout=5)
        self.write_run(self.builds[0], {"FIXTURE_CHILD": "1"})
        self.old = subprocess.Popen([sys.executable, str(self.instance / "switch/launcher.py"), str(self.instance)], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        self.wait_port()
        children = support.descendants(self.old.pid)
        self.assertTrue(children)
        handles = [(pid, os.pidfd_open(pid), support.identity(pid)) for pid in children]
        a = self.args(request_id=str(uuid.uuid4()), owner="operator", asynchronous=False)
        real_sleep = time.sleep
        def sleep(seconds):
            if seconds == 30:
                # Simulate the requesting Run settling during the production wait.
                for pid, fd, identity in handles:
                    self.assertEqual(support.identity(pid), identity)
                    signal.pidfd_send_signal(fd, signal.SIGTERM)
                    self.assertTrue(support.select.select([fd], [], [], 5)[0])
            else:
                real_sleep(seconds)
        try:
            with patch.object(engine.time, "sleep", side_effect=sleep) as wait, patch.object(process_drain, "terminate", wraps=process_drain.terminate) as drain, patch.object(support, "stop", wraps=support.stop) as stop:
                result = engine.submit(a, self.config)
        finally:
            for _, fd, _ in handles: os.close(fd)
        self.assertEqual(result["status"], "succeeded", result)
        self.assertEqual(sum(c.args == (30,) for c in wait.call_args_list), 0)
        self.assertEqual(drain.call_count, 1)
        self.assertEqual(stop.call_count, 1)

    def test_new_work_at_final_guard_is_not_retried_or_stopped(self):
        a = self.args(request_id=str(uuid.uuid4()), owner="operator", asynchronous=False)
        calls = 0
        def idle(pid, **kwargs):
            nonlocal calls
            calls += 1
            if calls in (1, 3): raise support.Busy("new child")
        with patch.object(support, "idle", side_effect=idle), patch.object(engine.time, "sleep") as sleep, patch.object(process_drain, "terminate", wraps=process_drain.terminate) as drain, patch.object(support, "stop") as stop:
            result = engine.submit(a, self.config)
        self.assertEqual(result["status"], "failed", result)
        self.assertEqual(result["stage"], "stopping", result)
        self.assertEqual(calls, 3)
        self.assertEqual(sum(c.args == (30,) for c in sleep.call_args_list), 1)
        self.assertEqual(drain.call_count, 0)
        stop.assert_not_called()
        self.assertIsNone(self.old.poll())

    def args(self, revision=1, **extra):
        values = dict(self.builds[revision], no_new_work=True, snapshot_stdin=False)
        values.update(extra)
        return argparse.Namespace(**values)

    def cli(self, revision=1, request=None, extra=()):
        command = [
            sys.executable,
            str(self.instance / "switch/start_binary.py"),
            "--instance",
            str(self.instance),
            "--request-id",
            request or str(uuid.uuid4()),
            "--no-new-work",
        ]
        for k, v in self.builds[revision].items():
            command.extend(["--" + k.replace("_", "-"), v])
        return command + list(extra)

    def run_cli(self, command):
        result = subprocess.run(command, text=True, capture_output=True, timeout=20)
        self.assertNotIn("do-not-print-this", result.stdout + result.stderr)
        self.assertNotIn("fixture-private-token", result.stdout + result.stderr)
        return json.loads(result.stdout)

    def settle(self, request):
        deadline = time.monotonic() + 20
        while time.monotonic() < deadline:
            state = engine.status(request, "operator")
            if state["status"] in engine.TERMINAL:
                return state
            time.sleep(0.05)
        self.fail("worker did not settle")

    def test_copied_bundle_survives_hidden_build_sources(self):
        original = engine.preserve
        for revision in [0, 1]:
            request = str(uuid.uuid4())
            op = self.instance / "switch-operations" / request
            op.mkdir(parents=True)
            args = self.args(revision)
            support.save(op / "result.json", {"status": "accepted"})
            request_data = {"arguments": vars(args), "snapshot": engine.snapshot()}
            support.save(op / "request.json", request_data)

            def hidden(selected, operation):
                copied = original(selected, operation)
                Path(selected["bundle"]).rename(Path(selected["bundle"] + "-hidden"))
                return copied

            with patch.object(engine, "preserve", side_effect=hidden):
                result = engine.execute(op, request_data, self.config)
            self.assertEqual(result["status"], "succeeded", result)
            self.assertEqual(
                support.get_bytes("/index.html"), f"frontend-{revision + 1}".encode()
            )
        self.assertEqual(len(list((self.instance / "releases").iterdir())), 2)
        self.assertEqual(
            len(list((self.instance / "switch-operations").glob("*/data"))), 1
        )

    def test_failed_copy_does_not_block_independent_asynchronous_request(self):
        original = engine.shutil.copy2

        def corrupt(source, dest, *args, **kwargs):
            result = original(source, dest, *args, **kwargs)
            if Path(dest).name == "agent-process-host":
                Path(dest).write_bytes(b"corrupt")
            return result

        request = str(uuid.uuid4())
        args = self.args(request_id=request, owner="operator", asynchronous=False)
        with patch.object(engine.shutil, "copy2", side_effect=corrupt):
            result = engine.submit(args, self.config)
        self.assertEqual(result["status"], "failed", result)
        self.assertEqual(result["reason"], "Candidate changed while copying")
        self.assertIsNone(self.old.poll())
        failed_receipt = Path(result["result_path"])
        self.assertEqual(self.run_cli(self.cli(request=request)), result)

        fresh = str(uuid.uuid4())
        admitted = self.run_cli(self.cli(request=fresh, extra=["--async"]))
        self.assertEqual(admitted["status"], "accepted", admitted)
        completed = self.settle(fresh)
        self.assertEqual(completed["status"], "succeeded", completed)
        self.assertFalse(failed_receipt.exists())
        self.assertFalse((failed_receipt.parent / "request.json").exists())
        self.assertEqual(engine.status(request, "operator")["status"], "not_found")
        self.assertEqual(self.run_cli(self.cli(request=request))["status"], "refused")
        self.assertEqual((self.instance / "releases" / request / "agent-process-host").read_bytes(), b"corrupt")

    def test_async_failure_reason_lasts_until_the_next_admission(self):
        host = Path(self.builds[1]["bundle"]) / "agent-process-host"
        original = host.read_bytes()
        host.write_bytes(b"invalid")
        request = str(uuid.uuid4())
        failed_command = self.cli(request=request, extra=["--async"])
        self.assertEqual(self.run_cli(failed_command)["status"], "accepted")
        failed = self.settle(request)
        self.assertEqual(failed["status"], "failed", failed)
        status_command = [
            sys.executable, str(self.instance / "switch/start_binary.py"),
            "--status", "--request-id", request,
        ]
        self.assertEqual(self.run_cli(status_command)["reason"], "Bundle executable hash mismatch")
        self.assertEqual(self.run_cli(failed_command), failed)
        with (self.instance / "start.lock").open("a") as lock:
            support.fcntl.flock(lock, support.fcntl.LOCK_EX | support.fcntl.LOCK_NB)
            self.assertEqual(self.run_cli(self.cli())["status"], "refused")
        self.assertEqual(self.run_cli(status_command), failed)

        host.write_bytes(original)
        fresh = str(uuid.uuid4())
        self.assertEqual(self.run_cli(self.cli(request=fresh, extra=["--async"]))["status"], "accepted")
        self.assertEqual(self.run_cli(status_command)["status"], "not_found")
        self.assertFalse(Path(failed["result_path"]).parent.exists())
        self.assertEqual(self.settle(fresh)["status"], "succeeded")

    def test_later_success_keeps_failed_backup_and_release(self):
        request = str(uuid.uuid4())
        args = self.args(request_id=request, owner="operator", asynchronous=False)
        with patch.object(engine, "health", side_effect=support.Refuse("Injected health failure")):
            failed = engine.submit(args, self.config)
        self.assertEqual(failed["status"], "failed", failed)
        self.assertEqual(failed["stage"], "health")
        op = Path(failed["result_path"]).parent
        release = self.instance / "releases" / request
        saved = {name: value for name, value in support.tree_manifest(op).items()
                 if name.startswith(("data/", "settings/")) or name in (
                     "backup-complete.json", "data-manifest.json", "launch-selection.json",
                     "launch.json", "server.log",
                 )}
        self.assertIn("backup-complete.json", saved)
        self.assertIn("data/db.v2.sqlite", saved)
        candidate = support.tree_manifest(release)
        self.assertIn("server", candidate)

        successes = []
        for revision in [0, 1]:
            result = self.run_cli(self.cli(revision))
            self.assertEqual(result["status"], "succeeded", result)
            successes.append(result)
        self.assertEqual(engine.status(successes[0]["operation_id"], "operator"), successes[0])
        remaining = support.tree_manifest(op)
        self.assertEqual(remaining.keys(), {*saved, ".recovery-only"})
        self.assertEqual({name: remaining[name] for name in saved}, saved)
        self.assertEqual(support.tree_manifest(release), candidate)
        self.assertTrue((self.instance / "releases/initial/server").is_file())
        self.assertEqual(engine.status(request, "operator")["status"], "not_found")

    def test_manifest_claim_cannot_prove_embedded_payload(self):
        bundle = Path(self.builds[1]["bundle"])
        m = json.loads((bundle / "bundle.json").read_text())
        m["assets"]["frontend/index.html"] = "untrue"
        (bundle / "bundle.json").write_text(json.dumps(m))
        result = self.run_cli(self.cli())
        self.assertEqual(result["status"], "failed", result)
        self.assertIsNone(self.old.poll())

    def test_snapshot_mismatch_is_pre_stop_failure(self):
        request = str(uuid.uuid4())
        snapshot = engine.snapshot()
        snapshot["identity"]["start"] = "not-self"
        result = subprocess.run(
            self.cli(request=request, extra=["--async", "--snapshot-stdin"]),
            input=json.dumps(snapshot),
            capture_output=True,
            text=True,
            timeout=5,
        )
        self.assertEqual(result.returncode, 0, result.stdout)
        state = self.settle(request)
        self.assertEqual(state["status"], "failed", state)
        self.assertIsNone(self.old.poll())

    def test_previous_backup_survives_failed_next_backup(self):
        first = self.run_cli(self.cli(0))
        self.assertEqual(first["status"], "succeeded", first)
        backup = Path(first["result_path"]).parent / "data"
        manifest = support.tree_manifest(backup)
        op = self.instance / "switch-operations" / str(uuid.uuid4())
        op.mkdir()
        support.save(op / "result.json", {"status": "accepted"})
        request = {"arguments": vars(self.args()), "snapshot": engine.snapshot()}
        with patch.object(support, "backup_data", side_effect=OSError("private")):
            result = engine.execute(op, request, self.config)
        self.assertEqual(result["stage"], "backup", result)
        self.assertEqual(support.tree_manifest(backup), manifest)
        self.assertEqual(len(list((self.instance / "releases").iterdir())), 3)

    def test_installed_cli_resolves_instance_without_duplicate_input(self):
        command = self.cli()
        command[1] = str(self.instance / "switch/start_binary.py")
        index = command.index("--instance")
        del command[index : index + 2]
        result = self.run_cli(command + ["--dry-run"])
        self.assertEqual(result["snapshot"]["instance"], str(self.instance))
        self.assertIsNone(self.old.poll())

    def test_two_artifacts_and_server_owned_migration(self):
        for revision in [0, 1]:
            state = self.run_cli(self.cli(revision))
            self.assertEqual(state["status"], "succeeded", state)
            op = Path(state["result_path"]).parent
            self.assertEqual(
                (op / "data/auth-secret").read_text(), "fixture-auth-secret"
            )
            self.assertEqual(
                (self.instance / "data/auth-secret").read_text(), "fixture-auth-secret"
            )
            self.assertFalse((op / "data/builds").exists())
            self.assertFalse((op / "data/runtime").exists())
            self.assertEqual(len(list((self.instance / "releases").iterdir())), 2)
            self.assertEqual(state["checks"]["auth0_ui_mcp"], "not_verified")
            with contextlib.closing(
                sqlite3.connect(op / "data/db.v2.sqlite")
            ) as db, db:
                self.assertEqual(db.execute("PRAGMA user_version").fetchone()[0], 0)
        with contextlib.closing(sqlite3.connect(self.db)) as db, db:
            self.assertEqual(db.execute("PRAGMA user_version").fetchone()[0], 2)

    def test_async_duplicate_and_caller_exit(self):
        request = str(uuid.uuid4())
        command = self.cli(request=request, extra=["--async"])
        state = self.run_cli(command)
        self.assertEqual(state["operation_id"], request)
        state = self.settle(request)
        self.assertEqual(state["status"], "succeeded", state)
        repeated = self.run_cli(command)
        self.assertEqual(repeated["operation_id"], request)
        self.assertEqual(repeated["process"], state["process"])
        changed = self.run_cli(self.cli(0, request=request, extra=["--async"]))
        self.assertEqual(changed["status"], "refused")
        with self.assertRaises(support.Refuse):
            engine.status(request, "someone-else")

    def test_requester_sigkill_does_not_kill_transaction(self):
        request = str(uuid.uuid4())
        command = self.cli(request=request, extra=["--async"])
        receipt = self.root / "admission.json"
        script = (
            "import subprocess,pathlib,time; r=subprocess.run("
            + repr(command)
            + ",capture_output=True,check=True); pathlib.Path("
            + repr(str(receipt))
            + ").write_bytes(r.stdout); time.sleep(30)"
        )
        caller = subprocess.Popen([sys.executable, "-c", script])
        try:
            deadline = time.monotonic() + 5
            while not receipt.exists() and time.monotonic() < deadline:
                time.sleep(0.01)
            self.assertTrue(receipt.exists())
            caller.kill()
            caller.wait(timeout=5)
            state = self.settle(request)
            self.assertEqual(state["status"], "succeeded", state)
            self.assertEqual(
                engine.status(request, "operator")["operation_id"], request
            )
        finally:
            if caller.poll() is None:
                caller.kill()
                caller.wait()

    def test_worker_sigkill_is_durable_interrupted_without_replay(self):
        request = str(uuid.uuid4())
        state = self.run_cli(self.cli(request=request, extra=["--async"]))
        fd = os.pidfd_open(state["worker_pid"])
        try:
            signal.pidfd_send_signal(fd, signal.SIGKILL)
        finally:
            os.close(fd)
        result = self.settle(request)
        self.assertEqual(result["status"], "interrupted")
        repeated = self.run_cli(self.cli(request=request, extra=["--async"]))
        self.assertEqual(repeated["status"], "interrupted")
        self.assertIsNone(self.old.poll())
        receipt = Path(result["result_path"])
        fresh = self.run_cli(self.cli())
        self.assertEqual(fresh["status"], "succeeded", fresh)
        self.assertFalse(receipt.exists())
        self.assertEqual(engine.status(request, "operator")["status"], "not_found")

    def test_stop_rejects_changed_process_identity(self):
        want = engine.observation()
        want["start"] = "wrong"
        with self.assertRaises(support.Refuse):
            support.stop(
                want, support.digest(str(self.instance / "releases/initial/server"))
            )
        self.assertIsNone(self.old.poll())

    def test_missing_status_has_no_filesystem_side_effects(self):
        request = str(uuid.uuid4())
        expected = {"operation_id": request, "status": "not_found", "accepted": False}
        self.assertEqual(engine.status(request, "operator"), expected)
        self.assertFalse((self.instance / "switch-operations").exists())
        self.assertFalse((self.instance / "start.lock").exists())
        root = self.instance / "switch-operations"
        root.mkdir()
        self.assertEqual(engine.status(request, "operator"), expected)
        self.assertEqual(list(root.iterdir()), [])
        self.assertFalse((self.instance / "start.lock").exists())

    def test_existing_damaged_status_is_never_not_found(self):
        root = self.instance / "switch-operations"
        root.mkdir()
        for damage in ("empty", "corrupt", "file", "dangling"):
            with self.subTest(damage=damage):
                request = str(uuid.uuid4())
                op = root / request
                if damage == "file":
                    op.write_text("not a directory")
                elif damage == "dangling":
                    op.symlink_to(self.root / "missing-target", target_is_directory=True)
                else:
                    op.mkdir()
                    if damage == "corrupt":
                        (op / "request.json").write_text("{bad json")
                with self.assertRaises((support.Refuse, ValueError)):
                    engine.status(request, "operator")
                self.assertFalse((self.instance / "start.lock").exists())
                if op.is_dir():
                    self.assertFalse((op / "result.json").exists())

    def test_status_permission_or_io_failure_is_not_not_found(self):
        request = str(uuid.uuid4())
        for error in (PermissionError("inspection denied"), OSError("inspection failed")):
            with self.subTest(error=type(error).__name__):
                with patch.object(Path, "lstat", side_effect=error):
                    with self.assertRaises(type(error)):
                        engine.status(request, "operator")
                self.assertFalse((self.instance / "switch-operations").exists())
                self.assertFalse((self.instance / "start.lock").exists())

    def test_status_receipts_owner_and_corruption_are_read_only(self):
        request = str(uuid.uuid4())
        op = self.instance / "switch-operations" / request
        op.mkdir(parents=True)
        request_file = op / "request.json"
        result_file = op / "result.json"
        request_file.write_text(json.dumps({"owner": "operator", "arguments": {}}))
        terminal = {"operation_id": request, "status": "failed", "stage": "fixture"}
        result_file.write_text(json.dumps(terminal))
        before = (request_file.read_bytes(), result_file.read_bytes())
        with self.assertRaises(support.Refuse):
            engine.status(request, "other-owner")
        self.assertEqual(engine.status(request, "operator"), terminal)
        self.assertEqual((request_file.read_bytes(), result_file.read_bytes()), before)
        self.assertFalse((self.instance / "start.lock").exists())
        result_file.write_text("{bad json")
        try:
            with self.assertRaises(ValueError):
                engine.status(request, "operator")
            self.assertEqual(result_file.read_text(), "{bad json")
            self.assertFalse((self.instance / "start.lock").exists())
        finally:
            result_file.write_text(json.dumps(terminal))
        # A genuine held admission remains accepted and its receipt is untouched.
        with (self.instance / "start.lock").open("a") as lock:
            support.fcntl.flock(lock, support.fcntl.LOCK_EX | support.fcntl.LOCK_NB)
            accepted = {"operation_id": request, "status": "accepted", "stage": "admission"}
            result_file.write_text(json.dumps(accepted))
            before = (request_file.read_bytes(), result_file.read_bytes())
            try:
                self.assertEqual(engine.status(request, "operator"), accepted)
                self.assertEqual((request_file.read_bytes(), result_file.read_bytes()), before)
            finally:
                result_file.write_text(json.dumps(terminal))

    def test_incomplete_admission_is_not_replayed(self):
        request = str(uuid.uuid4())
        op = self.instance / "switch-operations" / request
        op.mkdir(parents=True)
        # Simulate a crash after publishing request but before writing result. Older
        # or manually damaged records are treated as interrupted, never restarted.
        command = self.cli(request=request)
        args = vars(self.args())

        support.save(op / "request.json", {"owner": "operator", "arguments": args})
        result = engine.status(request, "operator")
        self.assertEqual(result["status"], "interrupted")
        self.assertIsNone(self.old.poll())

    def test_mcp_driver_termination_cleans_owned_server(self):
        directory = self.root / "driver"
        directory.mkdir()
        driver = subprocess.Popen(
            [sys.executable, str(HERE / "mcp_fixture.py"), str(directory)],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.PIPE,
            text=True,
        )
        try:
            deadline = time.monotonic() + 10
            while (
                not (directory / "fixture.json").exists()
                and time.monotonic() < deadline
            ):
                time.sleep(0.02)
            metadata = json.loads((directory / "fixture.json").read_text())
            instance = Path(metadata["instance"])
            driver.terminate()
            _, error = driver.communicate(timeout=20)
            self.assertEqual(driver.returncode, 0, error)
            self.assertFalse(instance.exists())
            for p in Path("/proc").iterdir():
                if not p.name.isdigit():
                    continue
                try:
                    self.assertFalse(
                        os.readlink(p / "exe").startswith(str(instance) + "/")
                    )
                except FileNotFoundError:
                    pass
        finally:
            if driver.poll() is None:
                driver.terminate()
                driver.wait(timeout=180)

    def test_pid_mismatch_does_not_stop_unrelated(self):
        innocent = subprocess.Popen(["sleep", "30"])
        try:
            (self.instance / "server.pid").write_text(str(innocent.pid))
            result = self.run_cli(self.cli())
            self.assertEqual(result["status"], "refused")
            self.assertIsNone(innocent.poll())
            self.assertIsNone(self.old.poll())
        finally:
            innocent.terminate()
            innocent.wait()

    def add_stale_history(self):
        # Deliberately unresolved logical history, with no live process attached.
        # Even stale 'running' text is not proof of a currently executing process.
        with contextlib.closing(sqlite3.connect(self.db)) as db, db:
            db.executescript("""
                INSERT INTO agent_runs VALUES('audit_failed'),('running');
                INSERT INTO agent_run_attempts VALUES('audit_failed'),('running');
                INSERT INTO agent_process_registry VALUES('reserved');
                INSERT INTO integration_runs VALUES('blocked');
                INSERT INTO integration_reservations VALUES('logical-reservation');
                INSERT INTO agent_run_commands VALUES('pending');
                INSERT INTO orchestration_outbox VALUES('pending');
                INSERT INTO scheduled_tasks VALUES(1);
            """)

    def test_stale_history_does_not_gate_cutover_or_get_rewritten(self):
        self.add_stale_history()
        state = self.run_cli(self.cli())
        self.assertEqual(state["status"], "succeeded", state)
        with contextlib.closing(sqlite3.connect(self.db)) as db:
            self.assertEqual(
                db.execute(
                    "SELECT registry_status FROM agent_process_registry"
                ).fetchall(),
                [("reserved",)],
            )
            self.assertEqual(
                db.execute("SELECT status FROM integration_runs").fetchall(),
                [("blocked",)],
            )
            self.assertEqual(
                db.execute("SELECT delivery_status FROM agent_run_commands").fetchall(),
                [("pending",)],
            )

    def test_current_instance_process_blocks_even_with_terminal_history(self):
        with contextlib.closing(sqlite3.connect(self.db)) as db, db:
            db.execute("INSERT INTO agent_runs VALUES('succeeded')")
        current = subprocess.Popen(
            ["sleep", "30"],
            env={**os.environ, "LVK_INSTANCE_DIR": str(self.instance)},
            start_new_session=True,
        )
        try:
            dry_command = self.cli()
            dry_command.remove("--no-new-work")
            result = self.run_cli(dry_command + ["--dry-run"])
            self.assertTrue(any("Other instance process remains" in warning for warning in result["warnings"]), result)
            self.assertFalse((self.instance / "switch-operations").exists())
            self.assertFalse((self.instance / "start.lock").exists())
            result = self.run_cli(self.cli())
            self.assertEqual(result["status"], "failed", result)
            self.assertIn("Other instance process remains", result["reason"])
            self.assertIsNone(self.old.poll())
            self.assertIsNone(current.poll())
        finally:
            current.terminate()
            current.wait()

    def test_external_data_user_blocks_with_stale_history(self):
        self.add_stale_history()
        env = {k: v for k, v in os.environ.items() if k != "LVK_INSTANCE_DIR"}
        reader = subprocess.Popen(
            [
                sys.executable,
                "-c",
                "import sys,time; f=open(sys.argv[1],'rb'); print('ready',flush=True); time.sleep(30)",
                str(self.db),
            ],
            env=env,
            stdout=subprocess.PIPE,
            text=True,
        )
        try:
            self.assertEqual(reader.stdout.readline().strip(), "ready")
            result = self.run_cli(self.cli())
            self.assertEqual(result["status"], "failed", result)
            self.assertIn("data reader/writer", result["reason"])
            self.assertIsNone(self.old.poll())
        finally:
            reader.terminate()
            reader.wait()
            reader.stdout.close()

    def test_server_child_without_data_fd_is_stopped(self):
        self.old.terminate()
        self.old.wait()
        self.write_run(self.builds[0], {"FIXTURE_CHILD": "1"})
        self.old = subprocess.Popen(
            [
                sys.executable,
                str(self.instance / "switch/launcher.py"),
                str(self.instance),
            ],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        self.wait_port()
        result = self.run_cli(self.cli())
        self.assertEqual(result["status"], "succeeded", result)
        self.assertIsNotNone(self.old.poll())

    def test_env_clear_children_grandchildren_and_separate_groups_are_stopped(self):
        self.old.terminate()
        self.old.wait(timeout=5)
        self.write_run(self.builds[0], {"FIXTURE_CHILD": "env-clear-tree"})
        self.old = subprocess.Popen([sys.executable, str(self.instance / "switch/launcher.py"), str(self.instance)], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        self.wait_port()
        deadline = time.monotonic() + 5
        while len(support.descendants(self.old.pid)) < 2:
            self.assertLess(time.monotonic(), deadline)
            time.sleep(.01)
        children = support.descendants(self.old.pid)
        while any(support.process_files(Path(f"/proc/{p}"))[0] for p in children):
            self.assertLess(time.monotonic(), deadline)
            time.sleep(.01)
        self.assertTrue(all(process_drain.processes()[p]["group"] != os.getpgid(self.old.pid) for p in children))
        before = support.tree_manifest(self.instance / "data")
        dry = self.run_cli(self.cli() + ["--dry-run"])
        self.assertEqual(set(dry["stop_plan"]["targets"]), children, dry)
        self.assertEqual(dry["warnings"], [])
        self.assertEqual(support.tree_manifest(self.instance / "data"), before)
        self.assertTrue(children <= support.descendants(self.old.pid))
        result = self.run_cli(self.cli())
        self.assertEqual(result["status"], "succeeded", result)
        rows = process_drain.processes()
        self.assertFalse(any(rows.get(p, {}).get("state", "Z") != "Z" for p in children))
        audit = json.loads((Path(result["result_path"]).parent / "child-stop.json").read_text())
        self.assertEqual(set(map(int, audit["processes"])), children)

    def test_managed_preview_tree_stays_reachable_during_and_after_cutover(self):
        preview = self.instance / "runtime/preview"
        (preview / "data").mkdir(parents=True)
        (preview / "data/auth-marker").write_text("independent preview")
        self.write_run(self.builds[0], {
            "FIXTURE_CHILD": "1",
            "FIXTURE_PREVIEW": str(preview),
            "FIXTURE_PREVIEW_SCRIPT": str(HERE / "fixture_preview.py"),
        })
        self.restart_old()
        deadline = time.monotonic() + 5
        while not (preview / "ready.json").exists():
            self.assertLess(time.monotonic(), deadline)
            time.sleep(.01)
        ready = support.readjson(preview / "ready.json")
        preserved = {ready["launcher"], ready["listener"]}
        rows = process_drain.processes()
        self.assertEqual(rows[ready["launcher"]]["parent"], self.old.pid)
        self.assertEqual(rows[ready["listener"]]["parent"], ready["launcher"])
        self.assertEqual(rows[ready["listener"]]["group"], ready["launcher"])
        self.assertFalse(support.process_files(Path(f'/proc/{ready["listener"]}'))[0])
        owner_workers = support.descendants(self.old.pid) - preserved
        self.assertTrue(owner_workers)
        fd = os.pidfd_open(ready["launcher"])
        try:
            url = f'http://127.0.0.1:{ready["port"]}/'
            def assert_reachable():
                with urllib.request.urlopen(url, timeout=2) as response:
                    self.assertEqual(response.read(), b"independent preview")
            assert_reachable()
            dry = self.run_cli(self.cli() + ["--dry-run"])
            self.assertEqual(dry["stop_plan"], {"targets": sorted(owner_workers), "excluded": sorted(preserved)})
            self.assertEqual(dry["warnings"], [])
            self.assertFalse((self.instance / "switch-operations").exists())

            registry = self.instance / "data/runtime/agent-process-registry.json"
            original_registry = registry.read_bytes()
            stale = json.loads(original_registry)
            stale["processes"][0]["devserver_start"] = "obsolete:0"
            registry.write_text(json.dumps(stale))
            try:
                unsafe_dry = self.run_cli(self.cli() + ["--dry-run"])
                self.assertEqual(unsafe_dry["status"], "validated", unsafe_dry)
                self.assertIn("confirmed managed launcher", unsafe_dry["warnings"][0])
                unsafe = self.run_cli(self.cli())
                self.assertEqual(unsafe["status"], "failed", unsafe)
                self.assertIn("confirmed managed launcher", unsafe["reason"])
                self.assertFalse((Path(unsafe["result_path"]).parent / "data").exists())
                self.assertIsNone(self.old.poll())
                assert_reachable()
            finally:
                registry.write_bytes(original_registry)

            args = self.args(request_id=str(uuid.uuid4()), owner="operator", asynchronous=False)
            backup = support.backup_data
            def backup_with_preview(source, dest):
                assert_reachable()
                return backup(source, dest)

            send_signal = signal.pidfd_send_signal
            def signal_only_targets(pidfd, sig):
                info = Path(f"/proc/self/fdinfo/{pidfd}").read_text()
                target = int(next(line.split()[1] for line in info.splitlines() if line.startswith("Pid:")))
                self.assertIn(target, {self.old.pid, *owner_workers})
                return send_signal(pidfd, sig)

            with patch.object(support, "backup_data", side_effect=backup_with_preview), patch.object(
                signal, "pidfd_send_signal", side_effect=signal_only_targets
            ):
                result = engine.submit(args, self.config)
            self.assertEqual(result["status"], "succeeded", result)
            self.old.wait(timeout=5)
            assert_reachable()
            after = process_drain.processes()
            for pid in preserved:
                self.assertTrue(process_drain.stable(rows[pid], after[pid]))
            self.assertEqual(after[ready["listener"]]["parent"], ready["launcher"])
            self.assertTrue(all(after.get(pid, {}).get("state", "Z") == "Z" for pid in owner_workers))
            audit = support.readjson(Path(result["result_path"]).parent / "child-stop.json")
            self.assertEqual(set(map(int, audit["processes"])), owner_workers)
            self.assertEqual(set(map(int, audit["excluded"])), preserved)
        finally:
            if not support.select.select([fd], [], [], 0)[0]:
                signal.pidfd_send_signal(fd, signal.SIGTERM)
            self.assertTrue(support.select.select([fd], [], [], 5)[0])
            os.close(fd)

    def test_owned_data_reader_is_stopped_before_backup(self):
        self.old.terminate()
        self.old.wait(timeout=5)
        self.write_run(self.builds[0], {"FIXTURE_CHILD": "data-reader"})
        self.old = subprocess.Popen([sys.executable, str(self.instance / "switch/launcher.py"), str(self.instance)], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        self.wait_port()
        result = self.run_cli(self.cli())
        self.assertEqual(result["status"], "succeeded", result)
        self.assertEqual(support.readjson(self.instance / "data/config.json"), {})

    def test_child_stop_failure_never_backs_up_or_switches(self):
        old = (self.instance / "current.json").read_bytes()
        a = self.args(request_id=str(uuid.uuid4()), owner="operator", asynchronous=False)
        with patch.object(process_drain, "terminate", side_effect=support.Refuse("Child KILL timeout")), patch.object(support, "backup_data") as backup:
            result = engine.submit(a, self.config)
        self.assertEqual(result["status"], "failed", result)
        self.assertEqual(result["stage"], "stopping", result)
        self.assertIn("Child KILL timeout", result["reason"])
        self.assertEqual((self.instance / "current.json").read_bytes(), old)
        self.assertIsNone(self.old.poll())
        backup.assert_not_called()
        self.assertFalse((Path(result["result_path"]).parent / "backup-complete.json").exists())

    def test_new_child_during_shutdown_blocks_backup_and_cutover(self):
        self.old.terminate()
        self.old.wait(timeout=5)
        self.write_run(self.builds[0], {"FIXTURE_SHUTDOWN_CHILD": "1"})
        self.old = subprocess.Popen([sys.executable, str(self.instance / "switch/launcher.py"), str(self.instance)], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        self.wait_port()
        before = (self.instance / "current.json").read_bytes()
        result = self.run_cli(self.cli())
        self.assertEqual(result["status"], "failed", result)
        self.assertEqual(result["stage"], "stopping", result)
        self.assertIn("New child during server shutdown", result["reason"])
        self.assertEqual((self.instance / "current.json").read_bytes(), before)
        operation = Path(result["result_path"]).parent
        self.assertFalse((operation / "backup-complete.json").exists())
        self.assertFalse((operation / "data").exists())
        self.old.wait(timeout=5)

    def test_managed_pty_command_drained_before_existing_switch_guards(self):
        self.old.terminate()
        self.old.wait(timeout=5)
        self.write_run(self.builds[0], {"FIXTURE_PTY": "command"})
        self.old = subprocess.Popen(
            [sys.executable, str(self.instance / "switch/launcher.py"), str(self.instance)],
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        )
        self.wait_port()
        deadline = time.monotonic() + 5
        while len(support.descendants(self.old.pid)) < 2:
            self.assertLess(time.monotonic(), deadline)
            time.sleep(.01)
        children = support.descendants(self.old.pid)
        before = support.tree_manifest(self.instance / "data")
        dry = self.run_cli(self.cli() + ["--dry-run"])
        self.assertEqual(set(dry["stop_plan"]["targets"]), children, dry)
        self.assertEqual(dry["warnings"], [])
        self.assertTrue(children <= process_drain.processes().keys())
        self.assertEqual(support.tree_manifest(self.instance / "data"), before)
        self.assertFalse((self.instance / "switch-operations").exists())
        result = self.run_cli(self.cli())
        self.assertEqual(result["status"], "succeeded", result)
        self.assertFalse(children & process_drain.processes().keys())
        self.assertTrue((Path(result["result_path"]).parent / "child-stop.json").exists())

    def test_terminal_stopped_with_server_without_preflight_drain_respawn(self):
        self.old.terminate()
        self.old.wait(timeout=5)
        self.write_run(self.builds[0], {"FIXTURE_PTY": "shell", "FIXTURE_RESPAWN": "1"})
        self.old = subprocess.Popen(
            [sys.executable, str(self.instance / "switch/launcher.py"), str(self.instance)],
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        )
        self.wait_port()
        original = support.descendants(self.old.pid)
        result = self.run_cli(self.cli())
        self.assertEqual(result["status"], "succeeded", result)
        self.assertIsNotNone(self.old.poll())
        self.assertFalse(any(process_drain.processes().get(p, {}).get("state", "Z") != "Z" for p in original))

    def test_switch_without_attestation_or_supervisor_presence_gate(self):
        self.add_stale_history()
        (self.instance / "run").mkdir()
        (self.instance / "run/supervisor.sock").touch()
        command = self.cli()
        command.remove("--no-new-work")
        before = (self.instance / "current.json").read_bytes()
        result = self.run_cli(command + ["--dry-run"])
        self.assertIn("backup", result)
        self.assertFalse((self.instance / "switch-operations").exists())
        self.assertFalse((self.instance / "start.lock").exists())
        self.assertFalse((self.instance / "terminal-admission.lock").exists())
        self.assertEqual((self.instance / "current.json").read_bytes(), before)
        self.assertIsNone(self.old.poll())
        result = self.run_cli(command)
        self.assertEqual(result["status"], "succeeded", result)
        self.assertIsNotNone(self.old.poll())

    def test_insufficient_space_warns_in_dry_run_and_fails_before_stop(self):
        args = self.args(request_id=str(uuid.uuid4()), owner="operator", asynchronous=False)
        with patch.object(engine.shutil, "disk_usage", return_value=argparse.Namespace(free=0)):
            dry = engine.preflight(args, dry_run=True)
            self.assertEqual(dry["status"], "validated", dry)
            self.assertIn("Insufficient backup space", dry["warnings"])
            failed = engine.submit(args, self.config)
        self.assertEqual(failed["status"], "failed", failed)
        self.assertEqual(failed["stage"], "preflight", failed)
        self.assertEqual(failed["reason"], "Insufficient backup space")
        self.assertIsNone(self.old.poll())
        self.assertFalse((Path(failed["result_path"]).parent / "data").exists())

    def test_unrelated_process_allowed_and_missing_artifact_refused(self):
        innocent = subprocess.Popen(["sleep", "30"])
        try:
            engine.preflight(self.args())
            Path(str(Path(self.builds[1]["bundle"]) / "server")).unlink()
            result = self.run_cli(self.cli())
            self.assertEqual(result["status"], "failed")
            self.assertIsNone(self.old.poll())
            self.assertIsNone(innocent.poll())
        finally:
            innocent.terminate()
            innocent.wait()

    def test_backup_failure_preserves_data_and_old_reference(self):
        args = self.args()
        op = self.instance / "failure"
        op.mkdir()
        request = {
            "owner": "operator",
            "arguments": vars(args),
            "snapshot": engine.snapshot(),
        }
        support.save(op / "result.json", {"status": "accepted"})
        before = (self.instance / "current.json").read_bytes()
        with patch.object(
            support, "backup_data", side_effect=OSError("private-secret")
        ):
            result = engine.execute(op, request, self.config)
        self.assertEqual(result["stage"], "backup")
        self.assertEqual(result["status"], "failed")
        self.assertEqual(result["reason"], "OSError")
        self.assertEqual((self.instance / "current.json").read_bytes(), before)
        with contextlib.closing(sqlite3.connect(self.db)) as db, db:
            self.assertEqual(
                db.execute("SELECT value FROM user_data").fetchone()[0], "committed"
            )

    def restart_old(self):
        self.old.terminate()
        self.old.wait(timeout=5)
        self.old = subprocess.Popen(
            [
                sys.executable,
                str(self.instance / "switch/launcher.py"),
                str(self.instance),
            ],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        self.wait_port()

    def test_changed_launch_settings_refused_before_stop(self):
        self.write_run(self.builds[0], {"ADDED_SETTING": "1"})
        result = self.run_cli(self.cli())
        self.assertEqual(result["status"], "refused", result)
        self.assertIsNone(self.old.poll())

    def test_health_failure_no_rollback(self):
        self.write_run(self.builds[0], {"FIXTURE_BAD_HEALTH": "1"})
        self.restart_old()
        result = self.run_cli(self.cli())
        self.assertEqual(result["status"], "failed")
        self.assertEqual(result["stage"], "health", result)
        self.assertTrue(
            (Path(result["result_path"]).parent / "backup-complete.json").exists()
        )
        with contextlib.closing(sqlite3.connect(self.db)) as db, db:
            self.assertEqual(db.execute("PRAGMA user_version").fetchone()[0], 2)

    def test_startup_probe_failure_keeps_old_server(self):
        # Candidate exits after startup migration; old server keeps serving.
        bundle = Path(self.builds[1]["bundle"])
        (bundle / "server").write_text("#!/bin/sh\nexit 1\n")
        manifest = json.loads((bundle / "bundle.json").read_text())
        manifest["files"]["server"] = support.digest(bundle / "server")
        (bundle / "bundle.json").write_text(json.dumps(manifest))
        result = self.run_cli(self.cli())
        self.assertEqual(result["status"], "failed")
        self.assertEqual(result["stage"], "preflight", result)
        self.assertIsNone(self.old.poll())

    def test_exited_unreaped_admission_does_not_count_as_live_work(self):
        child = subprocess.Popen(["true"])
        try:
            deadline = time.monotonic() + 5
            while (
                Path(f"/proc/{child.pid}/stat").read_text().rsplit(")", 1)[1].split()[0]
                != "Z"
            ):
                self.assertLess(time.monotonic(), deadline)
                time.sleep(0.01)
            self.assertNotIn(child.pid, support.descendants(os.getpid()))
        finally:
            child.wait(timeout=5)

    def test_lock_refuses_conflict(self):
        with (self.instance / "start.lock").open("a") as lock:
            support.fcntl.flock(lock, support.fcntl.LOCK_EX)
            result = self.run_cli(self.cli())
            self.assertEqual(result["status"], "refused")
            self.assertIsNone(self.old.poll())

    def test_old_incomplete_and_unreadable_history_does_not_gate_cutover(self):
        root = self.instance / "switch-operations"
        receipts = {}
        for state in [None, '{"status":"accepted"}', '{"status":"running"}', '{bad json', '{}']:
            op = root / str(uuid.uuid4())
            op.mkdir(parents=True)
            receipt = op / "result.json"
            if state is not None:
                receipt.write_text(state)
            receipts[receipt] = state
        result = self.run_cli(self.cli())
        self.assertEqual(result["status"], "succeeded", result)
        for receipt, state in receipts.items():
            self.assertEqual(receipt.read_text() if receipt.exists() else None, state)

    def test_wal_backup_contains_committed_rows(self):
        # WAL remains open in a separate DB; this primitive test does not cut over it.
        source = self.root / "wal"
        source.mkdir()
        db = sqlite3.connect(source / "db.v2.sqlite")
        try:
            db.execute("PRAGMA journal_mode=WAL")
            db.execute("CREATE TABLE t(value TEXT)")
            db.execute("INSERT INTO t VALUES('wal-committed')")
            db.commit()
            dest = self.root / "backup"
            support.backup_data(source, dest)
            with contextlib.closing(
                sqlite3.connect(dest / "db.v2.sqlite")
            ) as copied, copied:
                self.assertEqual(
                    copied.execute("SELECT value FROM t").fetchone()[0], "wal-committed"
                )
        finally:
            db.close()


class EmbeddingPayloadTest(unittest.TestCase):
    def test_payload_requires_exact_files_and_hashes(self):
        with tempfile.TemporaryDirectory(prefix="lvk-embedding-payload-") as directory:
            root = Path(directory)
            (root / "model").mkdir()
            model = root / "model/weights"
            model.write_bytes(b"fixture")
            manifest = {"model/weights": support.digest(model)}
            support.verify_embedding_payload(root, manifest)
            model.write_bytes(b"changed")
            with self.assertRaisesRegex(support.Refuse, "hash mismatch"):
                support.verify_embedding_payload(root, manifest)
            model.unlink()
            with self.assertRaisesRegex(support.Refuse, "files differ"):
                support.verify_embedding_payload(root, manifest)
            model.symlink_to(root.parent / "elsewhere")
            with self.assertRaisesRegex(support.Refuse, "Aliased"):
                support.verify_embedding_payload(root, manifest)


if __name__ == "__main__":
    unittest.main(verbosity=2)
