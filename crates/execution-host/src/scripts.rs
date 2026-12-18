//! Worker-owned tasks live independently of the control socket.
use std::{
    collections::HashMap,
    fs,
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use execution_host::Target;
use executors::actions::script::{ScriptRequest, WorkerScriptObservation as Observation};
use serde::Serialize;
use serde_json::{Value, json};
use tokio::io::AsyncReadExt;
use tokio_util::sync::CancellationToken;
use utils::{log_msg::LogMsg, process::OwnedProcessGroup};
use uuid::Uuid;

static RUNNING: LazyLock<Mutex<HashMap<Uuid, CancellationToken>>> = LazyLock::new(Default::default);
pub async fn shutdown() {
    for token in RUNNING.lock().unwrap().values() {
        token.cancel();
    }
    let _ = tokio::time::timeout(Duration::from_secs(10), async {
        while !RUNNING.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(50)).await
        }
    })
    .await;
}

struct Running(Uuid);
impl Drop for Running {
    fn drop(&mut self) {
        RUNNING.lock().unwrap().remove(&self.0);
    }
}

struct Start {
    target: Target,
    id: Uuid,
    scripts: Vec<ScriptRequest>,
}

fn dir(id: Uuid) -> Result<PathBuf> {
    Ok(utils::assets::asset_dir_path()?
        .join("worker")
        .join(format!("script-{id}")))
}

fn record(dir: &Path, name: &str, value: &impl Serialize) -> Result<()> {
    let file = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(file.as_file(), value)?;
    file.as_file().sync_all()?;
    file.persist(dir.join(name))?;
    Ok(())
}

fn read_logs(dir: &Path, offset: u64, out: &mut Observation) -> Result<()> {
    if !dir.join("logs").try_exists()? {
        return Ok(());
    }
    let mut file = fs::File::open(dir.join("logs"))?;
    let size = file.metadata()?.len();
    ensure!(offset <= size, "invalid script log position");
    file.seek(SeekFrom::Start(offset))?;
    let mut bytes = vec![];
    file.take(512 * 1024).read_to_end(&mut bytes)?;
    let end = bytes.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
    // A dead Worker can leave a partial last log record.
    if offset + (end as u64) < size && !(out.complete && offset + bytes.len() as u64 == size) {
        out.complete = false;
    }
    bytes.truncate(end);
    out.logs = String::from_utf8(bytes)?;
    Ok(())
}

pub async fn handle(ctx: crate::worker::Request, method: &str, input: Value) -> Result<Value> {
    let target = ctx.target;
    crate::workspace::placement(&target)?;
    let id = serde_json::from_value(input["id"].clone())?;
    let path = dir(id)?;
    let _guard = crate::manager::reservation_lock(&path)?;
    if method == "script.start" {
        let scripts = serde_json::from_value(input["scripts"].clone())?;
        fs::create_dir(&path)?;
        record(&path, "target", &target)?;
        let token = CancellationToken::new();
        RUNNING.lock().unwrap().insert(id, token.clone());
        tokio::spawn(async move {
            let _running = Running(id);
            if let Err(e) = execute(
                Start {
                    target,
                    id,
                    scripts,
                },
                token,
            )
            .await
            {
                eprintln!("Script {id}: {e:#}");
            }
        });
        return Ok(Value::Null);
    }
    if !path.try_exists()? && method == "script.observe" {
        // Fence a delayed start after an unacknowledged request.
        fs::create_dir(&path)?;
        record(&path, "target", &target)?;
    }
    let owner: Target = serde_json::from_reader(fs::File::open(path.join("target"))?)?;
    ensure!(owner == target, "foreign script target");
    let task = RUNNING.lock().unwrap().get(&id).cloned();
    if method == "script.stop" {
        if let Some(token) = task {
            token.cancel();
        }
        return Ok(Value::Null);
    }
    ensure!(
        matches!(method, "script.observe" | "script.status"),
        "unknown script operation"
    );
    let mut observation = if path.join("result").try_exists()? {
        serde_json::from_reader(fs::File::open(path.join("result"))?)?
    } else if task.is_some() {
        Observation {
            running: true,
            ..Default::default()
        }
    } else {
        Observation {
            complete: true,
            stop_unconfirmed: true,
            ..Default::default()
        }
    };
    if method == "script.observe" {
        read_logs(
            &path,
            input["offset"].as_u64().context("missing log cursor")?,
            &mut observation,
        )?;
    }
    Ok(json!(observation))
}

async fn run(start: Start, token: CancellationToken, logs: &mut fs::File) -> Result<Observation> {
    let placement = crate::workspace::placement(&start.target)?;
    let repos = placement
        .repos
        .into_iter()
        .map(|r| r.worktree_name)
        .collect::<Vec<_>>();
    let root = crate::workspace::root(start.target.workspace_id, start.target.generation)?;
    ensure!(!start.scripts.is_empty(), "empty script chain");
    let mut outcome = Observation::default();
    for script in start.scripts {
        if token.is_cancelled() {
            outcome.killed = true;
            break;
        }
        let mut child = script
            .spawn_on_worker(start.target.workspace_id, &root, &repos)?
            .child;
        let mut group = OwnedProcessGroup::capture(&mut child, "remote-script")?;
        let mut out = child.inner().stdout.take().context("stdout missing")?;
        let mut err = child.inner().stderr.take().context("stderr missing")?;
        let mut a = [0; 8192];
        let mut b = [0; 8192];
        let mut open_out = true;
        let mut open_err = true;

        let mut done = false;
        while !done || open_out || open_err {
            tokio::select! {
                status=group.wait(&mut child), if !done=>{
                    outcome.exit=status?.code().map(i64::from);
                    group.terminate(&mut child).await?;
                    done=true;
                },
                _=token.cancelled(), if !done=>{
                    group.terminate(&mut child).await?;
                    outcome.killed=true;
                    done=true;
                },
                read=out.read(&mut a),if open_out=>{
                    let n=read?;open_out=n!=0;
                    if open_out{writeln!(logs,"{}",serde_json::to_string(&LogMsg::Stdout(String::from_utf8_lossy(&a[..n]).into()))?)?;}
                },
                read=err.read(&mut b),if open_err=>{
                    let n=read?;open_err=n!=0;
                    if open_err{writeln!(logs,"{}",serde_json::to_string(&LogMsg::Stderr(String::from_utf8_lossy(&b[..n]).into()))?)?;}
                }
            }
        }
        if outcome.killed || outcome.exit != Some(0) {
            break;
        }
    }
    outcome.complete = true;
    Ok(outcome)
}

async fn execute(start: Start, token: CancellationToken) -> Result<()> {
    let path = dir(start.id)?;
    let mut logs = fs::File::create_new(path.join("logs"))?;
    let result = match run(start, token, &mut logs).await {
        Ok(outcome) => outcome,
        Err(error) => {
            writeln!(
                logs,
                "{}",
                serde_json::to_string(&LogMsg::Stderr(format!("Script failed: {error:#}")))?
            )?;
            Observation {
                complete: true,
                ..Default::default()
            }
        }
    };
    logs.sync_all()?;
    record(&path, "result", &result)
}

#[cfg(test)]
#[test]
fn script_replay_never_skips_the_tail_of_completed_output() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let line = format!(
        "{}\n",
        serde_json::to_string(&LogMsg::Stdout("Z".repeat(8192)))?
    );
    let logs = line.repeat(160);
    fs::write(dir.path().join("logs"), &logs)?;
    let mut recovered = String::new();
    for _ in 0..5 {
        let mut page = Observation {
            complete: true,
            ..Default::default()
        };
        read_logs(dir.path(), recovered.len() as u64, &mut page)?;
        assert!(page.logs.ends_with('\n'));
        recovered.push_str(&page.logs);
        if page.complete {
            break;
        }
    }
    assert_eq!(recovered, logs);
    fs::write(dir.path().join("logs"), b"ok\ntruncated")?;
    let mut page = Observation {
        complete: true,
        stop_unconfirmed: true,
        ..Default::default()
    };
    read_logs(dir.path(), 0, &mut page)?;
    assert!(page.complete);
    assert_eq!(page.logs, "ok\n");
    Ok(())
}
