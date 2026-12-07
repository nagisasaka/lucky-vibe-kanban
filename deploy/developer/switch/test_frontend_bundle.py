import json
from pathlib import Path
import shutil
import stat
import tempfile
import unittest

import bundle
import frontend_bundle as f


class FrontendBundleTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name).resolve()
        self.dist = self.root / 'dist'
        (self.dist / 'assets').mkdir(parents=True)
        (self.dist / '.vite').mkdir()
        self.sha = 'a' * 40
        (self.dist / 'assets/main.js').write_text('import("./lazy.js")')
        (self.dist / 'assets/lazy.js').write_text('export default 42')
        (self.dist / 'index.html').write_text(
            f'<script type="module" src="{f.PREFIX}{self.sha}/assets/main.js"></script>')
        (self.dist / '.vite/manifest.json').write_text(json.dumps({
            'index.html': {'file': 'assets/main.js', 'isEntry': True, 'dynamicImports': ['lazy']},
            'lazy': {'file': 'assets/lazy.js'},
        }))

    def package(self):
        return f.package(self.dist, self.sha, self.root / 'bundle')

    def test_package_and_hash_validation(self):
        manifest = self.package()
        output = self.root / 'bundle'
        self.assertEqual(f.inspect(output), manifest)
        self.assertEqual(stat.S_IMODE(output.stat().st_mode), 0o700)
        for path in output.rglob('*'):
            self.assertEqual(stat.S_IMODE(path.stat().st_mode), 0o700 if path.is_dir() else 0o600, path)
        target = output / 'assets/lazy.js'
        target.write_text('changed')
        with self.assertRaises(ValueError):
            f.inspect(output)
        shutil.rmtree(output)

    def test_packaged_executables_and_paired_frontend(self):
        frontend = self.package()
        # bundle.py also accepts a previously packaged frontend.
        source = self.root / 'bundle'
        for path in source.rglob('*'):
            path.chmod(0o500 if path.is_dir() else 0o400)
        source.chmod(0o500)
        executable = self.root / 'executable'
        payload = json.dumps({'embedded': True, 'assets': [], 'revision': self.sha})
        executable.write_text(f"#!/bin/sh\necho '{payload}'\n")
        executable.chmod(0o555)
        output = self.root / 'backend'
        manifest = bundle.package(executable, executable, executable, output, source, executable)
        self.assertEqual(manifest['frontend'], frontend)
        self.assertEqual(f.inspect(output / 'frontend'), frontend)
        self.assertEqual(stat.S_IMODE(source.stat().st_mode), 0o500)
        self.assertEqual(stat.S_IMODE((source / 'index.html').stat().st_mode), 0o400)
        self.assertEqual(stat.S_IMODE((output / 'frontend').stat().st_mode), 0o700)
        self.assertEqual(stat.S_IMODE((output / 'frontend/index.html').stat().st_mode), 0o600)
        for name in ('server', 'agent-process-host', 'lvk-auto-merge-mcp','lvk-mcp'):
            self.assertEqual(stat.S_IMODE((output / name).stat().st_mode), 0o700)
            self.assertEqual(manifest['files'][name], f.digest(executable))
        shutil.rmtree(output)

    def test_missing_dynamic_chunk_refuses_before_copy(self):
        (self.dist / 'assets/lazy.js').unlink()
        with self.assertRaises(ValueError):
            self.package()
        self.assertFalse((self.root / 'bundle').exists())

    def test_wrong_base_and_external_entry_refused(self):
        for url in ['/assets/main.js', 'https://example.com/main.js']:
            (self.dist / 'index.html').write_text(f'<script type="module" src="{url}"></script>')
            with self.assertRaises(ValueError):
                self.package()

    def test_symlink_and_traversal_refused(self):
        (self.dist / 'assets/alias').symlink_to('/etc/hosts')
        with self.assertRaises(ValueError):
            self.package()
        for name in ['../secret', '/secret', 'a//b', 'a/./b', 'a\\b']:
            with self.assertRaises(ValueError):
                f.safe_name(name)


if __name__ == '__main__':
    unittest.main()
