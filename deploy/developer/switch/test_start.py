"""Isolated smoke for the operator start script."""
import json
from pathlib import Path
import shutil
import stat
import subprocess
import tempfile
import time
import unittest


class StartTest(unittest.TestCase):
    def test_frontend_release_keeps_new_modes_and_reuses_old_generation(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            instance = root / 'dev'
            old_sha, new_sha = 'a' * 40, 'b' * 40
            releases = instance / 'frontend-releases'
            old = releases / old_sha
            old.mkdir(parents=True)
            current = instance / 'current.json'
            current.write_text('{}')
            (old / 'frontend.json').write_text(json.dumps({'revision': old_sha}))
            (old / 'index.html').write_text('retained')
            (old / 'index.html').chmod(0o400)
            old.chmod(0o500)
            candidate = root / 'frontend'
            candidate.mkdir(mode=0o700)
            (candidate / 'index.html').write_text('new')
            (candidate / 'index.html').chmod(0o600)
            command = [str(Path(__file__).with_name('start.sh').resolve()), '--instance', str(instance),
                       '--frontend', str(candidate)]
            for sha in (new_sha, old_sha):
                (candidate / 'frontend.json').write_text(json.dumps({'revision': sha}))
                subprocess.run(command, check=True, timeout=10)
                self.assertEqual(json.loads(current.read_text())['frontend']['revision'], sha)
            shutil.rmtree(candidate)
            new = releases / new_sha
            self.assertEqual((new / 'index.html').read_text(), 'new')
            self.assertEqual(stat.S_IMODE(new.stat().st_mode), 0o700)
            self.assertEqual(stat.S_IMODE((new / 'index.html').stat().st_mode), 0o600)
            self.assertEqual((old / 'index.html').read_text(), 'retained')
            self.assertEqual(stat.S_IMODE(old.stat().st_mode), 0o500)
            self.assertEqual(stat.S_IMODE((old / 'index.html').stat().st_mode), 0o400)

    def test_applies_bundle_after_old_server_stops_its_preview(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            instance = root / "dev"
            (instance / "data").mkdir(parents=True)
            (instance / "data/keep").write_text("existing data")
            preview = root / "preview"
            preview.mkdir()
            old = instance / "releases/old"
            old.mkdir(parents=True)
            bundle = root / "bundle"
            bundle.mkdir()
            for path, body in [
                (old / "server", f"""import subprocess
preview = subprocess.Popen(['/usr/bin/sleep', '30'], cwd={str(preview)!r},
                           env={{'LVK_INSTANCE_DIR': {str(preview)!r}}}, start_new_session=True)
def shutdown(*_):
    preview.terminate()
    preview.wait()
    Path('preview-stopped').touch()
    raise SystemExit(0)
signal.signal(signal.SIGTERM, shutdown)
Path('old-started').touch()
"""),
                (bundle / "server", "Path('new-started').touch()\n"),
            ]:
                path.write_text("#!/usr/bin/python3\nimport signal\nimport time\nfrom pathlib import Path\n"
                                + body + "while True:\n    time.sleep(0.05)\n")
                path.chmod(0o700)
            front = {"revision": "a" * 40}
            (bundle / "frontend").mkdir()
            (bundle / "frontend/frontend.json").write_text(json.dumps(front))
            (bundle / "bundle.json").write_text(json.dumps({"frontend": front}))
            (instance / "launch.json").write_text(json.dumps({"port": 4020, "environment": {}}))
            (instance / "current.json").write_text(json.dumps({"release": str(old), "manifest": {}}))
            command = [str(Path(__file__).with_name("start.sh").resolve()), "--instance", str(instance)]

            def wait_for(path, process):
                deadline = time.monotonic() + 10
                while not path.exists():
                    self.assertIsNone(process.poll())
                    self.assertLess(time.monotonic(), deadline, str(path))
                    time.sleep(0.05)

            existing = subprocess.Popen(command, start_new_session=True)
            started = None
            try:
                wait_for(instance / "old-started", existing)
                started = subprocess.Popen([*command, "--bundle", str(bundle)], start_new_session=True)
                wait_for(instance / "new-started", started)
                self.assertEqual(existing.wait(timeout=5), 0)
                self.assertTrue((instance / "preview-stopped").exists())
                self.assertEqual(int((instance / "server.pid").read_text()), started.pid)
                self.assertEqual((instance / "data/keep").read_text(), "existing data")
                self.assertTrue((old / "server").exists())
                self.assertEqual(json.loads((instance / "current.json").read_text())["frontend"], front)
                dist = root / "other-dist"
                dist.mkdir()
                front = {"revision": "b" * 40}
                (dist / "frontend.json").write_text(json.dumps(front))
                subprocess.run([*command, "--frontend", str(dist)], check=True, timeout=10)
                self.assertEqual(json.loads((instance / "current.json").read_text())["frontend"], front)
                self.assertEqual(int((instance / "server.pid").read_text()), started.pid)
                self.assertIsNone(started.poll())
            finally:
                for process in (started, existing):
                    if process is not None and process.poll() is None:
                        process.terminate()
                        process.wait(timeout=5)


if __name__ == "__main__":
    unittest.main()
