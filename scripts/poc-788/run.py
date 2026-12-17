"""LOCAL-788. Linux, disposable and trusted fixtures only."""
import csv
import os
import random
import resource
import shutil
import subprocess
import sys
import tempfile
import time
from threading import Event, Thread
from pathlib import Path

SOURCE = Path(__file__).resolve().parents[2]
REV = "9638807bd1a6700bb068fa52511b744aeeb937b7"
REPOS = ("alpha", "beta")
ENV = dict(PATH=os.environ["PATH"], LC_ALL="C", GIT_CONFIG_NOSYSTEM="1",
           GIT_CONFIG_GLOBAL="/dev/null", GIT_OPTIONAL_LOCKS="0",
           GIT_AUTHOR_NAME="Fixture", GIT_COMMITTER_NAME="Fixture",
           GIT_AUTHOR_EMAIL="test@example.invalid", GIT_COMMITTER_EMAIL="test@example.invalid")
ROWS = csv.writer(sys.stdout, lineterminator="\n")


def git(cwd, *args, data=b"", index=None, fail=False):
    env = ENV if index is None else dict(ENV, GIT_INDEX_FILE=str(index))
    p = subprocess.run(["git", "-c", "gc.auto=0", *args], cwd=cwd, env=env,
                       input=data, capture_output=True)
    if bool(p.returncode) != fail:
        raise RuntimeError(args, p.stderr)
    return p.stdout.rstrip(b"\n").decode()


def put(path, data):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(data)


def seed(root):
    base = root / "base"
    base.mkdir()
    archive = subprocess.check_output(
        ["git", "archive", REV, ".", ":!dev_assets_seed", ":!.npmrc",
         ":!deploy/server/.env.example"], cwd=SOURCE, env=ENV)
    subprocess.run(["tar", "-x", "-C", base], input=archive, check=True, env=ENV)
    git(base, "init", "-b", "main")
    git(base, "add", "-f", ".")
    git(base, "commit", "-m", "fixture")
    for side in ("send", "recv"):
        host = root / side
        git(root, "clone", "--no-local", base, host / "dev")
        for name in REPOS:
            git(host / "dev", "worktree", "add", "-b", name, host / "ws" / name)
        init_store(host)


def init_store(host):
    git(host, "init", "--bare", "sync")
    put(host / "sync/info/attributes", b"* -text -filter -ident -working-tree-encoding\n")


def sync(host, *args, **kwargs):
    return git(host / "ws", "--git-dir", host / "sync", "--work-tree", host / "ws",
               *args, **kwargs)


def files(ws, sending):
    # Walk only known roots. Reject links including directory links before descending.
    roots = [*REPOS, ".lvk/local"] if sending else ["."]
    if sending and not (ws / "AGENTS.md").is_symlink() and (ws / "AGENTS.md").is_file():
        yield "AGENTS.md"
    for name in roots:
        top = ws / name
        if top.parent.is_symlink() or top.is_symlink():
            continue
        allowed = None
        if sending and name in REPOS:
            allowed = set(git(top, "ls-files", "-z", "--cached", "--others",
                              "--exclude-standard").split("\0"))
        for folder, dirs, names in os.walk(top, onerror=raise_error):
            parent = Path(folder)
            dirs[:] = [d for d in dirs if d != ".git" and not (parent / d).is_symlink()
                       and (not sending or d not in {"target", "node_modules", "dist", ".ssh", ".aws"})]
            for leaf in names:
                path = parent / leaf
                if leaf == ".git" or path.is_symlink() or not path.is_file():
                    continue
                if sending and (leaf.startswith((".env", ".git-credentials"))
                                or leaf in {".npmrc", "credentials", "id_rsa"}
                                or leaf.endswith((".db", ".sqlite", ".pem", ".key", "-wal", "-shm"))):
                    continue
                if allowed is None or str(path.relative_to(top)) in allowed:
                    yield str(path.relative_to(ws))


def raise_error(error):
    raise error


def scan(host, sending):
    paths = list(files(host / "ws", sending))
    idx = host / "scan.index"
    sync(host, "read-tree", "--empty", index=idx)
    sync(host, "update-index", "--add", "-z", "--stdin", index=idx,
         data=b"".join(os.fsencode(p) + b"\0" for p in paths))
    return sync(host, "write-tree", index=idx)


def state(host):
    result = {}
    for name in REPOS:
        wd = host / "ws" / name
        index = Path(git(wd, "rev-parse", "--absolute-git-dir")) / "index"
        result[name] = (git(wd, "rev-parse", "HEAD"), git(wd, "symbolic-ref", "HEAD"),
                        index.read_bytes())
    return result


def counters():
    usage = [resource.getrusage(who) for who in (0, -1)]
    io = dict(line.split() for line in Path("/proc/self/io").read_text().splitlines())
    return (time.monotonic(), sum(u.ru_utime + u.ru_stime for u in usage),
            int(io["rchar:"]), int(io["wchar:"]))


def disk(host):
    return int(subprocess.check_output(["du", "-sB1", host / "sync"]).split()[0])


def report(label, start, scanned, generated, size, sender, receiver):
    end = counters()
    ROWS.writerow([label, *[round(t * 1000, 1) for t in
                            (scanned[0] - start[0], generated[0] - scanned[0],
                             end[0] - generated[0], end[1] - start[1])],
                   end[2] - start[2], end[3] - start[3], size, disk(sender), disk(receiver)])
    sys.stdout.flush()


class Mirror:
    def __init__(self, root):
        self.s, self.r = root / "send", root / "recv"
        self.bundle = root / "progress.bundle"
        self.ack = self.applied = self.tip = self.tree = None

    def tick(self, label, fault=None, writer=None):
        s, r = self.s, self.r
        before = state(s)
        start = counters()
        tree = scan(s, True)
        scanned = counters()
        if tree != self.tree:
            parents = ["-p", self.tip] if self.tip else []
            self.tip = sync(s, "commit-tree", tree, *parents, "-m", label)
            sync(s, "update-ref", "refs/heads/live", self.tip)
            self.tree = tree
        size = 0
        generated = scanned
        if self.tip != self.ack:
            exclude = ["^" + self.ack] if self.ack else []
            sync(s, "bundle", "create", self.bundle, "refs/heads/live", *exclude)
            size = self.bundle.stat().st_size
            if fault == "cut":
                size //= 2
                os.truncate(self.bundle, size)
            generated = counters()
            if writer:
                writer()
            if fault == "missing":
                sync(r, "bundle", "verify", self.bundle, fail=True)
            elif fault == "cut":
                sync(r, "bundle", "unbundle", self.bundle, fail=True)
            else:
                sync(r, "bundle", "unbundle", self.bundle)
                assert sync(r, "rev-parse", self.tip + "^{tree}") == tree
                if self.applied is None:
                    # Rebuild the inventory to delete stale paths on full recovery.
                    scan(r, False)
                    shutil.copyfile(r / "scan.index", r / "sync/index")
                sync(r, "read-tree", "--reset", "-u", self.tip)
                assert scan(r, False) == tree
                sync(r, "update-ref", "refs/heads/live", self.tip)
                self.applied = self.tip
                if fault != "lost":
                    self.ack = self.applied
        report(label, start, scanned, generated, size, s, r)
        assert before == state(s)
        assert (self.ack == self.tip) == (fault is None)
        assert (self.applied == self.tip) == (fault not in {"cut", "missing"})
        return size

    def complete(self):
        return (self.tip == self.ack == self.applied and self.tip is not None
                and all(state(self.s)[n][0] == state(self.r)[n][0] for n in REPOS)
                and scan(self.s, True) == self.tree == scan(self.r, False))

    def collect(self, name):
        a, b = (h / "ws" / name for h in (self.s, self.r))
        before = state(self.s)
        start = counters()
        tip = git(a, "rev-parse", "HEAD")
        base = git(b, "rev-parse", "HEAD")
        scanned = counters()
        path = self.bundle.with_name(name + ".bundle")
        git(a, "bundle", "create", path, "refs/heads/" + name, "^" + base)
        generated = counters()
        git(b, "bundle", "unbundle", path)
        git(b, "reset", "--mixed", tip)
        assert git(b, "rev-parse", "HEAD") == tip
        report("collect-" + name, start, scanned, generated, path.stat().st_size, self.s, self.r)
        assert state(self.s) == before

    def compact(self):
        assert self.complete()
        start = counters()
        self.tip = sync(self.s, "commit-tree", self.tree, "-m", "checkpoint")
        checkpoint = subprocess.check_output(
            ["git", "cat-file", "commit", self.tip], cwd=self.s / "sync", env=ENV)
        assert sync(self.r, "hash-object", "-w", "-t", "commit", "--stdin",
                    data=checkpoint) == self.tip
        for host in (self.s, self.r):
            sync(host, "update-ref", "refs/heads/live", self.tip)
            sync(host, "reflog", "expire", "--expire=now", "--all")
            sync(host, "gc", "--prune=now")
            if host == self.s:
                mid = counters()
        self.ack = self.applied = self.tip
        report("gc", start, start, mid, len(checkpoint), self.s, self.r)
        assert self.complete()


def diff(wd):
    # Fixture paths are simple ASCII. Mirror GitCli::diff_status selection.
    idx = wd.parents[1] / "diff.index"
    git(wd, "read-tree", "HEAD", index=idx)
    paths = [line[3:] for line in git(wd, "status", "--porcelain", "-uall").splitlines()]
    if paths:
        git(wd, "add", "-A", "--", *paths, index=idx)
    base = git(wd, "merge-base", "main", "HEAD")
    return git(wd, "diff", "--cached", "-M", "--numstat", base, index=idx)


def exercise(root):
    seed(root)
    m = Mirror(root)
    ws, out = m.s / "ws", m.r / "ws"
    a, b = (ws / n for n in REPOS)
    local = ws / ".lvk/local"
    put(ws / "AGENTS.md", b"start")
    put(local / "note", b"start")
    put(root / "outside/file", b"outside")
    for name in ("cache", "persistent"):
        link = ws / ".lvk/shared" / name
        link.parent.mkdir(exist_ok=True)
        link.symlink_to(root / "outside")
    (local / "escape").symlink_to(root / "outside")
    (a / "escape").symlink_to(root / "outside/file")
    for path in (a / ".env", b / "target/file", a / "test.pid", local / "test.db",
                 local / ".git/config", local / ".ssh/id_rsa", local / "node_modules/file"):
        put(path, b"sentinel")
    inputs = list(files(ws, True))
    print(len(inputs), sum((ws / p).stat().st_size for p in inputs), file=sys.stderr)
    ROWS.writerow("case scan_ms generate_ms apply_ms cpu_ms rchar wchar bundle_B send_B recv_B".split())
    m.tick("initial")
    assert not any((out / p).exists() for p in (
        "alpha/.env", "beta/target/file", "alpha/test.pid", ".lvk/local/test.db",
        ".lvk/local/.git/config", ".lvk/local/.ssh", ".lvk/local/node_modules",
        ".lvk/shared", "alpha/escape", ".lvk/local/escape"))
    assert not any(row.startswith("160000") for row in sync(m.s, "ls-tree", "-r", m.tip).splitlines())
    assert m.complete()
    assert not m.tick("idle")
    assert "escape" in diff(a) and "escape" not in diff(out / "alpha")
    (a / "escape").unlink()
    for wd in (a, b):
        put(wd / "new.txt", b"staged\n")
        git(wd, "add", "new.txt")
        put(wd / "new.txt", b"one\ntwo\n")
        put(wd / "extra.txt", b"untracked\n")
        with (wd / "README.md").open("ab") as f:
            f.write(b"edit\n")
    put(local / "note", b"update")
    put(ws / "AGENTS.md", b"update")
    m.tick("few")
    assert (out / ".lvk/local/note").read_bytes() == b"update"
    assert (out / "AGENTS.md").read_bytes() == b"update"
    for name in REPOS:
        stats = diff(ws / name)
        print(name, stats, file=sys.stderr)
        assert stats == diff(out / name)
        git(ws / name, "add", "new.txt", "README.md")
        git(ws / name, "commit", "-m", "development")
    assert not m.tick("head-only") and not m.complete()
    for name in REPOS:
        m.collect(name)
        assert diff(ws / name) == diff(out / name) == stats
        assert m.complete() == (name == "beta")
    # A new commit introduces a path ignored by the receiver's older HEAD.
    put(a / "tracked.pid", b"tracked\n")
    git(a, "add", "-f", "tracked.pid")
    git(a, "commit", "-m", "tracked ignored path")
    m.tick("ignored")
    assert (out / "alpha/tracked.pid").read_bytes() == b"tracked\n"
    assert "tracked.pid" in diff(a) and "tracked.pid" not in diff(out / "alpha")
    m.collect("alpha")
    assert diff(a) == diff(out / "alpha") and m.complete()
    for wd in (a, b):
        (wd / "extra.txt").unlink()
        put(wd / "new.txt", b"updated\n")
    (local / "note").unlink()
    (ws / "AGENTS.md").unlink()
    put(a / "run.sh", b"#!/bin/sh\r\n")
    (a / "run.sh").chmod(0o755)
    m.tick("explicit")
    assert (out / "alpha/run.sh").read_bytes() == b"#!/bin/sh\r\n"
    assert (out / "alpha/run.sh").stat().st_mode & 0o100
    assert not (out / ".lvk/local/note").exists() and not (out / "AGENTS.md").exists()
    rng = random.Random(788)
    large = b / "random.bin"
    put(large, rng.randbytes(16 << 20))
    m.tick("large")
    assert not m.tick("large-idle")
    for i in range(10):
        put(a / "new.txt", f"edit {i}\n".encode())
        assert m.tick(f"edit-{i}") < 16384
    for i in range(4):
        put(large, rng.randbytes(16 << 20))
        m.tick(f"rewrite-{i}")
    large.unlink()
    for wd in (a, b):
        for i in range(1000):
            put(wd / "many" / str(i), rng.randbytes(4096))
    m.tick("bulk")
    for wd in (a, b):
        shutil.rmtree(wd / "many")
        (wd / "README.md").unlink()
    m.tick("delete")
    m.compact()
    put(local / "note", b"cut")
    m.tick("cut", "cut")
    assert not (out / ".lvk/local/note").exists() and not m.complete()
    m.tick("retry")
    put(local / "note", b"lost")
    m.tick("lost-ack", "lost")
    assert (out / ".lvk/local/note").read_bytes() == b"lost" and not m.complete()
    m.tick("duplicate")
    assert m.complete()
    # Lose the receiver's entire snapshot store, retaining its development Git.
    shutil.rmtree(m.r / "sync")
    init_store(m.r)
    m.applied = None
    (a / "run.sh").unlink()
    put(local / "note", b"resume")
    m.tick("missing", "missing")
    assert not m.complete()
    m.ack = None
    m.tick("full")
    assert m.complete()
    assert not (out / "alpha/run.sh").exists()
    # Atomic replacements while Git enumerates and hashes files.
    stop = Event()
    writes = []

    def churn():
        while not stop.wait(0.01):
            put(root / "pending", str(len(writes)).encode())
            os.replace(root / "pending", local / "note")
            writes.append(True)

    thread = Thread(target=churn)
    thread.start()
    try:
        m.tick("concurrent")
    finally:
        stop.set()
        thread.join()
    assert writes
    # Force a write after the sender read, before the receiver acknowledges.
    put(local / "note", b"in flight")
    m.tick("race", writer=lambda: put(local / "note", b"final"))
    assert not m.complete()
    m.tick("final")
    assert m.complete() and (root / "outside/file").read_bytes() == b"outside"
    print("PASS", file=sys.stderr)


if __name__ == "__main__":
    if not __debug__:
        sys.exit("Assertions required")
    with tempfile.TemporaryDirectory(dir=SOURCE.parent / ".lvk/local") as tmp:
        exercise(Path(tmp))
