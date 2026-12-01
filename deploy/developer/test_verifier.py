"""The installed host kit must work without a source checkout or a special cwd."""
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest


class InstalledVerifierTests(unittest.TestCase):
    def test_disposable_verifier_finds_its_helper_outside_repository(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            kit = root / "installed kit"
            kit.mkdir()
            source = Path(__file__).parent
            for name in ("verify-image.sh", "verify-access.mjs"):
                shutil.copy2(source / name, kit / name)
            binary = root / "bin"
            binary.mkdir()
            docker = binary / "docker"
            docker.write_text(r"""#!/usr/bin/env python3
import json, os, pathlib, sys
args = sys.argv[1:]
with open(os.environ["DOCKER_TEST_CALLS"], "a") as log:
    log.write(json.dumps(args) + "\n")
if args[0] == 'inspect':
    print('healthy')
elif args[0] == 'cp':
    assert pathlib.Path(args[1]).is_file(), 'Missing installed setup verifier'
elif args[0] == 'run' and '-i' in args:
    sys.stdin.read()
    print('test:fixture')
""")
            docker.chmod(0o755)
            subprocess.run(
                ["bash", str(kit / "verify-image.sh"), "candidate:fixture", "previous:fixture"],
                cwd=root,
                env={
                    **os.environ,
                    "PATH": str(binary) + os.pathsep + os.environ["PATH"],
                    "DOCKER_TEST_CALLS": str(root / "calls"),
                },
                check=True, capture_output=True, text=True, timeout=15,
            )
            calls = [json.loads(line) for line in (root / "calls").read_text().splitlines()]
            launches = [args for args in calls if args[0] == "run"]
            self.assertEqual([args[-1] for args in launches], ["previous:fixture", "candidate:fixture"])
            mounts = [[arg for arg in args if arg.endswith(":/lvk")] for args in launches]
            self.assertEqual(mounts[0], mounts[1])
            self.assertEqual(len(mounts[0]), 1)
            self.assertTrue(any(args[0] == "restart" for args in calls))
