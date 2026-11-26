# Reused process/idle/backup primitives from the reviewed dev controller.
import fcntl, hashlib, json, os, pathlib, select, shutil, signal, sqlite3, time, urllib.request, uuid
from contextlib import closing

P = pathlib.Path
DEV = P(__file__).resolve().parent
PORT = 4020


def configure(instance, port):
    global DEV, PORT
    DEV = P(instance)
    PORT = port


class Refuse(Exception):
    pass


class Busy(Refuse):
    """Transient physical occupancy; never an authorization or integrity failure."""


def need_idle(ok, why):
    if not ok:
        raise Busy(why)


def need(ok, why):
    if not ok:
        raise Refuse(why)


def digest(p):
    with P(p).open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def verify_embedding_payload(root, manifest):
    need(isinstance(manifest, dict) and bool(manifest), "Invalid embedding payload")
    need(root.is_dir() and not root.is_symlink(), "Embedding payload directory missing")
    files = {}
    for entry in root.rglob("*"):
        need(not entry.is_symlink() and not entry.stat().st_mode & 0o022,
             "Aliased or writable embedding payload")
        if entry.is_dir():
            continue
        need(entry.is_file(), "Unexpected embedding payload entry")
        files[entry.relative_to(root).as_posix()] = entry
    need(files.keys() == manifest.keys(), "Embedding payload files differ from manifest")
    for name, entry in files.items():
        need(digest(entry) == manifest[name], "Embedding payload hash mismatch")


def readjson(p):
    return json.loads(P(p).read_text())


def save(p, j):
    with P(p).open("x") as f:
        json.dump(j, f, indent=2)
        f.flush()
        os.fsync(f.fileno())


def atomic(p, data):
    tmp = p.with_name(p.name + ".switch-" + uuid.uuid4().hex)
    with tmp.open("xb") as f:
        if p.exists():
            os.fchmod(f.fileno(), p.stat().st_mode & 0o777)
        f.write(data)
        f.flush()
        os.fsync(f.fileno())
    os.replace(tmp, p)
    fd = os.open(p.parent, os.O_DIRECTORY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def identity(pid):
    p = P("/proc") / str(pid)
    s = (p / "stat").read_text().rsplit(")", 1)[1].split()
    return {
        "pid": pid,
        "start": s[19],
        "boot": P("/proc/sys/kernel/random/boot_id").read_text().strip(),
        "exe": os.readlink(p / "exe"),
        "cwd": os.readlink(p / "cwd"),
    }


def same(a, b):
    return all(a.get(k) == b.get(k) for k in ["pid", "start", "boot", "exe", "cwd"])


def descendants(pid):
    rows = {}
    for p in P("/proc").iterdir():
        if not p.name.isdigit():
            continue
        try:
            stat = (p / "stat").read_text().rsplit(")", 1)[1].split()
            # A pidfd becomes readable at exit, before the parent necessarily
            # reaps its zombie. Zombies cannot hold FDs or perform work.
            if stat[0] != "Z":
                rows[int(p.name)] = int(stat[1])
        except (FileNotFoundError, ProcessLookupError):
            pass
    found = {pid}
    while True:
        n = found | {p for p, parent in rows.items() if parent in found}
        if n == found:
            return found - {pid}
        found = n


def listeners():
    rows = []
    for family in ["tcp", "tcp6"]:
        for line in P("/proc/net/" + family).read_text().splitlines()[1:]:
            f = line.split()
            if f[3] == "0A" and int(f[1].split(":")[1], 16) == PORT:
                rows.append((f[1], f[9]))
    return rows


def owns_port(pid):
    socks = set()
    for fd in (P("/proc") / str(pid) / "fd").iterdir():
        try:
            socks.add(os.readlink(fd))
        except FileNotFoundError:
            pass
    rows = listeners()
    return (
        len(rows) == 1
        and rows[0][0] == f"0100007F:{PORT:04X}"
        and "socket:[" + rows[0][1] + "]" in socks
    )


class NR(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *a, **k):
        return None


def get_bytes(path):
    token = (DEV / "data/access-internal.token").read_text().strip()
    req = urllib.request.Request(
        f"http://127.0.0.1:{PORT}" + path, headers={"X-LVK-Internal-Token": token}
    )
    with urllib.request.build_opener(NR).open(req, timeout=5) as r:
        content = r.read(16 * 1024 * 1024 + 1)
        need(len(content) <= 16 * 1024 * 1024, "Instance response exceeds limit")
        return content


def get(path):
    return json.loads(get_bytes(path))


def ro(path):
    c = sqlite3.connect(P(path).resolve().as_uri() + "?mode=ro", uri=True, timeout=3)
    c.execute("PRAGMA query_only=ON")
    return closing(c)


def idle(server_pid, *, allow_children=False):
    """Physical occupancy only; work eligibility is the caller's responsibility.

    Historical Run/registry/Integration/delivery states are not process identities.
    Never require rewriting them to deploy. The caller coordinates work/schedules
    and attests --no-new-work. Actual switching stops proven children; dry-run
    still refuses them. External instance/data users remain hard guards, rechecked
    inside the pidfd-bound stop after every captured child has exited.
    """
    children = descendants(server_pid)
    if not allow_children:
        need_idle(not children, "Dev has child processes; finish them first")
    pre_stop_writers(server_pid, allowed_pids=children if allow_children else ())


def process_files(p):
    # exec/exit can briefly revoke procfs access even for the same UID. Retry a
    # bounded observation; never silently ignore a persistently unreadable process.
    for attempt in range(20):
        try:
            if (p / "stat").read_text().rsplit(")", 1)[1].split()[0] == "Z":
                return {}, []
            env = dict(
                x.split(b"=", 1)
                for x in (p / "environ").read_bytes().split(b"\0")
                if b"=" in x
            )
            targets = []
            for fd in (p / "fd").iterdir():
                try:
                    targets.append(os.readlink(fd))
                except FileNotFoundError:
                    pass
            return env, targets
        except FileNotFoundError:
            return {}, []
        except (PermissionError, ProcessLookupError):
            time.sleep(0.01)
    raise Refuse("Cannot inspect live process")


def stopped():
    need(not listeners(), "Instance port still in use")
    for p in P("/proc").iterdir():
        if not p.name.isdigit() or int(p.name) == os.getpid():
            continue
        env, targets = process_files(p)
        need(
            env.get(b"LVK_INSTANCE_DIR") != str(DEV).encode(),
            f"Instance process remains: PID {p.name}",
        )
        need(
            not any(t.startswith(str(DEV / "data") + "/") for t in targets),
            f"Instance data open by PID {p.name}",
        )
    # The caller's no-new-work coordination excludes actors opening new FDs later.


def pre_stop_writers(allowed_pid, *, allowed_pids=()):
    for p in P("/proc").iterdir():
        if not p.name.isdigit() or int(p.name) in {os.getpid(), allowed_pid, *allowed_pids}:
            continue
        env, targets = process_files(p)
        need_idle(
            env.get(b"LVK_INSTANCE_DIR") != str(DEV).encode(),
            f"Other instance process remains: PID {p.name}",
        )
        need_idle(
            not any(t.startswith(str(DEV / "data") + "/") for t in targets),
            f"Other instance data reader/writer: PID {p.name}",
        )


def stop(want, expected_hash, require_port=True, *, operation=None):
    pid = want["pid"]
    fd = os.pidfd_open(pid)
    try:
        need(same(identity(pid), want), "PID identity changed")
        need(
            digest(f"/proc/{pid}/exe") == expected_hash, "Live executable hash changed"
        )
        if require_port:
            need(owns_port(pid), "Instance port does not belong to expected dev")
        import process_drain
        process_drain.terminate(want, fd, operation)
        deadline = time.monotonic() + 60
        while not select.select([fd], [], [], 0)[0]:
            need(not descendants(pid), "New child during server shutdown; no backup/cutover")
            need(time.monotonic() < deadline, "TERM timeout; no server SIGKILL, no automatic recovery")
            select.select([fd], [], [], min(.05, max(0, deadline - time.monotonic())))
    finally:
        os.close(fd)
    # SQLx/process shutdown may take a moment to close all descriptors.
    stopped()


def tree_manifest(root):
    result = {}
    for p in sorted(root.rglob("*")):
        name = str(p.relative_to(root))
        if p.is_symlink():
            result[name] = {"link": os.readlink(p)}
        elif p.is_file():
            result[name] = {"sha256": digest(p), "bytes": p.stat().st_size}
    return result


def verify_tree(root, manifest):
    need(tree_manifest(root) == manifest, "Backup data manifest mismatch")


def backup_data(source, dest):
    need(not dest.exists(), "Backup destination already exists")
    shutil.copytree(
        source,
        dest,
        symlinks=True,
        ignore=lambda d, n: [
            x
            for x in n
            if P(d) == source
            and x
            in (
                "db.v2.sqlite",
                "db.v2.sqlite-wal",
                "db.v2.sqlite-shm",
                "db.v2.sqlite-journal",
            )
        ],
    )
    with ro(source / "db.v2.sqlite") as src, closing(
        sqlite3.connect(dest / "db.v2.sqlite")
    ) as dst:
        src.backup(dst)
        need(
            dst.execute("PRAGMA journal_mode=DELETE").fetchone()[0] == "delete",
            "Backup must be standalone, without WAL",
        )
    with ro(dest / "db.v2.sqlite") as c:
        need(
            c.execute("PRAGMA integrity_check").fetchall() == [("ok",)],
            "Backup integrity failed",
        )
        need(
            not c.execute("PRAGMA foreign_key_check").fetchall(),
            "Backup FK check failed",
        )
    return tree_manifest(dest)
