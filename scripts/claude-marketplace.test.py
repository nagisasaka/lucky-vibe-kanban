"""Offline checks for the LVK Skill and client-specific distribution boundaries."""
import importlib.util
import json
from pathlib import Path
import tempfile
import unittest
import zipfile
from unittest.mock import patch

import skill_distribution as marketplace


spec = importlib.util.spec_from_file_location("package", Path(__file__).with_name("package-orchestration.py"))
package = importlib.util.module_from_spec(spec)
spec.loader.exec_module(package)


class DistributionTests(unittest.TestCase):
    def setUp(self):
        self.files = marketplace.read_files()
        self.skill = marketplace.SKILL + "SKILL.md"
        self.snapshot = marketplace.PLUGIN + self.skill

    def test_current_distribution(self):
        version = marketplace.validate(self.files)
        self.assertRegex(version, r"^\d+\.\d+\.\d+$")
        self.assertIn(b"`get_run_result`", self.files[self.skill])
        self.assertIn(b"`list_run_events`", self.files[self.skill])
        self.assertIn(b"`get_run`", self.files[self.skill])

    def test_canonical_edit_requires_regeneration(self):
        self.files[self.skill] += b"\nNew canonical instruction.\n"
        with self.assertRaisesRegex(ValueError, "snapshot differs"):
            marketplace.validate(self.files)

    def test_missing_or_stale_snapshot(self):
        for snapshot in marketplace.SNAPSHOTS:
            with self.subTest(snapshot=snapshot):
                files = dict(self.files)
                del files[snapshot]
                with self.assertRaisesRegex(ValueError, "snapshot differs"):
                    marketplace.validate(files)
                files[snapshot] = b"old"
                with self.assertRaisesRegex(ValueError, "snapshot differs"):
                    marketplace.validate(files)

    def test_rejects_extra_references_even_when_copies_match(self):
        files = dict(self.files)
        for prefix in ("", marketplace.PLUGIN, marketplace.PORTABLE):
            files[prefix + marketplace.SKILL + "references/old.md"] = b"obsolete"
        with self.assertRaisesRegex(ValueError, "only the canonical"):
            marketplace.validate(files)

    def test_rejects_version_skew(self):
        for path in self.files:
            if path.endswith("/plugin.json"):
                with self.subTest(path=path):
                    manifest = json.loads(self.files[path])
                    manifest["version"] = "0.0.1"
                    with self.assertRaisesRegex(ValueError, "Version mismatch"):
                        marketplace.validate({**self.files, path: json.dumps(manifest).encode()})

    def test_dangling_and_outside_links_even_when_copies_match(self):
        for link in ("references/missing.md", "../../README.md"):
            with self.subTest(link=link):
                files = dict(self.files)
                body = files[self.skill] + f"\n[reference]({link})\n".encode()
                for path in (self.skill, *marketplace.SNAPSHOTS):
                    files[path] = body
                with self.assertRaisesRegex(ValueError, "Skill reference"):
                    marketplace.validate(files)

    def test_rejects_local_execution_and_extra_payload(self):
        for path in ("hooks/hooks.json", "server.sh", ".env", "skills/extra/SKILL.md"):
            with self.subTest(path=path):
                for prefix in (marketplace.PLUGIN, marketplace.OPENAI, marketplace.PORTABLE):
                    files = {**self.files, prefix + path: b"unexpected"}
                    with self.assertRaises(ValueError):
                        marketplace.validate(files)

    def test_mcp_endpoint_and_credentials_are_fixed(self):
        for config in (
            {"type": "http", "url": "http://localhost:3000/mcp"},
            {"type": "http", "url": "https://luckyvibekanban.com/mcp", "headers": {"Authorization": "secret"}},
            {"command": "node", "args": ["server.js"]},
        ):
            with self.subTest(config=config):
                files = dict(self.files)
                files[marketplace.PLUGIN + ".mcp.json"] = json.dumps({"mcpServers": {"lvk": config}}).encode()
                with self.assertRaisesRegex(ValueError, "MCP configuration"):
                    marketplace.validate(files)

    def test_source_must_select_the_self_contained_plugin(self):
        files = dict(self.files)
        manifest = json.loads(files[marketplace.MARKETPLACE])
        manifest["plugins"][0]["source"] = "./"
        files[marketplace.MARKETPLACE] = json.dumps(manifest).encode()
        with self.assertRaisesRegex(ValueError, "Unexpected plugin source"):
            marketplace.validate(files)

    def prepare_tree(self, root):
        for name, body in self.files.items():
            path = root / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(body)
        marketplace.git("init", "-q")
        marketplace.git("add", ".")

    def test_archives_share_skill_and_only_bundle_selected_connection(self):
        with tempfile.TemporaryDirectory() as temporary, patch.object(marketplace, "ROOT", Path(temporary)):
            self.prepare_tree(Path(temporary))
            tree = marketplace.git("write-tree").decode().strip()
            for url in (None, "https://lvk.example.invalid/team/mcp"):
                with self.subTest(url=url):
                    directory = Path(temporary) / ("configured" if url else "offline")
                    receipt = package.package(tree, directory, url)
                    for name, artifact in receipt["artifacts"].items():
                        with zipfile.ZipFile(artifact["path"]) as archive:
                            self.assertEqual(archive.read(self.skill), self.files[self.skill])
                            self.assertEqual([p for p in archive.namelist() if p.startswith("skills/")], [self.skill])
                            if name == "claude" and url:
                                config = json.loads(archive.read(".mcp.json"))
                                self.assertEqual(config["mcpServers"]["lvk"]["url"], url)
                            else:
                                self.assertNotIn(".mcp.json", archive.namelist())
                            self.assertEqual(".app.json" in archive.namelist(), name == "openai")

    def test_git_tree_excludes_untracked_files_and_rejects_symlinks(self):
        with tempfile.TemporaryDirectory() as temporary, patch.object(marketplace, "ROOT", Path(temporary)):
            self.prepare_tree(Path(temporary))
            # A local-only file must not make a missing Git payload pass.
            marketplace.git("rm", "--cached", self.snapshot)
            tree = marketplace.git("write-tree").decode().strip()
            marketplace.validate(marketplace.read_files())
            with self.assertRaisesRegex(ValueError, "snapshot differs"):
                marketplace.validate(marketplace.read_files(tree))
            marketplace.git("add", self.snapshot)
            link = Path(temporary) / marketplace.PLUGIN / "outside"
            link.symlink_to("../../../../skills/lvk-orchestration")
            marketplace.git("add", str(link))
            tree = marketplace.git("write-tree").decode().strip()
            with self.assertRaisesRegex(ValueError, "Not a plain file"):
                marketplace.read_files(tree)
            with self.assertRaisesRegex(ValueError, "Symlink"):
                marketplace.read_files()


if __name__ == "__main__":
    unittest.main()
