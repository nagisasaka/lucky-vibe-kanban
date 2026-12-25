//! Worker-local APH ownership. Main is the only Run reducer. This private
//! receipt merely binds a one-shot Launch to the loopback process and journal.
use std::{
    collections::{HashMap, VecDeque},
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use executors::{
    aph::{journal::HostJournalReplay, *},
    executors::provider_adapter::DirectControl,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utils::process::{CancelledDescendants, CapturedDescendant};
use uuid::Uuid;

use crate::Target;

#[derive(Serialize, Deserialize)]
struct Slot {
    target: Target,
    instance: Uuid,
    session: Uuid,
    attachment: Option<(HostBootstrap, Option<HostReady>)>,
    descendants: Vec<CapturedDescendant>,
    failure: Option<String>,
}

fn save(path: &Path, value: &Slot) -> Result<()> {
    let dir = path.parent().unwrap();
    let tmp = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(tmp.as_file(), value)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path)?;
    fs::File::open(dir)?.sync_all()?;
    Ok(())
}

pub(crate) fn reservation_lock(path: &Path) -> Result<fs::File> {
    let file = fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path.with_extension("lock"))?;
    file.try_lock().context("Worker reservation in progress")?;
    Ok(file)
}

pub async fn handle(ctx: crate::worker::Request, method: &str, input: Value) -> Result<Value> {
    ensure!(method == "agent.call", "unknown Agent operation");
    let command: AgentCommand = serde_json::from_value(input)?;
    let target = ctx.target;
    let root = crate::workspace::root(target.workspace_id, target.generation)?;
    let attempt = target.attempt_id.context("missing Attempt")?;
    let run = target.run_id.context("missing Run")?;
    let path = utils::assets::asset_dir_path()?
        .join("worker")
        .join(format!("agent-{attempt}.json"));
    let response = dispatch(&path, target, root, run, attempt, command).await?;
    if response.stopped.is_some() && response.event.is_none() {
        crate::workspace::discard_drafts(&target);
    }
    Ok(serde_json::to_value(response)?)
}

async fn dispatch(
    path: &Path,
    target: Target,
    root: PathBuf,
    run: Uuid,
    attempt: Uuid,
    cmd: AgentCommand,
) -> Result<AgentResponse> {
    let AgentCommand {
        instance,
        session,
        operation,
    } = cmd;
    let mut response = AgentResponse {
        instance,
        event: None,
        error: None,
        stopped: None,
    };
    // Observe can overlap a control request. Control and Ack only read the
    // atomically published attachment and must never reserve or recover a host.
    let guard = match operation {
        AgentOperation::Control { .. } | AgentOperation::Ack { .. } => None,
        _ => Some(reservation_lock(path)?),
    };
    let mut slot: Slot = match fs::read(path) {
        Ok(data) => serde_json::from_slice(&data)?,
        Err(error) if guard.is_some() && error.kind() == ErrorKind::NotFound => {
            // A reconnect probe may win the race against a delayed Launch.
            // The tombstone fences that Launch even across a Worker restart.
            let mut slot = Slot {
                target,
                instance,
                session,
                attachment: None,
                descendants: vec![],
                failure: None,
            };
            save(path, &slot)?;
            if let AgentOperation::Launch {
                launch,
                repository_git,
                source_completion,
                issue,
            } = operation
            {
                if let Err(error) = slot
                    .launch(
                        path,
                        root,
                        *launch,
                        repository_git,
                        source_completion,
                        issue,
                    )
                    .await
                {
                    if matches!(slot.attachment, Some((_, Some(_)))) {
                        return Err(error);
                    }
                    slot.failure = Some(error.to_string());
                    save(path, &slot)?;
                }
                return Ok(response);
            }
            slot
        }
        Err(error) => return Err(error.into()),
    };
    ensure!(
        slot.target == target && slot.instance == instance && slot.session == session,
        "foreign APH reservation"
    );
    if matches!(operation, AgentOperation::Launch { .. }) {
        bail!("Launch already reserved");
    }
    let Some((bootstrap, Some(ready))) = &slot.attachment else {
        ensure!(
            matches!(operation, AgentOperation::Observe { after: 0, .. }),
            "unsent APH reservation"
        );
        if let Some((bootstrap, None)) = &slot.attachment {
            // The Worker may have stopped between spawn and persisting the
            // handshake. An unbound host cannot have received Launch.
            let _ = send_host_command(
                &bootstrap.requested_endpoint,
                &bootstrap.auth_token,
                HostCommand::ReleaseIfIdle,
            )
            .await;
        }
        response.stopped = Some(AgentStop::Unsent(
            slot.failure
                .unwrap_or_else(|| "Launch was never sent".into()),
        ));
        return Ok(response);
    };
    ensure!(
        ready.host_instance_id == instance
            && ready.protocol_version == HOST_PROTOCOL_VERSION
            && bootstrap.run_attempt_id == attempt,
        "invalid APH attachment"
    );
    let identity = ready
        .start_identity
        .as_deref()
        .context("unverified APH identity")?;
    let pid = ready.host_pid;
    if matches!(operation, AgentOperation::ForceStop) {
        let host = ForceTarget::open(i64::from(pid), identity).context("force target changed")?;
        let children = CancelledDescendants::capture(Some(pid))?;
        slot.descendants.extend(children.identities()?);
        save(path, &slot)?;
        host.kill()?;
        wait_exited(pid, identity).await?;
        children.terminate().await?;
        return Ok(response);
    }
    let endpoint = &ready.endpoint.clone();
    let token = &bootstrap.auth_token.clone();
    if let AgentOperation::Observe { after, cancel } = operation {
        // Reuse an APH subscription only at the cursor Main has actually
        // committed. A lost response reopens from that durable cursor.
        let dead = exited(pid, identity)?;
        let cached = {
            let mut map = SUBSCRIPTIONS.lock().unwrap();
            map.retain(|_, s| s.used.elapsed() < Duration::from_secs(90));
            map.remove(&instance)
                .filter(|s| s.after == after && matches!(s.source, Source::Replay(_)) == dead)
        };
        let mut subscription = if let Some(s) = cached {
            drop(guard);
            s
        } else {
            let source = if dead {
                let journal = match slot.recover(path, attempt, run, after, &mut response).await {
                    Ok(Some(journal)) => journal,
                    Ok(None) => return Ok(response),
                    Err(error) => {
                        response.stopped = Some(AgentStop::Unconfirmed(format!(
                            "APH recovery failed. Stop unconfirmed: {error:#}"
                        )));
                        return Ok(response);
                    }
                };
                drop(guard);
                Source::Replay(Box::new(journal))
            } else {
                drop(guard);
                if after == 0 {
                    send_host_command(endpoint, token, HostCommand::ReleaseIfIdle).await?;
                }
                Source::Live(subscribe_host_events(endpoint, token, after).await?)
            };
            Subscription {
                source,
                used: Instant::now(),
                after,
                events: VecDeque::new(),
                cancel_sent: false,
            }
        };
        if cancel && !dead && !subscription.cancel_sent {
            send_host_command(
                endpoint,
                token,
                HostCommand::Control {
                    bytes: vec![],
                    control: Some(DirectControl::Cancel),
                    cancel: true,
                    after_sequence: after,
                },
            )
            .await?;
            subscription.cancel_sent = true;
        }
        if let Err(e) = subscription.next(&mut response).await {
            if !dead {
                return Err(e);
            }
            response.stopped = Some(AgentStop::Unconfirmed(format!(
                "Journal replay failed. Stop unconfirmed: {e:#}"
            )));
            return Ok(response);
        }
        if response.stopped.is_none()
            && !response
                .event
                .as_ref()
                .is_some_and(|e| matches!(e.payload, HostEventPayload::Terminal { .. }))
        {
            SUBSCRIPTIONS.lock().unwrap().insert(instance, subscription);
        }
        return Ok(response);
    }
    drop(guard);
    let command = match operation {
        AgentOperation::Control {
            bytes,
            control,
            after,
        } => HostCommand::Control {
            bytes,
            control: Some(control),
            cancel: false,
            after_sequence: after,
        },
        AgentOperation::Ack {
            through,
            discard_draft,
        } => {
            if discard_draft {
                crate::workspace::discard_drafts(&target);
            }
            HostCommand::AckTerminal {
                through_sequence: through,
            }
        }
        _ => unreachable!(),
    };
    let result = send_host_command(endpoint, token, command).await?;
    ensure!(result.host_instance_id == instance, "foreign APH reply");
    response.error = result.error;
    // The observer owns the cursor and the terminal barrier. The journal
    // includes delivery outcomes, even when this reply is lost.
    Ok(response)
}

impl Slot {
    async fn launch(
        &mut self,
        path: &Path,
        root: PathBuf,
        mut launch: HostLaunchRequest,
        repository_git: HashMap<Uuid, (git::GitIdentity, String)>,
        source_completion: bool,
        issue: Option<Uuid>,
    ) -> Result<()> {
        let attempt = self.target.attempt_id.context("missing Attempt")?;
        let metadata = &launch.audit_metadata;
        ensure!(
            self.target.run_id == Some(metadata.agent_run_id)
                && metadata.session_id == self.session
                && metadata.run_attempt_id == attempt
                && launch.run_attempt_id == attempt,
            "foreign launch"
        );
        ensure!(
            root == launch.current_dir
                && launch.env.workspace_root == root
                && root.canonicalize()? == root,
            "foreign APH workspace"
        );
        let mut env = launch.env.into_execution_env();
        crate::workspace::prepare_agent(
            &self.target,
            &mut env,
            repository_git,
            source_completion,
            issue,
        )
        .await?;
        env.vars.extend(crate::worker::mcp_env(&self.target)?);
        launch.env = HostExecutionEnv::from(&env);
        launch.audited_launch_payload = serde_json::to_vec(&serde_json::json!({
            "schema_version":1,"provider":launch.provider,"executor_config":launch.executor_config,
            "intent":launch.intent,"prompt":launch.prompt,"provider_session":launch.provider_session,
            "reset_to_message_id":launch.reset_to_message_id,"selected_skills":launch.selected_skills,
            "approval_behavior":"host_tool_waiter","current_dir":launch.current_dir,"env":launch.env
        }))?;
        let bootstrap = HostBootstrap::reserve(attempt, self.instance).await?;
        self.attachment = Some((bootstrap.clone(), None));
        save(path, self)?;
        let mut command = tokio::process::Command::new(std::env::current_exe()?);
        command.arg("__aph");
        let ready = bootstrap.spawn_with_command(command).await?;
        ensure!(ready.start_identity.is_some(), "APH identity unavailable");
        self.attachment = Some((bootstrap.clone(), Some(ready.clone())));
        save(path, self)?;
        send_host_command(
            &ready.endpoint,
            &bootstrap.auth_token,
            HostCommand::Launch(Box::new(launch)),
        )
        .await?;
        Ok(())
    }

    async fn recover(
        &mut self,
        path: &Path,
        attempt: Uuid,
        run: Uuid,
        after: u64,
        response: &mut AgentResponse,
    ) -> Result<Option<HostJournalReplay>> {
        let mut journal = HostJournalReplay::open(
            &host_journal_path(attempt, self.instance),
            attempt,
            self.instance,
            after,
        )
        .await
        .context("APH Journal unreadable or invalid")?;
        let observed = journal.terminal.as_ref().and_then(|t| match &t.payload {
            HostEventPayload::Terminal { observations, .. } => Some(observations),
            _ => None,
        });
        let stopped = observed.is_some_and(|facts| {
            facts.process_exited && facts.group_stopped && facts.descendants_stopped
        });
        if !stopped
            && let Some(started) = &journal.started
            && let HostEventPayload::Started {
                provider_pid: pid,
                provider_start_identity,
                process_group_id,
                ..
            } = &started.payload
        {
            let identity = provider_start_identity
                .as_deref()
                .context("provider identity unavailable")?;
            if !exited(*pid, identity)? {
                let provider = ForceTarget::open(i64::from(*pid), identity)
                    .context("provider identity changed")?;
                let children = CancelledDescendants::capture(Some(*pid))?;
                self.descendants.extend(children.identities()?);
                save(path, self)?;
                provider.kill()?;
                children.terminate().await?;
                wait_exited(*pid, identity).await?;
            }
            if let Some(group) = process_group_id {
                ensure!(!group_present(*group)?, "provider group still present");
            }
            ensure!(
                observed.is_none_or(|o| o.descendants_stopped),
                "descendant stop unconfirmed"
            );
        }
        for child in &self.descendants {
            ensure!(child.exited()?, "descendant stop unconfirmed");
        }
        if journal.last_sequence == 0 {
            ensure!(!journal.incomplete_tail, "ambiguous APH launch");
            response.stopped = Some(AgentStop::Unsent("APH exited before launch".into()));
            return Ok(None);
        }
        ensure!(
            journal.started.is_some() || observed.is_some_and(|o| o.launch_error.is_some()),
            "missing APH launch evidence"
        );
        let directory = utils::assets::asset_dir_path()?.join(
            utils::native_audit::attempt_relative_dir(self.session, run, attempt),
        );
        // Recoverable storage errors leave the cursor untouched. A verified
        // stop with a corrupt audit must not produce a successful Run.
        let reported_failure = observed.is_some_and(|o| o.audit_error.is_some());
        if let Err(error) = journal.verify_audit(&directory, self.session, run).await {
            match &error {
                ProcessHostError::Io(_) => return Err(error.into()),
                ProcessHostError::Audit(executors::runtime::NativeAuditError::Io(io))
                    if io.kind() != ErrorKind::NotFound && !reported_failure =>
                {
                    return Err(error.into());
                }
                _ => {}
            }
            response.stopped = Some(AgentStop::AuditFailed(error.to_string()));
            return Ok(None);
        }
        Ok(Some(journal))
    }
}

// Each WSS reply carries one intact APH event. Keep at most one decoded
// page per active stream. A Worker restart simply discards this cache.
static SUBSCRIPTIONS: LazyLock<Mutex<HashMap<Uuid, Subscription>>> =
    LazyLock::new(Default::default);
enum Source {
    Live(tokio::net::TcpStream),
    Replay(Box<HostJournalReplay>),
}
struct Subscription {
    used: Instant,
    after: u64,
    source: Source,
    events: VecDeque<HostEvent>,
    cancel_sent: bool,
}

impl Subscription {
    async fn next(&mut self, response: &mut AgentResponse) -> Result<()> {
        if self.events.is_empty() {
            self.events = match &mut self.source {
                Source::Live(stream) => {
                    let mut page = read_host_subscription(stream).await?;
                    if page.events.is_empty() && !page.terminal && page.error.is_none() {
                        page = read_host_subscription(stream).await?;
                    }
                    ensure!(
                        page.host_instance_id == response.instance,
                        "foreign APH page"
                    );
                    if let Some(reason) = page.error {
                        bail!(reason)
                    }
                    page.events.into()
                }
                Source::Replay(journal) => journal.next_page().await?.into(),
            }
        }
        if let Some(event) = self.events.pop_front() {
            ensure!(event.sequence == self.after + 1, "unexpected APH sequence");
            self.after = event.sequence;
            response.event = Some(event);
        }
        if let Source::Replay(journal) = &self.source
            && journal.last_sequence == self.after
        {
            response.stopped = Some(if journal.terminal.is_some() {
                AgentStop::RecoveredExit
            } else {
                AgentStop::MissingTerminal
            });
        }
        self.used = Instant::now();
        Ok(())
    }
}

pub(crate) fn exited(pid: u32, identity: &str) -> Result<bool> {
    match process_start_identity(pid) {
        Ok(Some(current)) if current != identity => Ok(true),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(true),
        Err(err) => Err(err.into()),
        _ => Ok(fs::read_to_string(format!("/proc/{pid}/stat"))?
            .rsplit_once(')')
            .context("invalid stat")?
            .1
            .trim_start()
            .starts_with('Z')),
    }
}

async fn wait_exited(pid: u32, identity: &str) -> Result<()> {
    for _ in 0..100 {
        if exited(pid, identity)? {
            return Ok(());
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    bail!("process stop unconfirmed")
}

pub(crate) fn group_present(group: u32) -> Result<bool> {
    ensure!(
        group > 1 && group <= i32::MAX as u32,
        "invalid process group"
    );
    for entry in fs::read_dir("/proc")? {
        let entry = entry?;
        if entry.file_name().to_string_lossy().parse::<u32>().is_err() {
            continue;
        }
        let stat = match fs::read_to_string(entry.path().join("stat")) {
            Ok(v) => v,
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        };
        let mut fields = stat
            .rsplit_once(')')
            .context("invalid stat")?
            .1
            .split_whitespace();
        if fields.next() != Some("Z")
            && fields.nth(1).and_then(|s| s.parse::<u32>().ok()) == Some(group)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

pub fn launched_target(attempt: Uuid) -> Result<Target> {
    let path = utils::assets::asset_dir_path()?
        .join("worker")
        .join(format!("agent-{attempt}.json"));
    let slot: Slot = serde_json::from_slice(&fs::read(path)?)?;
    let (bootstrap, ready) = slot.attachment.context("missing APH attachment")?;
    let ready = ready.context("pending APH attachment")?;
    ensure!(
        slot.target.attempt_id == Some(attempt)
            && bootstrap.run_attempt_id == attempt
            && ready.host_instance_id == slot.instance
            && !exited(
                ready.host_pid,
                ready
                    .start_identity
                    .as_deref()
                    .context("missing APH identity")?
            )?,
        "stale Remote Attempt"
    );
    Ok(slot.target)
}

#[cfg(test)]
mod tests {
    use executors::runtime::{AgentLiveEvent, AgentLiveEventPayload, NativeAuditReference};

    use super::*;

    fn event(attempt: Uuid, sequence: u64, n: usize) -> HostEvent {
        HostEvent {
            sequence,
            event_id: Uuid::new_v4(),
            timestamp: chrono::Utc::now(),
            payload: HostEventPayload::Projected {
                native_ref: NativeAuditReference {
                    stream_id: attempt,
                    sequence,
                    checksum: None,
                },
                durable_events: vec![],
                live_events: vec![AgentLiveEvent {
                    schema_version: 1,
                    event_id: Uuid::new_v4(),
                    session_id: Uuid::new_v4(),
                    agent_run_id: Uuid::new_v4(),
                    turn_id: Uuid::new_v4(),
                    run_attempt_id: attempt,
                    run_attempt_number: 1,
                    native_sequence: sequence,
                    timestamp: chrono::Utc::now(),
                    payload: AgentLiveEventPayload::ThinkingDelta {
                        provider_item_id: "item".into(),
                        summary_index: None,
                        delta: "x".repeat(n),
                    },
                }],
            },
        }
    }

    #[tokio::test]
    async fn reusable_loopback_subscription_relays_one_event_per_message_and_reopens_on_cursor_loss()
    -> Result<()> {
        let temp = tempfile::tempdir()?;
        let attempt = Uuid::new_v4();
        let run = Uuid::new_v4();
        let instance = Uuid::new_v4();
        let session = Uuid::new_v4();
        let target = Target {
            worker_id: Uuid::new_v4(),
            workspace_id: Uuid::new_v4(),
            generation: 1,
            run_id: Some(run),
            attempt_id: Some(attempt),
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let endpoint = listener.local_addr()?.to_string();
        let path = temp.path().join("slot.json");
        let host_pid = std::process::id();
        let bootstrap = HostBootstrap {
            protocol_version: HOST_PROTOCOL_VERSION,
            run_attempt_id: attempt,
            host_instance_id: instance,
            auth_token: "fixture-secret".into(),
            requested_endpoint: endpoint.clone(),
        };
        let ready = HostReady {
            protocol_version: HOST_PROTOCOL_VERSION,
            host_pid,
            host_instance_id: instance,
            start_identity: process_start_identity(host_pid)?,
            endpoint,
        };
        save(
            &path,
            &Slot {
                target,
                instance,
                session,
                attachment: Some((bootstrap, Some(ready))),
                descendants: vec![],
                failure: None,
            },
        )?;
        let server = tokio::spawn(async move {
            for cursor in [0, 1, 2] {
                let (mut stream, _) = listener.accept().await.unwrap();
                let auth: AuthenticatedHostCommand = read_json_frame(&mut stream).await.unwrap();
                assert_eq!(auth.auth_token, "fixture-secret");
                let events = match auth.command {
                    HostCommand::Control {
                        after_sequence: 1, ..
                    } if cursor == 0 => vec![],
                    HostCommand::Subscribe { after_sequence: 1 } if cursor == 1 => {
                        vec![event(attempt, 2, 20), event(attempt, 3, 20)]
                    }
                    HostCommand::Subscribe { after_sequence: 2 } if cursor == 2 => {
                        vec![event(attempt, 3, 8 * 1024 * 1024 - 4096)]
                    }
                    _ => panic!("unexpected APH command"),
                };
                write_json_frame(
                    &mut stream,
                    &HostResponse {
                        host_instance_id: instance,
                        events,
                        terminal: false,
                        error: None,
                    },
                )
                .await
                .unwrap();
            }
        });
        // Race a control with the observer holding the reservation.
        let observer = reservation_lock(&path)?;
        dispatch(
            &path,
            target,
            temp.path().to_owned(),
            run,
            attempt,
            AgentCommand {
                instance,
                session,
                operation: AgentOperation::Control {
                    bytes: vec![],
                    control: DirectControl::Cancel,
                    after: 1,
                },
            },
        )
        .await?;
        drop(observer);
        let probe = |after| {
            dispatch(
                &path,
                target,
                temp.path().to_owned(),
                run,
                attempt,
                AgentCommand {
                    instance,
                    session,
                    operation: AgentOperation::Observe {
                        after,
                        cancel: false,
                    },
                },
            )
        };
        for after in [1, 2, 2] {
            let reply = tokio::time::timeout(Duration::from_secs(12), probe(after)).await??;
            assert_eq!(reply.event.as_ref().unwrap().sequence, after + 1);
            let bytes = serde_json::to_vec(&reply)?;
            assert!(bytes.len() < crate::MAX_WORKER_MESSAGE_BYTES);
            assert!(!String::from_utf8(bytes)?.contains("fixture-secret"));
        }
        assert!(
            dispatch(
                &path,
                Target {
                    generation: 2,
                    ..target
                },
                temp.path().to_owned(),
                run,
                attempt,
                AgentCommand {
                    instance,
                    session,
                    operation: AgentOperation::Observe {
                        after: 3,
                        cancel: false
                    }
                }
            )
            .await
            .is_err()
        );
        SUBSCRIPTIONS.lock().unwrap().remove(&instance);
        server.await?;
        Ok(())
    }

    #[tokio::test]
    async fn force_stop_pins_host_and_confirms_captured_children_before_replay() -> Result<()> {
        use tokio::io::{AsyncBufReadExt, BufReader};
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("slot.json");
        let attempt = Uuid::new_v4();
        let run = Uuid::new_v4();
        let target = Target {
            worker_id: Uuid::new_v4(),
            workspace_id: Uuid::new_v4(),
            generation: 6,
            run_id: Some(run),
            attempt_id: Some(attempt),
        };
        let mut host = tokio::process::Command::new("sh")
            .args(["-c", "sleep 30 & echo $!; wait"])
            .stdout(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let mut line = String::new();
        BufReader::new(host.stdout.take().unwrap())
            .read_line(&mut line)
            .await?;
        let child: u32 = line.trim().parse()?;
        let host_pid = host.id().unwrap();
        let session = Uuid::new_v4();
        let instance = Uuid::new_v4();
        let bootstrap = HostBootstrap::reserve(attempt, instance).await?;
        let force = || {
            dispatch(
                &path,
                target,
                temp.path().to_owned(),
                run,
                attempt,
                AgentCommand {
                    instance,
                    session,
                    operation: AgentOperation::ForceStop,
                },
            )
        };
        for matching in [false, true] {
            let ready = HostReady {
                protocol_version: HOST_PROTOCOL_VERSION,
                host_pid,
                host_instance_id: instance,
                start_identity: if matching {
                    process_start_identity(host_pid)?
                } else {
                    Some("replaced".into())
                },
                endpoint: bootstrap.requested_endpoint.clone(),
            };
            save(
                &path,
                &Slot {
                    target,
                    instance,
                    session,
                    attachment: Some((bootstrap.clone(), Some(ready))),
                    descendants: vec![],
                    failure: None,
                },
            )?;
            if !matching {
                assert!(force().await.is_err());
                assert!(host.try_wait()?.is_none());
            } else {
                force().await?;
                assert!(!host.wait().await?.success());
                let stored: Slot = serde_json::from_slice(&fs::read(&path)?)?;
                let receipt = stored
                    .descendants
                    .iter()
                    .find(|c| c.pid == child)
                    .context("missing child stop evidence")?;
                assert!(receipt.exited()?);
            }
        }
        Ok(())
    }
}
