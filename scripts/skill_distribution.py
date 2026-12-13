"""Shared inputs and checks for the LVK Skill distributions."""
import json
from pathlib import Path
import re
import subprocess
from urllib.parse import urlsplit


ROOT = Path(__file__).resolve().parents[1]
PLUGIN = "plugins/lvk-orchestration/claude/"
SKILL = "skills/lvk-orchestration/"
OPENAI = "plugins/lvk-orchestration/openai/"
PORTABLE = "plugins/lvk/"
SOURCE = SKILL + "SKILL.md"
SNAPSHOTS = (PLUGIN + SOURCE, PORTABLE + SOURCE)
MARKETPLACE = ".claude-plugin/marketplace.json"


def require(condition, message):
    if not condition:
        raise ValueError(message)


def git(*args):
    return subprocess.check_output(["git", *args], cwd=ROOT)


def read_files(ref=None):
    """Read only relevant files, rejecting links and executable distribution files."""
    prefixes = [MARKETPLACE, PLUGIN, SKILL, OPENAI, PORTABLE]
    if ref:
        tree = git("rev-parse", "--verify", ref + "^{tree}").decode().strip()
        files = {}
        for entry in git("ls-tree", "-rz", tree, "--", *prefixes).split(b"\0"):
            if not entry:
                continue
            meta, path = entry.decode().split("\t", 1)
            mode, kind, oid = meta.split()
            require(mode == "100644" and kind == "blob", f"Not a plain file: {path}")
            files[path] = git("cat-file", "blob", oid)
        return files
    files = {}
    for prefix in prefixes:
        root = ROOT / prefix
        require(not root.is_symlink(), f"Symlink: {prefix}")
        for path in ([root] if root.is_file() else root.rglob("*")):
            require(not path.is_symlink(), f"Symlink: {path}")
            if path.is_file():
                require(not path.stat().st_mode & 0o111, f"Executable file: {path}")
                files[path.relative_to(ROOT).as_posix()] = path.read_bytes()
    return files


def validate(files):
    marketplace = json.loads(files[MARKETPLACE])
    require(marketplace["name"] == "lucky-vibe-kanban", "Unexpected marketplace name")
    require(bool(marketplace["owner"]["name"]), "Missing marketplace owner")
    entries = marketplace["plugins"]
    require(len(entries) == 1, "Expected one LVK plugin")
    entry = entries[0]
    require(entry["source"] == "./" + PLUGIN.rstrip("/"), "Unexpected plugin source")
    require(set(entry) <= {"name", "source", "description"}, "Unexpected entry configuration")
    manifest = json.loads(files[PLUGIN + ".claude-plugin/plugin.json"])
    require(entry["name"] == manifest["name"] == "lvk-orchestration", "Plugin name mismatch")
    require(set(manifest) == {"name", "version", "description"}, "Unexpected manifest configuration")
    require(bool(manifest["version"]) and bool(manifest["description"]), "Missing plugin metadata")
    require(json.loads(files[PLUGIN + ".mcp.json"]) == {
        "mcpServers": {"lvk": {"type": "http", "url": "https://luckyvibekanban.com/mcp"}}
    }, "MCP configuration must contain only the existing public HTTP endpoint")
    require({name for name in files if name.startswith(SKILL)} == {SOURCE},
            "Distribute only the canonical SKILL.md")
    skill = files[SOURCE].decode()
    frontmatter = skill.split("---", 2)
    require(len(frontmatter) == 3 and not frontmatter[0], "Missing Skill frontmatter")
    require("\nname: lvk-orchestration\n" in frontmatter[1], "Skill name mismatch")
    require("\ndescription: " in frontmatter[1], "Missing Skill description")
    require("references/" not in skill, "Remove obsolete Skill references")
    for link in re.findall(r"\]\(([^)]+)\)", skill):
        parsed = urlsplit(link)
        require(parsed.scheme or parsed.netloc or not parsed.path, f"Missing or external Skill reference: {link}")
    for path in SNAPSHOTS:
        require(files.get(path) == files[SOURCE],
                f"{path} snapshot differs; run python3 scripts/claude-marketplace.py --sync")

    for prefix, names in (
        (PLUGIN, {".claude-plugin/plugin.json", ".mcp.json", SOURCE}),
        (OPENAI, {".app.json", ".codex-plugin/plugin.json", "plugin.json"}),
        (PORTABLE, {"mcp.json", "plugin.json", SOURCE, SKILL + "agents/openai.yaml"}),
    ):
        require({name for name in files if name.startswith(prefix)} == {prefix + name for name in names},
                f"Unexpected distribution contents: {prefix}")

    for name in (OPENAI + "plugin.json", OPENAI + ".codex-plugin/plugin.json", PORTABLE + "plugin.json"):
        require(json.loads(files[name])["version"] == manifest["version"], f"Version mismatch: {name}")
    app = json.loads(files[OPENAI + "plugin.json"])
    codex = json.loads(files[OPENAI + ".codex-plugin/plugin.json"])
    require(app["name"] == codex["name"] and codex["skills"] == "./skills", "OpenAI Skill path or plugin name mismatch")
    require(app["extensions"]["com.openai"]["apps"] == codex["apps"] == "./.app.json", "OpenAI app path mismatch")
    require(app["name"] in json.loads(files[OPENAI + ".app.json"])["apps"], "Missing OpenAI app")
    return manifest["version"]
