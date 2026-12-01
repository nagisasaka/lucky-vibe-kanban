#!/usr/bin/env python3
"""Workspace-owned foreground preview. Invoke via LVK managed DevServer only."""
import fcntl
import hashlib
import json
import os
from pathlib import Path
import signal
import socket
import subprocess
import sys
import time


def supervise(commands, env):
    children = []
    stopping = False

    def request_stop(_signal, _frame):
        nonlocal stopping
        stopping = True

    for sig in (signal.SIGINT, signal.SIGTERM):
        signal.signal(sig, request_stop)
    try:
        for command, cwd in commands:
            if stopping:
                break
            children.append(subprocess.Popen(command, cwd=cwd, env=env))
        while not stopping and all(child.poll() is None for child in children):
            time.sleep(0.2)
    finally:
        for child in children:
            if child.poll() is None:
                child.terminate()
        deadline = time.monotonic() + 8
        for child in children:
            try:
                child.wait(timeout=max(0, deadline - time.monotonic()))
            except subprocess.TimeoutExpired:
                child.kill()
                child.wait()
    return 0 if stopping else next((child.returncode for child in children if child.returncode), 1)


def check_managed(instance, owner, preview):
    if os.getpgrp() != os.getpid():
        raise RuntimeError('Invoke this launcher with exec as the managed DevServer group leader')
    data = instance / 'data'
    if (not instance.is_relative_to(preview.resolve()) or owner.is_relative_to(instance)
            or instance.is_relative_to(owner / 'data') or data.resolve() != data
            or not (data / 'db.v2.sqlite').is_file()):
        raise RuntimeError('Preview requires a separate instance and fixture DB')


def main():
    repo = Path(__file__).resolve().parents[1]
    preview = repo.parent / '.lvk/local/ui4-preview'
    server = repo / 'target/debug/server'
    commands = [
        ([str(server)], repo),
        (['node', 'node_modules/vite/bin/vite.js', '--config',
          str(repo / 'scripts/ui4-preview.vite.config.mjs')], repo / 'packages/local-web'),
    ]
    if sys.argv[1:] == ['--supervise']:
        env = dict(os.environ)
        instance = Path(env['LVK_INSTANCE_DIR']).resolve(strict=True)
        owner = Path(env.pop('LVK_SWITCH_PREVIEW_OWNER')).resolve(strict=True)
        check_managed(instance, owner, preview)
        # The new /proc environment now identifies this supervisor as foreign.
        os.close(int(env.pop('LVK_PREVIEW_START_FD')))
        return supervise(commands, env)

    config = json.loads((preview / 'config.json').read_text())
    instance = (preview / config['instance']).resolve()
    assert instance.is_relative_to(preview.resolve())
    assert (instance / 'data/db.v2.sqlite').is_file()
    with server.open('rb') as binary:
        assert hashlib.file_digest(binary, 'sha256').hexdigest() == config['binary_sha256'], 'Rebuilt backend needs deliberate verification/config refresh'
    subprocess.run(['git', 'diff', '--exit-code', config['backend_source_revision'], '--', 'crates', 'Cargo.toml', 'Cargo.lock'],
                   cwd=repo, check=True, stdout=subprocess.DEVNULL)
    for port in (18444, 18446):
        with socket.socket() as probe:
            probe.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
            probe.bind(('127.0.0.1', port))  # Refuse occupants; never stop them.
    env = {key: os.environ[key] for key in ('HOME', 'PATH', 'LANG') if key in os.environ}
    fixture_bin = preview / 'bin'
    assert all((fixture_bin / name).is_file() for name in ('codex', 'claude'))
    env['PATH'] = str(fixture_bin) + ':' + env['PATH']
    env.update({
        'LVK_INSTANCE_DIR': str(instance), 'HOST': '127.0.0.1',
        'PORT': '18446', 'BACKEND_PORT': '18446', 'PREVIEW_PROXY_PORT': '0',
        'LVK_ACCESS_DEPLOYMENT': 'public', 'LVK_AUTH_MODE': 'basic',
        'LVK_PUBLIC_URL': 'https://preview2.luckyvibekanban.com',
        'VITE_KANBAN_MOTION': os.environ.get('VITE_KANBAN_MOTION', 'crisp'),
        'DISABLE_WORKTREE_CLEANUP': '1',
    })
    owner = os.environ.get('LVK_MANAGED_PREVIEW_OWNER')
    if owner is None:
        return supervise(commands, env)

    owner = Path(owner).resolve(strict=True)
    check_managed(instance, owner, preview)
    # Serialize the short exec boundary with cutover. An already-running
    # preview does not hold this lock.
    with (owner / 'start.lock').open('a') as lock:
        fcntl.flock(lock, fcntl.LOCK_SH | fcntl.LOCK_NB)
        log_path = preview / 'preview.log'
        print(f'Preview logs: {log_path}', flush=True)
        fd = os.open(log_path, os.O_WRONLY | os.O_APPEND | os.O_CREAT | os.O_NOFOLLOW, 0o600)
        try:
            os.dup2(fd, sys.stdout.fileno())
            os.dup2(fd, sys.stderr.fileno())
        finally:
            os.close(fd)
        os.set_inheritable(lock.fileno(), True)
        env['LVK_PREVIEW_START_FD'] = str(lock.fileno())
        env['LVK_SWITCH_PREVIEW_OWNER'] = str(owner)
        # Keep the manager's PID, group and durable record across exec.
        os.execve(sys.executable, [sys.executable, str(Path(__file__).resolve()), '--supervise'], env)


if __name__ == '__main__':
    sys.exit(main())
