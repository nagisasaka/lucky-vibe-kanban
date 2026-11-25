//! Small, disposable engine-level regressions. These are not LVK throughput or
//! power-loss benchmarks. No application paths or inherited runtime env are used.
use std::{
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

use sqlx::{
    Connection, SqliteConnection,
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqliteSynchronous},
};

fn owned_path(dir: &tempfile::TempDir, name: &str) -> PathBuf {
    assert!(!name.contains('/') && !name.contains(".."));
    let root = dir.path().canonicalize().unwrap();
    let path = root.join(name);
    assert_eq!(path.parent().unwrap().canonicalize().unwrap(), root);
    eprintln!("disposable WAL fixture: {}", path.display());
    path
}

async fn connect(path: &Path, journal: SqliteJournalMode) -> SqliteConnection {
    SqliteConnection::connect_with(
        &SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .journal_mode(journal)
            .synchronous(SqliteSynchronous::Full)
            .busy_timeout(Duration::from_secs(5)),
    )
    .await
    .unwrap()
}

async fn fixture(conn: &mut SqliteConnection) {
    sqlx::raw_sql("CREATE TABLE fixture(id INTEGER PRIMARY KEY, value INTEGER NOT NULL); INSERT INTO fixture VALUES(1,0);")
        .execute(&mut *conn).await.unwrap();
}

async fn value(conn: &mut SqliteConnection) -> i64 {
    sqlx::query_scalar("SELECT value FROM fixture WHERE id=1")
        .fetch_one(conn)
        .await
        .unwrap()
}

async fn check_integrity(conn: &mut SqliteConnection) {
    let check: String = sqlx::query_scalar("PRAGMA integrity_check")
        .fetch_one(conn)
        .await
        .unwrap();
    assert_eq!(check, "ok");
}

#[tokio::test]
async fn long_reader_checkpoint_and_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = owned_path(&dir, "checkpoint.sqlite");
    let mut writer = connect(&path, SqliteJournalMode::Wal).await;
    let identity: (String, String) = sqlx::query_as("SELECT sqlite_version(),sqlite_source_id()")
        .fetch_one(&mut writer)
        .await
        .unwrap();
    assert_eq!(identity.0, "3.54.1");
    eprintln!("SQLx bundled SQLite: {identity:?}");
    let auto: i64 = sqlx::query_scalar("PRAGMA wal_autocheckpoint")
        .fetch_one(&mut writer)
        .await
        .unwrap();
    assert_eq!(auto, 1000);
    fixture(&mut writer).await;
    let mut reader = connect(&path, SqliteJournalMode::Wal).await;
    sqlx::query("BEGIN").execute(&mut reader).await.unwrap();
    assert_eq!(value(&mut reader).await, 0);
    for _ in 0..1010 {
        sqlx::query("UPDATE fixture SET value=value+1 WHERE id=1")
            .execute(&mut writer)
            .await
            .unwrap();
    }
    assert_eq!(value(&mut reader).await, 0, "read snapshot stays stable");
    let blocked: (i64, i64, i64) = sqlx::query_as("PRAGMA wal_checkpoint(PASSIVE)")
        .fetch_one(&mut writer)
        .await
        .unwrap();
    assert!(
        blocked.1 > blocked.2,
        "reader must pin WAL frames: {blocked:?}"
    );
    let bytes = std::fs::metadata(path.with_extension("sqlite-wal"))
        .unwrap()
        .len();
    eprintln!("pinned checkpoint={blocked:?}, WAL bytes={bytes}");
    sqlx::query("ROLLBACK").execute(&mut reader).await.unwrap();
    let drained: (i64, i64, i64) = sqlx::query_as("PRAGMA wal_checkpoint(PASSIVE)")
        .fetch_one(&mut writer)
        .await
        .unwrap();
    assert_eq!(drained.0, 0);
    assert_eq!(drained.1, drained.2);
    reader.close().await.unwrap();
    writer.close().await.unwrap();
    let mut reopened = connect(&path, SqliteJournalMode::Wal).await;
    assert_eq!(value(&mut reopened).await, 1010);
    check_integrity(&mut reopened).await;
    reopened.close().await.unwrap();
}

#[test]
fn abrupt_process_exit_recovers_committed_wal_only() {
    let dir = tempfile::tempdir().unwrap();
    let path = owned_path(&dir, "crash.sqlite");
    let output = Command::new(std::env::current_exe().unwrap())
        .env_clear()
        .env("LVK_WAL_CRASH_FIXTURE", &path)
        .args(["--exact", "crash_child", "--nocapture"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(73), "{output:?}");
    // exit() skips SqliteConnection/TempDir destructors, so the WAL remains.
    assert!(path.with_extension("sqlite-wal").exists());
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let mut reopened = connect(&path, SqliteJournalMode::Wal).await;
        assert_eq!(value(&mut reopened).await, 42);
        check_integrity(&mut reopened).await;
        reopened.close().await.unwrap();
    });
}

#[tokio::test]
async fn crash_child() {
    let Some(path) = std::env::var_os("LVK_WAL_CRASH_FIXTURE") else {
        return;
    };
    let path = PathBuf::from(path);
    assert!(path.is_absolute());
    assert_eq!(path.file_name().unwrap(), "crash.sqlite");
    assert_eq!(
        path.parent().unwrap().canonicalize().unwrap(),
        path.parent().unwrap()
    );
    assert!(!path.exists(), "child only creates a fresh fixture");
    let mut conn = connect(&path, SqliteJournalMode::Wal).await;
    fixture(&mut conn).await;
    sqlx::query("UPDATE fixture SET value=42")
        .execute(&mut conn)
        .await
        .unwrap();
    sqlx::query("BEGIN IMMEDIATE")
        .execute(&mut conn)
        .await
        .unwrap();
    sqlx::query("UPDATE fixture SET value=99")
        .execute(&mut conn)
        .await
        .unwrap();
    std::process::exit(73);
}

#[tokio::test]
async fn python_switch_backup_includes_wal_and_restores_as_standalone_delete() {
    let dir = tempfile::tempdir().unwrap();
    let source = owned_path(&dir, "source");
    std::fs::create_dir(&source).unwrap();
    let backup = owned_path(&dir, "backup");
    let restored = owned_path(&dir, "restored.sqlite");
    let db_path = source.join("db.v2.sqlite");
    let mut writer = connect(&db_path, SqliteJournalMode::Wal).await;
    fixture(&mut writer).await;
    // Pin a snapshot before the update: the committed update cannot be fully
    // checkpointed until this reader ends, including during backup.
    let mut reader = connect(&db_path, SqliteJournalMode::Wal).await;
    sqlx::query("BEGIN").execute(&mut reader).await.unwrap();
    assert_eq!(value(&mut reader).await, 0);
    sqlx::query("UPDATE fixture SET value=42")
        .execute(&mut writer)
        .await
        .unwrap();
    let pending: (i64, i64, i64) = sqlx::query_as("PRAGMA wal_checkpoint(PASSIVE)")
        .fetch_one(&mut writer)
        .await
        .unwrap();
    assert!(pending.1 > pending.2);
    let script = r#"
import importlib.util, pathlib, shutil, sqlite3, sys
source, backup, restored, module = map(pathlib.Path, sys.argv[1:])
root = source.parent.resolve(strict=True)
assert source.resolve(strict=True).parent == root
assert backup.parent.resolve(strict=True) == root and not backup.exists()
assert restored.parent.resolve(strict=True) == root and not restored.exists()
spec = importlib.util.spec_from_file_location('start_support', module)
support = importlib.util.module_from_spec(spec)
spec.loader.exec_module(support)
support.backup_data(source, backup)
shutil.copyfile(backup / 'db.v2.sqlite', restored)
with sqlite3.connect(restored) as db:
    assert db.execute('PRAGMA journal_mode').fetchone() == ('delete',)
    assert db.execute('SELECT value FROM fixture').fetchone() == (42,)
    assert db.execute('PRAGMA integrity_check').fetchall() == [('ok',)]
    assert db.execute('PRAGMA foreign_key_check').fetchall() == []
    db.execute('UPDATE fixture SET value=43')
print('Python Backup API/old-engine restore:', sqlite3.sqlite_version)
"#;
    let output = Command::new("/usr/bin/python3")
        .env_clear()
        .args(["-B", "-c", script])
        .arg(&source)
        .arg(&backup)
        .arg(&restored)
        .arg(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../deploy/developer/switch/start_support.py"),
        )
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    eprintln!("{}", String::from_utf8_lossy(&output.stdout));
    sqlx::query("ROLLBACK").execute(&mut reader).await.unwrap();
    reader.close().await.unwrap();
    writer.close().await.unwrap();
    let mut restore = connect(&restored, SqliteJournalMode::Delete).await;
    assert_eq!(value(&mut restore).await, 43);
    check_integrity(&mut restore).await;
    restore.close().await.unwrap();
}

#[tokio::test]
async fn small_delete_wal_reader_writer_comparison() {
    // Deliberately bounded. Report distributions, not a performance assertion:
    // filesystem load and scheduling dominate this small synthetic experiment.
    for (name, journal) in [
        ("delete", SqliteJournalMode::Delete),
        ("wal", SqliteJournalMode::Wal),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = owned_path(&dir, &format!("{name}.sqlite"));
        let mut writer = connect(&path, journal).await;
        fixture(&mut writer).await;
        let mut reader = connect(&path, journal).await;
        let start = Instant::now();
        let reads = async {
            let mut latencies = Vec::new();
            for _ in 0..30 {
                let start = Instant::now();
                sqlx::query("BEGIN").execute(&mut reader).await.unwrap();
                let _ = value(&mut reader).await;
                tokio::time::sleep(Duration::from_millis(2)).await;
                sqlx::query("COMMIT").execute(&mut reader).await.unwrap();
                latencies.push(start.elapsed().as_micros());
            }
            reader.close().await.unwrap();
            latencies
        };
        let writes = async {
            let mut latencies = Vec::new();
            for _ in 0..60 {
                let start = Instant::now();
                sqlx::query("UPDATE fixture SET value=value+1")
                    .execute(&mut writer)
                    .await
                    .unwrap();
                latencies.push(start.elapsed().as_micros());
            }
            assert_eq!(value(&mut writer).await, 60);
            check_integrity(&mut writer).await;
            writer.close().await.unwrap();
            latencies
        };
        let (mut reads, mut writes) = tokio::join!(reads, writes);
        reads.sort_unstable();
        writes.sort_unstable();
        eprintln!(
            "synthetic {name}: elapsed={:?}, busy/locked=0; read us p50/p95/p99={}/{}/{}, write us p50/p95/p99={}/{}/{}",
            start.elapsed(),
            reads[15],
            reads[28],
            reads[29],
            writes[30],
            writes[56],
            writes[59]
        );
    }
}
