#!/usr/bin/env python3
"""Measure board SQL and Python JSON encoding, never live HTTP or live databases.

Default: deterministic anonymous 510-Issue fixture (377 archived), then longer
bodies and more unrelated archived Issues. --snapshot accepts an already isolated
consistent snapshot; it is opened read-only and backed up into a disposable copy.
Only aggregate results are printed. No row values, titles, bodies or IDs leave
memory. The caller must provide a task-owned --work-dir outside the repository.
All work holds the LOCAL-513 performance lock exclusively.
"""

import argparse
import contextlib
import fcntl
import gzip
import hashlib
import json
import math
import os
from pathlib import Path
import re
import sqlite3
import statistics
import sys
import tempfile
import time
import uuid


ROOT = Path(__file__).resolve().parents[2]
SOURCE = ROOT / "crates/server/src/routes/local_remote.rs"
PROJECT = uuid.UUID(int=1).bytes


def query(name):
    function = SOURCE.read_text().split(f"async fn {name}(", 1)[1]
    return re.search(r'r#"(.*?)"#', function, re.S).group(1)


def fixture(db, archived, body_length):
    # Relevant read schema and indexes from the existing migrations. No proposed
    # sort index, write triggers, or unrelated application tables are introduced.
    db.executescript("""
        CREATE TABLE local_issues (
            id BLOB PRIMARY KEY, project_id BLOB NOT NULL,
            issue_number INTEGER NOT NULL, simple_id TEXT NOT NULL,
            status_id BLOB NOT NULL, title TEXT NOT NULL, description TEXT,
            priority TEXT, start_date TEXT, target_date TEXT, completed_at TEXT,
            sort_order REAL NOT NULL, parent_issue_id BLOB,
            parent_issue_sort_order REAL, extension_metadata TEXT NOT NULL,
            creator_user_id BLOB, created_at TEXT NOT NULL, updated_at TEXT NOT NULL,
            archived INTEGER NOT NULL DEFAULT 0,
            UNIQUE(project_id, issue_number), UNIQUE(project_id, simple_id)
        );
        CREATE INDEX idx_local_issues_project_id ON local_issues(project_id);
        CREATE INDEX idx_local_issues_status_id ON local_issues(status_id);
        CREATE INDEX idx_local_issues_parent_issue_id ON local_issues(parent_issue_id);
        CREATE INDEX idx_local_issues_archive ON local_issues(project_id, archived);
        CREATE TABLE local_issue_relationships (
            id BLOB PRIMARY KEY, issue_id BLOB NOT NULL,
            related_issue_id BLOB NOT NULL, relationship_type TEXT NOT NULL,
            created_at TEXT NOT NULL
        );
        CREATE INDEX idx_local_issue_relationships_issue_id
            ON local_issue_relationships(issue_id);
        CREATE INDEX idx_local_issue_relationships_related_issue_id
            ON local_issue_relationships(related_issue_id);
    """)
    for number in range(1, 134 + archived):
        # Stable prefixes ensure increasing body length does not alter previews.
        block = "\n".join(
            f"Anonymous requirement {i}: {hashlib.sha256(f'{number}/{i}'.encode()).hexdigest()}"
            for i in range(64)
        )
        body = (block * (body_length // len(block) + 1))[:body_length]
        values = (
            uuid.UUID(int=number + 100).bytes, PROJECT, number, f"TEST-{number}",
            uuid.UUID(int=2).bytes, f"Anonymous issue {number}", body,
            None, None, None, None, float(number), None, None, "null", None,
            "2026-11-26T00:00:00Z", "2026-11-26T00:00:00Z", int(number > 133),
        )
        db.execute("INSERT INTO local_issues VALUES (" + ",".join("?" * len(values)) + ")", values)
    # Two archived endpoints are needed by active cards: a parent and a blocker.
    db.execute("UPDATE local_issues SET parent_issue_id=? WHERE issue_number=1",
               (uuid.UUID(int=234).bytes,))
    db.execute("INSERT INTO local_issue_relationships VALUES (?, ?, ?, 'blocking', ?)",
               (uuid.UUID(int=3).bytes, uuid.UUID(int=235).bytes,
                uuid.UUID(int=102).bytes, "2026-11-26T00:00:00Z"))
    db.commit()


def encode(rows):
    issues = []
    for row in rows:
        item = dict(row)
        for key, value in item.items():
            if isinstance(value, bytes):
                item[key] = str(uuid.UUID(bytes=value))
        item["archived"] = bool(item["archived"])
        try:
            item["extension_metadata"] = json.loads(item["extension_metadata"])
        except (TypeError, json.JSONDecodeError):
            item["extension_metadata"] = None
        issues.append(item)
    return json.dumps({"issues": issues}, ensure_ascii=False, separators=(",", ":")).encode()


def value_bytes(rows):
    # SQL values, not JSON or on-disk page size. Mirrors the audit convention:
    # UTF-8 text bytes, raw blob bytes, 8 bytes/numeric value, zero bytes/NULL.
    return sum(
        len(v.encode()) if isinstance(v, str) else len(v) if isinstance(v, bytes)
        else 0 if v is None else 8
        for row in rows for v in row
    )


def distribution(samples):
    ordered = sorted(samples)
    return {"median_ms": round(statistics.median(samples), 4),
            "p95_ms": round(ordered[math.ceil(len(ordered) * .95) - 1], 4)}


def host_sample():
    def cpu():
        return [int(v) for v in Path("/proc/stat").read_text().splitlines()[0].split()[1:9]]

    start = cpu()
    time.sleep(1)
    delta = [b - a for a, b in zip(start, cpu())]
    return {
        "cpu_busy_percent": round((1 - delta[3] / sum(delta)) * 100, 2),
        "cpu_iowait_percent": round(delta[4] / sum(delta) * 100, 2),
        "pressure": {kind: Path(f"/proc/pressure/{kind}").read_text().strip()
                     for kind in ("cpu", "memory", "io")},
    }


def measure(db, sql, params, iterations):
    for _ in range(3):
        db.execute(sql, params).fetchall()
    sql_ms, encode_ms = [], []
    for _ in range(iterations):
        start = time.perf_counter()
        rows = db.execute(sql, params).fetchall()
        fetched = time.perf_counter()
        payload = encode(rows)
        encoded = time.perf_counter()
        sql_ms.append((fetched - start) * 1000)
        encode_ms.append((encoded - fetched) * 1000)
    return {
        "rows": len(rows), "archived_rows": sum(bool(r["archived"]) for r in rows),
        "sql_value_bytes": value_bytes(rows), "json_bytes": len(payload),
        "gzip_level6_bytes": len(gzip.compress(payload, compresslevel=6, mtime=0)),
        "sql": distribution(sql_ms), "python_json_encode": distribution(encode_ms),
        "sql_plus_python_json": distribution([a + b for a, b in zip(sql_ms, encode_ms)]),
        "query_plan": [r[3] for r in db.execute("EXPLAIN QUERY PLAN " + sql, params)],
    }


def run(db, project, iterations):
    db.row_factory = sqlite3.Row
    before = query("list_project_issues")
    after = query("list_project_issue_summaries")
    result = {"sqlite_settings": {
        pragma: db.execute(f"PRAGMA {pragma}").fetchone()[0]
        for pragma in ("journal_mode", "synchronous", "cache_size", "page_size")
    }}
    for label, sql, params in (("before", before, (project,)),
                               ("after_active", after, (project, False, None)),
                               ("after_all", after, (project, True, None))):
        result[label] = measure(db, sql, params, iterations)
    result["sql_sha256"] = {"before": hashlib.sha256(before.encode()).hexdigest(),
                             "after": hashlib.sha256(after.encode()).hexdigest()}
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--work-dir", type=Path, required=True)
    parser.add_argument("--snapshot", type=Path)
    parser.add_argument("--iterations", type=int, default=30)
    parser.add_argument("--max-cpu-busy", type=float, default=50)
    args = parser.parse_args()
    if args.iterations < 1:
        parser.error("iterations must be positive")
    if not 0 < args.max_cpu_busy <= 100:
        parser.error("max-cpu-busy must be in (0, 100]")
    args.work_dir.mkdir(parents=True, exist_ok=True)
    report = {"kind": "SQL and Python serialization only; NOT HTTP or Rust API latency",
              "sqlite": sqlite3.sqlite_version, "iterations": args.iterations,
              "warmups": 3, "cpu_count": os.cpu_count(),
              "max_cpu_busy_before_percent": args.max_cpu_busy,
              "compression": "offline gzip level 6; NOT measured transport bytes",
              "fixture_schema": "relevant read tables/indexes; no write triggers",
              "scenarios": {}}
    with open("/tmp/lvk-513-followups-heavy.lock", "a") as lock:
        report["postponed_host_samples"] = []
        while True:
            fcntl.flock(lock, fcntl.LOCK_EX)
            sample = host_sample()
            if sample["cpu_busy_percent"] <= args.max_cpu_busy:
                report["host_before"] = sample
                break
            report["postponed_host_samples"].append(sample)
            fcntl.flock(lock, fcntl.LOCK_UN)
            print("Host busy; released performance lock and postponing measurement",
                  file=sys.stderr, flush=True)
            time.sleep(5)
        report["loadavg_before"] = os.getloadavg()
        with tempfile.TemporaryDirectory(prefix="issue-list-", dir=args.work_dir) as temp:
            if args.snapshot:
                # Only an explicitly supplied isolated snapshot is supported.
                with contextlib.closing(sqlite3.connect(
                    args.snapshot.resolve().as_uri() + "?mode=ro", uri=True
                )) as src, contextlib.closing(sqlite3.connect(Path(temp) / "copy.sqlite")) as db:
                    src.backup(db)
                    db.execute("PRAGMA journal_mode=WAL")
                    db.execute("PRAGMA synchronous=FULL")
                    db.execute("PRAGMA query_only=ON")
                    project = db.execute("SELECT project_id FROM local_issues GROUP BY project_id ORDER BY COUNT(*) DESC LIMIT 1").fetchone()[0]
                    report["scenarios"]["isolated_snapshot"] = run(db, project, args.iterations)
            else:
                for label, archives, length in (("baseline", 377, 4000),
                                                 ("long_bodies", 377, 40000),
                                                 ("more_archived", 3770, 4000)):
                    with contextlib.closing(sqlite3.connect(Path(temp) / f"{label}.sqlite")) as db:
                        db.execute("PRAGMA journal_mode=WAL")
                        db.execute("PRAGMA synchronous=FULL")
                        fixture(db, archives, length)
                        report["scenarios"][label] = run(db, PROJECT, args.iterations)
                base = report["scenarios"]["baseline"]["after_active"]
                for label in ("long_bodies", "more_archived"):
                    candidate = report["scenarios"][label]["after_active"]
                    for field in ("rows", "sql_value_bytes", "json_bytes", "gzip_level6_bytes"):
                        assert candidate[field] == base[field], (label, field)
                report["bounded_active_payload_assertions"] = "passed"
        report["loadavg_after"] = os.getloadavg()
        report["host_after"] = host_sample()
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()
