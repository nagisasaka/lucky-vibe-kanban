//! One Worker-local supervisor per accepted ExecutionProcess. It owns the
//! process group and log writer across Worker and Main restarts.
use std::{
    fs,
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use execution_host::Target;
use executors::actions::script::{ScriptRequest, WorkerScriptObservation as Observation};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use utils::{log_msg::LogMsg, process::OwnedProcessGroup};
use uuid::Uuid;

#[derive(Serialize, Deserialize)]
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
    if offset + (end as u64) < size {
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
        let data = serde_json::to_vec(&Start {
            target,
            id,
            scripts,
        })?;
        fs::create_dir(&path)?;
        record(&path, "target", &target)?;
        // Re-enter this exact Worker even if the installed executable was
        // replaced during a long-running connection.
        let child = tokio::process::Command::new("/proc/self/exe")
            .arg("--script-host")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn();
        let mut child = match child {
            Ok(child) => child,
            Err(error) => {
                record(
                    &path,
                    "result",
                    &Observation {
                        complete: true,
                        ..Default::default()
                    },
                )?;
                return Err(error.into());
            }
        };
        let pid = child.id().context("Missing script host")?;
        record(
            &path,
            "supervisor",
            &(
                pid,
                executors::aph::process_start_identity(pid)?.context("Unverified script host")?,
            ),
        )?;
        let mut stdin = child.stdin.take().context("script host stdin")?;
        tokio::spawn(async move {
            let _ = child.wait().await;
        });
        stdin.write_all(&data).await?;
        return Ok(Value::Null);
    }
    // The launcher records the owner and supervisor identity before
    // writing any executable input to the supervisor. The same lock fences a
    // delayed start and lets recovery settle an interrupted reservation.
    if method == "script.observe" && !path.join("target").try_exists()? {
        fs::create_dir_all(&path)?;
        record(&path, "target", &target)?;
    }
    let owner: Target = serde_json::from_reader(fs::File::open(path.join("target"))?)?;
    ensure!(owner == target, "foreign script target");
    if method == "script.observe"
        && !path.join("supervisor").try_exists()?
        && !path.join("result").try_exists()?
    {
        ensure!(
            !path.join("started").try_exists()?,
            "script launch evidence missing"
        );
        record(
            &path,
            "result",
            &Observation {
                complete: true,
                ..Default::default()
            },
        )?;
    }
    if method == "script.stop" {
        fs::write(path.join("stop"), [])?;
        return Ok(Value::Null);
    }
    ensure!(
        method == "script.observe" || method == "script.status",
        "unknown script operation"
    );
    let mut observation = if path.join("result").try_exists()? {
        serde_json::from_reader(fs::File::open(path.join("result"))?)?
    } else {
        let mut state = Observation::default();
        if path.join("started").try_exists()? {
            let (pid, identity): (u32, String) =
                serde_json::from_reader(fs::File::open(path.join("started"))?)?;
            state.running = !crate::manager::exited(pid, &identity)?;
        }
        if !state.running && path.join("supervisor").try_exists()? {
            let (pid, identity): (u32, String) =
                serde_json::from_reader(fs::File::open(path.join("supervisor"))?)?;
            if crate::manager::exited(pid, &identity)? {
                if path.join("result").try_exists()? {
                    state = serde_json::from_reader(fs::File::open(path.join("result"))?)?;
                } else {
                    if path.join("started").try_exists()? {
                        let (leader, _): (u32, String) =
                            serde_json::from_reader(fs::File::open(path.join("started"))?)?;
                        ensure!(
                            !crate::manager::group_present(leader)?,
                            "Script group stop unconfirmed"
                        );
                    }
                    state.complete = true;
                }
            }
        }
        state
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

async fn run(start: Start, dir: &Path, logs: &mut fs::File) -> Result<Observation> {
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
        if dir.join("stop").try_exists()? {
            outcome.killed = true;
            break;
        }
        let mut child = script
            .spawn_on_worker(start.target.workspace_id, &root, &repos)?
            .child;
        let mut group = OwnedProcessGroup::capture(&mut child, "remote-script")?;
        let mut out = child.inner().stdout.take().context("stdout missing")?;
        let mut err = child.inner().stderr.take().context("stderr missing")?;
        let pid = child.inner().id().context("missing process")?;
        record(
            dir,
            "started",
            &(
                pid,
                executors::aph::process_start_identity(pid)?.context("unverified script")?,
            ),
        )?;
        let mut a = [0; 8192];
        let mut b = [0; 8192];
        let mut open_out = true;
        let mut open_err = true;
        let mut interval = tokio::time::interval(Duration::from_millis(150));
        let mut done = false;
        while !done || open_out || open_err {
            tokio::select! {
                status=group.wait(&mut child), if !done=>{
                    outcome.exit=status?.code().map(i64::from);
                    group.terminate(&mut child).await?;
                    done=true;
                },
                _=interval.tick(), if !done=>{
                    if dir.join("stop").try_exists()?{
                        group.terminate(&mut child).await?;
                        outcome.killed=true;
                        done=true;
                    }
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

pub async fn host() -> Result<()> {
    let start: Start = serde_json::from_reader(std::io::stdin().lock())?;
    let path = dir(start.id)?;
    let mut logs = fs::File::create_new(path.join("logs"))?;
    let result = match run(start, &path, &mut logs).await {
        Ok(outcome) => outcome,
        Err(error) => {
            writeln!(
                logs,
                "{}",
                serde_json::to_string(&LogMsg::Stderr(format!("Script failed: {error:#}")))?
            )?;
            if path.join("started").try_exists()? {
                let (pid, _): (u32, String) =
                    serde_json::from_reader(fs::File::open(path.join("started"))?)?;
                if crate::manager::group_present(pid)? {
                    bail!("script stop unconfirmed")
                }
            }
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
    Ok(())
}
