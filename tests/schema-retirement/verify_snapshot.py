"""Verify a disposable SQLite backup using the built canonical migrate_compat.
Input must be an already-created snapshot, not the running instance DB.
Source is opened read-only; only copies in the disposable directory are migrated. Emits digests,
counts and schema names, never stored application values.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import sqlite3
import subprocess

RETIRED = {'tasks', 'task_attachments', 'migration_state', 'execution_process_logs',
           'access_preview_grants', 'access_preview_sessions', 'arena_groups',
           'arena_events', 'scheduled_tasks'}
REMOVED_COLUMNS = {
    'projects': {'remote_project_id'},
    'workspaces': {'task_id', 'arena_group_id', 'arena_status'},
    'local_project_metadata': {'arena_max_workspaces'},
    'node_executions': {'arena_group_id'},
}


def quote(name):
    return '"' + name.replace('"', '""') + '"'


def schema(db):
    return db.execute("SELECT type,name,tbl_name,sql FROM sqlite_schema "
                      "WHERE name NOT LIKE 'sqlite_%' ORDER BY type,name").fetchall()


def fingerprint(db, table, columns):
    query = 'SELECT ' + ','.join(map(quote, columns)) + ' FROM ' + quote(table)
    if table == 'scratch':
        query += " WHERE scratch_type != 'PREVIEW_SETTINGS'"
    # Sort row hashes so rowid/order changes during table rebuild do not matter.
    hashes = []
    for row in db.execute(query):
        encoded = json.dumps([{'blob': v.hex()} if isinstance(v, bytes) else v
                              for v in row], ensure_ascii=False).encode()
        hashes.append(hashlib.sha256(encoded).digest())
    return {'rows': len(hashes), 'sha256': hashlib.sha256(b''.join(sorted(hashes))).hexdigest()}


def verify(snapshot, directory, binary):
    directory.mkdir(parents=True, exist_ok=True)
    updated = directory / 'updated.sqlite'
    fresh = directory / 'fresh.sqlite'
    if updated.exists() or fresh.exists():
        raise ValueError('use an empty disposable verification directory')
    source = sqlite3.connect(snapshot.resolve().as_uri() + '?mode=ro', uri=True)
    before_schema = schema(source)
    before_objects = dict(source.execute("SELECT type,count(*) FROM sqlite_schema WHERE name NOT IN ('sqlite_stat1','sqlite_stat4') GROUP BY type"))
    migration_history = source.execute("SELECT version,checksum FROM _sqlx_migrations ORDER BY version").fetchall()
    expected = {}
    retired_counts = {}
    for kind, table, _, _ in before_schema:
        if kind != 'table':
            continue
        if table in RETIRED:
            retired_counts[table] = source.execute('SELECT count(*) FROM ' + quote(table)).fetchone()[0]
            continue
        if table == '_sqlx_migrations':
            continue
        columns = [r[1] for r in source.execute('PRAGMA table_info(' + quote(table) + ')')
                   if r[1] not in REMOVED_COLUMNS.get(table, set())]
        expected[table] = (columns, fingerprint(source, table, columns))
    target = sqlite3.connect(updated)
    source.backup(target)
    target.close()
    source.close()
    for path in (updated, fresh):
        path.touch(exist_ok=True)
        subprocess.run([str(binary.resolve())], check=True,
                       env={**os.environ, 'DATABASE_URL': 'sqlite:' + str(path.resolve())})
    with sqlite3.connect(updated) as migrated, sqlite3.connect(fresh) as empty:
        migration_sql = Path(__file__).resolve().parents[2] / 'crates/db/migrations/20261126010000_retire_upstream_schema.sql'
        expected_checksum = hashlib.sha384(migration_sql.read_bytes()).digest()
        actual_checksum = migrated.execute('SELECT checksum FROM _sqlx_migrations WHERE version=20261126010000').fetchone()[0]
        assert actual_checksum == expected_checksum, 'migrator binary embeds stale migration SQL'
        after_schema = schema(migrated)
        after_objects = dict(migrated.execute("SELECT type,count(*) FROM sqlite_schema WHERE name NOT IN ('sqlite_stat1','sqlite_stat4') GROUP BY type"))
        assert migrated.execute('SELECT version,checksum FROM _sqlx_migrations WHERE version < 20261126010000 ORDER BY version').fetchall() == migration_history
        assert after_schema == schema(empty), 'fresh and upgraded schemas differ'
        checks = {}
        for label, db in [('updated', migrated), ('fresh', empty)]:
            assert db.execute('PRAGMA integrity_check').fetchall() == [('ok',)]
            assert db.execute('PRAGMA foreign_key_check').fetchall() == []
            checks[label] = 'integrity_check and foreign_key_check passed'
        for table, (columns, old) in expected.items():
            new = fingerprint(migrated, table, columns)
            assert old == new, f'current data changed: {table}'
        assert not RETIRED.intersection(r[1] for r in after_schema)
        assert migrated.execute("SELECT count(*) FROM scratch WHERE scratch_type='PREVIEW_SETTINGS'").fetchone()[0] == 0
    return {'retired_row_counts': retired_counts, 'checks': checks,
            'schema_equal': True, 'current_data': {k: v[1] for k, v in expected.items()},
            'before_objects': before_objects, 'after_objects': after_objects}


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--snapshot', required=True, type=Path)
    parser.add_argument('--directory', required=True, type=Path)
    parser.add_argument('--migrator', required=True, type=Path)
    args = parser.parse_args()
    result = verify(args.snapshot, args.directory, args.migrator)
    (args.directory / 'verification.json').write_text(json.dumps(result, indent=2) + '\n')
    print(json.dumps({k: v for k, v in result.items() if k != 'current_data'}, indent=2))
