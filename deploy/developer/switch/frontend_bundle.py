"""Package and validate frontend artifacts at build time."""

from html.parser import HTMLParser
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
from urllib.parse import urlsplit


PREFIX = '/__lvk_frontend/'


def require(condition, message):
    if not condition:
        raise ValueError(message)


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def revision(value):
    require(isinstance(value, str) and re.fullmatch(r'[0-9a-f]{40}|[0-9a-f]{64}', value),
           'Frontend revision must be a full lowercase commit SHA')
    return value


def safe_name(name):
    require(isinstance(name, str) and name and '\\' not in name
           and not name.startswith('/')
           and all(p not in ('', '.', '..') for p in name.split('/')),
           'Invalid frontend asset path')
    return name


class Entry(HTMLParser):
    def __init__(self):
        super().__init__()
        self.urls = []
        self.modules = []

    def handle_starttag(self, tag, attrs):
        attrs = dict(attrs)
        if tag == 'script' and attrs.get('src'):
            self.urls.append(attrs['src'])
            if attrs.get('type') == 'module':
                self.modules.append(attrs['src'])
        if tag == 'link' and attrs.get('href'):
            self.urls.append(attrs['href'])


def inventory(root):
    require(root.is_dir() and root.resolve() == root, 'Frontend directory alias refused')
    files = {}
    for p in root.rglob('*'):
        require(not p.is_symlink(), 'Frontend symlinks refused')
        if p.is_dir():
            continue
        require(p.is_file(), 'Frontend special files refused')
        name = safe_name(p.relative_to(root).as_posix())
        if name != 'frontend.json':
            files[name] = digest(p)
    return files


def validate(root, manifest):
    require(manifest.get('format') == 1, 'Unknown frontend format')
    sha = revision(manifest.get('revision'))
    files = manifest['files']
    require(files == inventory(root), 'Frontend asset hash mismatch')
    require('index.html' in files and '.vite/manifest.json' in files,
           'Build with Vite --manifest; entry and graph required')
    for name in files:
        safe_name(name)
    graph = json.loads((root / '.vite/manifest.json').read_text())
    require(isinstance(graph, dict) and graph, 'Empty Vite graph')
    entries = set()
    for item in graph.values():
        require(item['file'] in files, 'Missing Vite chunk')
        if item.get('isEntry'):
            entries.add(item['file'])
        for name in item.get('css', []) + item.get('assets', []):
            require(name in files, 'Missing Vite asset')
        for name in item.get('imports', []) + item.get('dynamicImports', []):
            require(name in graph, 'Missing Vite dependency')
    html = Entry()
    html.feed((root / 'index.html').read_text())
    base = PREFIX + sha + '/'
    require(html.modules, 'Missing module entry')
    for url in html.urls:
        path = urlsplit(url).path
        require(url.startswith(base) and path[len(base):] in files,
               'Entry must reference existing versioned local assets')
    require(all(urlsplit(url).path[len(base):] in entries for url in html.modules),
           'Entry differs from Vite graph')
    return manifest


def copy_assets(source, output, manifest):
    shutil.copytree(source, output, symlinks=True)
    validate(output, manifest)
    output.chmod(0o700)
    for path in output.rglob('*'):
        path.chmod(0o700 if path.is_dir() else 0o600)


def package(dist, sha, output):
    sha = revision(sha)
    # Validate before creating anything at the destination. Revalidate the copy.
    manifest = {'format': 1, 'revision': sha, 'files': inventory(dist)}
    validate(dist, manifest)
    require(not output.exists(), 'Frontend output already exists')
    copy_assets(dist, output, manifest)
    manifest_path = output / 'frontend.json'
    manifest_path.write_text(json.dumps(manifest))
    manifest_path.chmod(0o600)
    return manifest


def inspect(root):
    return validate(root, json.loads((root / 'frontend.json').read_text()))


if __name__ == '__main__':
    import argparse
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--dist', required=True, type=Path)
    parser.add_argument('--revision', required=True)
    parser.add_argument('--output', required=True, type=Path)
    args = parser.parse_args()
    os.umask(0o077)
    package(args.dist.absolute(), args.revision, args.output.absolute())
