"""Stop only a pidfd-bound server's proven child tree, never process groups."""
from collections import defaultdict
import contextlib
import json
import os
import select
import signal
import subprocess
import time

import start_support as s


def processes():
    rows = {}
    for path in s.P('/proc').iterdir():
        if not path.name.isdigit():
            continue
        try:
            fields = (path / 'stat').read_text().rsplit(')', 1)[1].split()
            rows[int(path.name)] = dict(
                state=fields[0], parent=int(fields[1]), group=int(fields[2]),
                session=int(fields[3]), start=fields[19], uid=path.stat().st_uid,
            )
        except (FileNotFoundError, ProcessLookupError):
            pass
    return rows


def stable(a, b):
    return a['start'] == b['start'] and a['uid'] == b['uid']


def plan(rows, pid, seeds=(), protected=None):
    """Walk owned ancestry, cutting only validated foreign subtrees."""
    protected = protected or {}
    owner = rows[pid]['uid']
    children = defaultdict(list)
    for child, row in rows.items():
        children[row['parent']].append(child)
    targets = set()
    excluded = {}
    dev = os.fsencode(s.DEV)
    pending = [(child, None) for child in children[pid]]
    managed = registered_groups()
    # The previous manager's session can outlive its leader. A preserved
    # supervisor still inherits dev's environment on later cutovers.
    for child, registered_start in managed.items():
        row = rows.get(child)
        if (row is None or row['state'] == 'Z' or row['uid'] != owner
                or row['group'] != child or row['session'] in (child, rows[pid]['session'])):
            continue
        if rows.get(row['session'], {}).get('state', 'Z') != 'Z':
            continue
        env, _ = s.process_files(s.P(f'/proc/{child}'), include_fds=False)
        if env.get(b'LVK_INSTANCE_DIR') != dev:
            continue
        foreign = legacy_instance(child, rows, children[child])
        if foreign is not None:
            verify_registered_start(child, row, registered_start)
            excluded[child] = dict(row, legacy_preview=True)
            pending.extend((p, foreign) for p in children[child])
    detached = iter(seeds)
    while True:
        if not pending:
            seed = next(detached, None)
            if seed is None:
                break
            pending.append((seed, None))
        child, foreign = pending.pop()
        row = rows[child]
        if row['state'] == 'Z' or child in excluded:
            continue
        if child in targets:
            s.need(foreign is None, f'Pinned child entered foreign subtree: PID {child}')
            continue
        s.need(row['uid'] == owner, f'Child owner mismatch: PID {child}')
        env, _ = s.process_files(s.P(f'/proc/{child}'), include_fds=False)
        instance = env.get(b'LVK_INSTANCE_DIR')
        legacy = False
        if foreign is None:
            if instance not in (None, dev):
                foreign, legacy = foreign_root(child, row, env, pid, managed)
            elif child in managed and row['parent'] == pid and row['group'] == child:
                foreign = legacy_instance(child, rows, children[child])
                if foreign is not None:
                    verify_registered_start(child, row, managed[child])
                    legacy = True
        if foreign is not None:
            if not legacy and instance not in (None, foreign):
                s.need(instance != dev, f'Target instance in foreign subtree: PID {child}')
                foreign_directory(child, row, instance)
                foreign = instance
            excluded[child] = dict(row, legacy_preview=True) if legacy else row
        else:
            s.need(child not in protected or not stable(protected[child], row),
                   f'Foreign child ancestry changed: PID {child}')
            targets.add(child)
        pending.extend((p, foreign) for p in children[child])
    groups = {row['group'] for row in excluded.values()}
    s.need(not any(row['group'] in groups and p not in excluded and row['state'] != 'Z'
                   for p, row in rows.items()), 'Foreign process group crosses the instance boundary')
    s.need(set(seeds) <= targets, 'Pinned child changed instance')
    return targets, excluded


def foreign_directory(pid, row, instance):
    path = s.P(os.fsdecode(instance))
    data = path / 'data'
    try:
        valid = (path.is_absolute() and path.resolve() == path and path.is_dir()
                 and path.stat().st_uid == row['uid'] and not s.DEV.is_relative_to(path)
                 and not path.is_relative_to(s.DEV / 'data') and data.is_dir()
                 and data.resolve() == data and data.stat().st_uid == row['uid']
                 and not data.samefile(s.DEV / 'data'))
        if valid:
            target_db = s.DEV / 'data/db.v2.sqlite'
            peer_db = data / target_db.name
            valid = not peer_db.is_symlink() and not (
                peer_db.is_file() and target_db.is_file() and peer_db.samefile(target_db)
            )
    except (OSError, RuntimeError):
        valid = False
    s.need(valid, f'Child belongs to another instance with unconfirmed directory: PID {pid}')


def foreign_root(pid, row, env, server_pid, managed):
    instance = env[b'LVK_INSTANCE_DIR']
    foreign_directory(pid, row, instance)
    s.need(row['group'] == pid, f'Child belongs to another instance without an independent group: PID {pid}')
    if row['session'] == pid:
        return instance, False
    s.need(row['parent'] == server_pid and env.get(b'LVK_SWITCH_PREVIEW_OWNER') == os.fsencode(s.DEV)
           and pid in managed and managed[pid] in (None, f"{boot_id()}:{row['start']}"),
           f'Child belongs to another instance without a confirmed managed launcher: PID {pid}')
    return instance, managed[pid] is None


def boot_id():
    return s.P('/proc/sys/kernel/random/boot_id').read_text().strip()


def verify_registered_start(pid, row, registered_start):
    s.need(registered_start in (None, f"{boot_id()}:{row['start']}"),
           f'Managed preview registration refers to another process: PID {pid}')


def registered_groups():
    try:
        registry = s.readjson(s.DEV / 'data/runtime/agent-process-registry.json')
    except (OSError, ValueError):
        return {}
    if not isinstance(registry, dict) or registry.get('version') != 1:
        return {}
    entries = registry.get('processes')
    if not isinstance(entries, list):
        return {}
    groups = {}
    duplicates = set()
    for entry in entries:
        if not isinstance(entry, dict):
            continue
        pid = entry.get('pid')
        if type(pid) is not int or pid != entry.get('process_group_id'):
            continue
        if pid in groups:
            duplicates.add(pid)
        groups[pid] = entry.get('devserver_start')
    return {pid: start for pid, start in groups.items() if pid not in duplicates}


def legacy_instance(pid, rows, children):
    # The old supervisor inherits dev's environment and supplies the foreign
    # instance only to the programs it starts. Prove the live boundary across
    # all direct branches, using the registered PID/group as a hint.
    root = rows[pid]
    branch_instances = set()
    for child in children:
        row = rows[child]
        if row['state'] == 'Z':
            continue
        env, _ = s.process_files(s.P(f'/proc/{child}'), include_fds=False)
        instance = env.get(b'LVK_INSTANCE_DIR')
        if instance not in (None, os.fsencode(s.DEV)):
            foreign_directory(child, row, instance)
        branch_instances.add(instance)
        if row['group'] != pid or row['uid'] != root['uid']:
            branch_instances.add(None)
    foreign = branch_instances - {None, os.fsencode(s.DEV)}
    if not foreign:
        return None
    s.need(len(branch_instances) == 1, f'Ambiguous managed preview group: PID {pid}')
    return foreign.pop()


def require_legacy_shutdown_support(want):
    # Older manager binaries terminate all tracked groups on TERM, even when
    # the switch engine itself never signals those groups. Execute the exact
    # pinned image's DB-free capability command.
    try:
        pid = want['pid']
        with open(f'/proc/{pid}/exe', 'rb') as binary:
            s.need(s.same(s.identity(pid), want), 'Server identity changed before TERM')
            image_fd = binary.fileno()
            result = subprocess.run(
                ['server', 'runtime-payload'], executable=f'/proc/self/fd/{image_fd}', pass_fds=(image_fd,),
                cwd=s.DEV, env={'PATH': '/usr/bin:/bin'}, capture_output=True, timeout=20,
            )
        supported = result.returncode == 0 and json.loads(result.stdout).get('legacy_preview_shutdown') is True
    except (OSError, ValueError, AttributeError, subprocess.TimeoutExpired):
        supported = False
    s.need(supported, 'Running server cannot preserve its legacy managed preview on TERM')


def check_shutdown(pid, protected):
    rows = processes()
    if pid not in rows or rows[pid]['state'] == 'Z':
        return
    targets, excluded = plan(rows, pid, protected=protected)
    s.need(not targets and all(p in protected and stable(protected[p], row)
                               for p, row in excluded.items() if row['parent'] not in excluded),
           'New child during server shutdown; no backup/cutover')


def terminate(want, server_fd, operation=None, timeout=10):
    """Freeze the source/tree before KILL, then TERM and resume the server.

    SIGSTOP closes the child-fork window while the tree is pinned. The server
    still gets its existing graceful TERM/timeout; no server KILL is introduced.
    On refusal, resume only processes stopped here. A pinned child remains owned
    even when an exiting parent reparents it. Numeric PIDs never receive signals.
    """
    pid = want['pid']
    handles = {}
    protected = {}
    legacy = {}
    paused = set()
    server_paused = False

    def audit(handoff=False):
        if operation is not None:
            managed_legacy = {str(p): row['start'] for p, row in legacy.items() if row['parent'] == pid}
            s.atomic(operation / 'child-stop.json', json.dumps({
                'server': want, 'processes': {str(p): row for p, (_, row) in handles.items()},
                'excluded': {str(p): row for p, row in protected.items()},
                'legacy_previews': managed_legacy if handoff else {},
            }).encode())

    def capture(rows):
        known = set(handles)
        active = set()
        for child, (fd, row) in handles.items():
            if not select.select([fd], [], [], 0)[0]:
                s.need(child in rows and stable(row, rows[child]), 'Child PID identity changed')
                active.add(child)
        targets, excluded = plan(rows, pid, active, protected)
        for child, row in excluded.items():
            if row.get('legacy_preview'):
                s.need(child not in legacy or stable(legacy[child], row),
                       f'Legacy preview PID identity changed: PID {child}')
                legacy[child] = row
        protected.update(excluded)
        s.need(os.getpid() not in targets, 'Switch worker is inside target tree; cannot stop itself')
        for child in sorted(targets - known):
            handles[child] = (os.pidfd_open(child), rows[child])
        current = processes()
        s.need(pid in current and stable(rows[pid], current[pid]), 'Server identity changed')
        for child in targets - known:
            fd, row = handles[child]
            if select.select([fd], [], [], 0)[0]:
                continue
            now = current.get(child)
            s.need(now is not None and stable(row, now), 'Child PID identity changed')
            parent = now['parent']
            s.need(parent == row['parent'] and parent in current and parent in rows
                   and stable(rows[parent], current[parent]), 'Child ancestry changed before capture')
        audit()
        return targets

    try:
        rows = processes()
        s.need(pid in rows and pid != os.getpid() and s.same(s.identity(pid), want) and rows[pid]['uid'] == os.getuid(),
               'Server identity/owner changed before child stop')
        s.need(rows[pid]['state'] not in ('T', 't'), 'Server was already stopped')
        capture(rows)  # Validate all boundaries before the first signal.
        if any(row['parent'] == pid for row in legacy.values()):
            s.need(operation is not None, 'Legacy preview preservation requires a switch receipt')
            require_legacy_shutdown_support(want)
        admitted_legacy = set(legacy)
        deadline = time.monotonic() + timeout
        signal.pidfd_send_signal(server_fd, signal.SIGSTOP)
        server_paused = True
        while True:
            rows = processes()
            s.need(s.same(s.identity(pid), want), 'Server identity changed during child stop')
            targets = capture(rows)
            for child in targets:
                fd, _ = handles[child]
                if not select.select([fd], [], [], 0)[0] and rows[child]['state'] not in ('T', 't'):
                    signal.pidfd_send_signal(fd, signal.SIGSTOP)
                    paused.add(child)
            frozen = processes()
            if (frozen.get(pid, {}).get('state') == 'T'
                    and all(frozen.get(p, {}).get('state') in ('T', 't', 'Z', None) for p in targets)):
                remaining = capture(frozen)
                if remaining <= targets:
                    break
            s.need(time.monotonic() < deadline, 'Child freeze timeout; no cutover')
            time.sleep(.01)
        # The source and every live target are now frozen. Neither can fork while
        # we signal the captured tree. No PGID/session/name/cwd kill selection.
        s.need(set(legacy) <= admitted_legacy, 'New legacy preview during child stop')
        s.check_other_data_users(pid, handles, legacy)
        current = processes()
        for child, (fd, row) in handles.items():
            if not select.select([fd], [], [], 0)[0]:
                now = current.get(child)
                s.need(now is not None and stable(row, now), 'Pinned child identity changed')
        for fd, _ in handles.values():
            if not select.select([fd], [], [], 0)[0]:
                signal.pidfd_send_signal(fd, signal.SIGKILL)
        for fd, _ in handles.values():
            s.need(bool(select.select([fd], [], [], max(0, deadline - time.monotonic()))[0]),
                   'Child KILL timeout; no backup/cutover, inspect child-stop.json')
        check_shutdown(pid, protected)
        s.check_other_data_users(pid, preserved=legacy)
        s.need(s.same(s.identity(pid), want), 'Server identity changed before TERM')
        if legacy:
            audit(handoff=True)
        signal.pidfd_send_signal(server_fd, signal.SIGTERM)
        return protected, legacy
    finally:
        for child in paused:
            fd = handles[child][0]
            if not select.select([fd], [], [], 0)[0]:
                with contextlib.suppress(ProcessLookupError):
                    signal.pidfd_send_signal(fd, signal.SIGCONT)
        if server_paused:
            with contextlib.suppress(ProcessLookupError):
                signal.pidfd_send_signal(server_fd, signal.SIGCONT)
        for fd, _ in handles.values():
            os.close(fd)
