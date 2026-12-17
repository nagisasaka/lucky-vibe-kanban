use services::services::agent_runtime::AgentRunCommandService;
use tokio::process::Command;

use super::*;
use crate::process_host::{AuthenticatedHostCommand, HostResponse};

async fn attach(
    port: &LocalAgentRunPort,
    attempt: &RunAttemptRequest,
    instance: Uuid,
    endpoint: &str,
    pid: Option<u32>,
) {
    let identity =
        pid.and_then(|pid| crate::agent_process_registry::process_start_identity(pid).unwrap());
    sqlx::query("UPDATE agent_process_registry SET host_endpoint=?,host_token='fixture',host_instance_id=?,host_pid=?,host_start_identity=?,host_protocol_version=?,launch_requested=1 WHERE run_attempt_id=?")
        .bind(endpoint).bind(instance.to_string()).bind(pid.map(i64::from)).bind(identity).bind(i64::from(HOST_PROTOCOL_VERSION)).bind(attempt.run_attempt_id)
        .execute(&port.db.pool).await.unwrap();
}

#[tokio::test]
async fn failed_stop_and_audit_are_independent_of_acceptance_and_exit_code() {
    for cancel in [true, false] {
        let (root, port, request, attempt) = notification_host().await;
        let mut child = Command::new("sleep")
            .arg("60")
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let (host, _, mut page) = replay_frames(
            root.path(),
            &request,
            &attempt,
            child.id().unwrap(),
            std::iter::empty(),
            Some(HostObservations {
                stop_error: Some("stop failed".into()),
                audit_error: Some("audit failed".into()),
                descendants_stopped: true,
                provider_success: Some(true),
                ..Default::default()
            }),
        )
        .await;
        let end = page.pop().unwrap();
        port.apply_host_events(&request, &attempt, page)
            .await
            .unwrap();
        let history = recovery_history(&port, "");
        if cancel {
            port.append_lifecycle(&request, &attempt, AgentRunStatus::Cancelling)
                .await
                .unwrap();
        }
        let mut terminal = port.subscribe_terminal_events();
        assert!(
            port.apply_host_events(&request, &attempt, vec![end.clone()])
                .await
                .is_err()
        );
        assert!(terminal.try_recv().is_err());
        assert!(
            !port
                .query(request.agent_run_id)
                .await
                .unwrap()
                .state
                .status
                .is_terminal()
        );
        assert_eq!(history(), Vec::<&str>::new());
        let history = recovery_history(&port, "");
        assert!(child.try_wait().unwrap().is_none());
        let (recovered, status) = tokio::time::timeout(Duration::from_secs(10), async {
            tokio::join!(
                port.recover_dead_process_host_in(&request, &attempt, &host, root.path()),
                child.wait()
            )
        })
        .await
        .unwrap();
        assert!(recovered.unwrap());
        assert!(!status.unwrap().success());
        port.apply_host_events(&request, &attempt, vec![end])
            .await
            .unwrap();
        let state = port.query(request.agent_run_id).await.unwrap().state;
        assert_eq!(
            state.status,
            if cancel {
                AgentRunStatus::Cancelled
            } else {
                AgentRunStatus::AuditFailed
            }
        );
        let facts = history();
        assert_eq!(facts.len(), 1);
        if cancel {
            assert_eq!(facts, ["run.cancelled"]);
        }
        let messages: Vec<String> = sqlx::query_scalar(
            "SELECT json_extract(event_envelope,'$.payload.data.error.message') FROM agent_events
             WHERE json_extract(event_envelope,'$.payload.type')='error' ORDER BY sequence",
        )
        .fetch_all(&port.db.pool)
        .await
        .unwrap();
        assert_eq!(messages, ["stop failed", "audit failed"]);
        assert_eq!(
            sqlx::query_scalar::<_, Option<i64>>("SELECT exit_code FROM agent_process_registry")
                .fetch_one(&port.db.pool)
                .await
                .unwrap(),
            None
        );
    }
}

#[tokio::test]
async fn verified_stop_with_failed_audit_is_independent_of_native_files() {
    use std::os::unix::fs::PermissionsExt;

    use AgentRunStatus::{AuditFailed, Cancelled, Cancelling};
    for (expected, event) in [(Cancelled, "run.cancelled"), (AuditFailed, "run.failed")] {
        for mode in ["live", "missing", "denied"] {
            let (root, port, request, attempt) = notification_host().await;
            let (host, path, mut page) = replay_frames(
                root.path(),
                &request,
                &attempt,
                i32::MAX as u32,
                std::iter::empty(),
                Some(HostObservations {
                    audit_error: Some("audit close failed".into()),
                    ..successful_exit()
                }),
            )
            .await;
            let end = page.pop().unwrap();
            port.apply_host_events(&request, &attempt, page)
                .await
                .unwrap();
            if expected == Cancelled {
                port.append_lifecycle(&request, &attempt, Cancelling)
                    .await
                    .unwrap();
            }
            let history = recovery_history(&port, "");
            let recover =
                || port.recover_dead_process_host_in(&request, &attempt, &host, root.path());
            let audit = root.path().join(utils::native_audit::attempt_relative_dir(
                request.session_id,
                request.agent_run_id,
                attempt.run_attempt_id,
            ));
            match mode {
                "live" => port
                    .apply_host_events(&request, &attempt, vec![end])
                    .await
                    .unwrap(),
                "missing" => {
                    std::fs::remove_dir_all(audit).unwrap();
                    assert!(recover().await.unwrap());
                }
                "denied" => {
                    // Journal I/O still blocks settlement, even with the provider gone.
                    let hidden = path.with_extension("hidden");
                    std::fs::rename(&path, &hidden).unwrap();
                    std::fs::create_dir(&path).unwrap();
                    assert!(recover().await.is_err());
                    let state = port.query(request.agent_run_id).await.unwrap().state;
                    assert!(!state.status.is_terminal());
                    std::fs::remove_dir(&path).unwrap();
                    std::fs::rename(hidden, &path).unwrap();

                    // EACCES as a normal user. Force ENOTDIR if privileged.
                    std::fs::set_permissions(&audit, std::fs::Permissions::from_mode(0o000))
                        .unwrap();
                    if std::fs::read_dir(&audit).is_ok() {
                        std::fs::rename(&audit, audit.with_extension("hidden")).unwrap();
                        std::fs::write(&audit, b"").unwrap();
                    }
                    let result = recover().await;
                    std::fs::set_permissions(&audit, std::fs::Permissions::from_mode(0o700))
                        .unwrap();
                    assert!(result.unwrap());
                }
                _ => unreachable!(),
            }
            let state = port.query(request.agent_run_id).await.unwrap().state;
            assert_eq!(state.status, expected, "{mode}");
            assert_eq!(state.last_error.unwrap().message, "audit close failed");
            assert_eq!(history(), [event]);
        }
    }
}

#[tokio::test]
async fn restart_releases_unsent_once_and_only_with_launch_evidence() {
    for (attached, cancel) in [(false, false), (true, true), (true, false)] {
        let (_root, port, request, attempt) = notification_host().await;
        let instance = Uuid::new_v4();
        use db::models::agent_runtime::AgentRunCommandRecord;
        AgentRunCommandRecord::enqueue(
            &port.db.pool,
            &command(request.agent_run_id, AgentRunPortCommand::GoalClear),
        )
        .await
        .unwrap();
        let mut settled = port.subscribe_terminal_events();
        port.record_starting(&request, &attempt).await.unwrap();
        attach(&port, &attempt, instance, "127.0.0.1:1", None).await;
        if cancel {
            port.append_lifecycle(&request, &attempt, AgentRunStatus::Cancelling)
                .await
                .unwrap();
        }
        if attached {
            sqlx::query("UPDATE agent_process_registry SET host_pid=2147483647")
                .execute(&port.db.pool)
                .await
                .unwrap();
            let host = port.host_observation(&attempt).await.unwrap().unwrap();
            let recover =
                || port.recover_dead_process_host_in(&request, &attempt, &host, _root.path());
            assert!(recover().await.is_err(), "missing journal is not proof");
            let path = _root.path().join(format!(
                "runtime/host-events/{}-{instance}.v1.jsonl",
                attempt.run_attempt_id
            ));
            drop(
                crate::process_host::journal::HostJournal::create(
                    &path,
                    attempt.run_attempt_id,
                    instance,
                )
                .await
                .unwrap(),
            );
            sqlx::raw_sql("CREATE TRIGGER blocked BEFORE UPDATE OF status ON agent_run_attempts BEGIN SELECT RAISE(ABORT,'busy'); END;").execute(&port.db.pool).await.unwrap();
            assert!(recover().await.is_err());
            assert_eq!(
                sqlx::query_scalar::<_, String>(
                    "SELECT registry_status FROM agent_process_registry"
                )
                .fetch_one(&port.db.pool)
                .await
                .unwrap(),
                "reserved"
            );
            sqlx::query("DROP TRIGGER blocked")
                .execute(&port.db.pool)
                .await
                .unwrap();
            assert!(recover().await.unwrap());
        } else {
            // Fail the initial discovery query, then restore DB availability.
            sqlx::query("ALTER TABLE agent_process_registry RENAME TO hidden_registry")
                .execute(&port.db.pool)
                .await
                .unwrap();
            let discovery = port.reconcile_process_hosts();
            tokio::pin!(discovery);
            assert!(
                tokio::time::timeout(Duration::from_millis(200), &mut discovery)
                    .await
                    .is_err()
            );
            sqlx::query("ALTER TABLE hidden_registry RENAME TO agent_process_registry")
                .execute(&port.db.pool)
                .await
                .unwrap();
            tokio::time::timeout(Duration::from_secs(3), discovery)
                .await
                .unwrap();
            tokio::time::timeout(Duration::from_secs(3), settled.recv())
                .await
                .unwrap()
                .unwrap();
        }
        let status = port.query(request.agent_run_id).await.unwrap().state.status;
        assert_eq!(
            status,
            if cancel {
                AgentRunStatus::Cancelled
            } else {
                AgentRunStatus::Crashed
            }
        );
        let released:bool=sqlx::query_scalar("SELECT registry_status='released' AND launch_requested=0 AND host_instance_id=? AND pid IS NULL AND observed_exited_at IS NULL AND exit_code IS NULL FROM agent_process_registry").bind(instance.to_string()).fetch_one(&port.db.pool).await.unwrap();
        assert!(released);
        assert_eq!(
            AgentRunCommandRecord::close_interrupted(&port.db.pool)
                .await
                .unwrap(),
            1
        );
        let restarted = LocalAgentRunPort::new(port.db.clone());
        restarted.reconcile_process_hosts().await;
        restarted.reconcile_prelaunch().await.unwrap();
        assert!(restarted.observers.lock().unwrap().is_empty());
        assert!(
            restarted
                .load_host_attachment(&attempt)
                .await
                .unwrap()
                .is_none()
        );
    }
}

#[tokio::test]
async fn blocked_steer_and_lost_cancel_reply_do_not_block_reconnected_cancel() {
    let (root, port, request, attempt) = notification_host().await;
    let (host, _, page) =
        replay_fixture(root.path(), &request, &attempt, i32::MAX as u32, 0, true).await;
    let instance = Uuid::parse_str(host.host_instance_id.as_ref().unwrap()).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    attach(
        &port,
        &attempt,
        instance,
        &listener.local_addr().unwrap().to_string(),
        Some(std::process::id()),
    )
    .await;
    port.apply_host_events(&request, &attempt, page[..1].to_vec())
        .await
        .unwrap();
    let mut settled = port.subscribe_terminal_events();
    let service = AgentRunCommandService::new(&port.db.pool, &port);
    let steer = service.dispatch(command(
        request.agent_run_id,
        AgentRunPortCommand::Steer {
            content: "blocked".into(),
        },
    ));
    let exercise = async {
        let (mut held, _) = listener.accept().await.unwrap();
        let _: AuthenticatedHostCommand = read_json_frame(&mut held).await.unwrap();
        tokio::time::timeout(
            Duration::from_secs(2),
            service.dispatch(command(
                request.agent_run_id,
                AgentRunPortCommand::Cancel {
                    reason: "cancel".into(),
                },
            )),
        )
        .await
        .unwrap()
        .unwrap();
        let mut stops = 0;
        let mut subscription = None;
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let frame: AuthenticatedHostCommand = read_json_frame(&mut socket).await.unwrap();
            let mut reply = HostResponse {
                host_instance_id: instance,
                events: vec![],
                terminal: false,
                error: None,
            };
            match frame.command {
                HostCommand::Control { cancel: true, .. } => {
                    stops += 1;
                    if stops == 1 {
                        continue;
                    }
                }
                HostCommand::Subscribe { .. } => {
                    write_json_frame(&mut socket, &reply).await.unwrap();
                    subscription = Some(socket);
                    continue;
                }
                HostCommand::AckTerminal { .. } => break,
                other => panic!("{other:?}"),
            }
            write_json_frame(&mut socket, &reply).await.unwrap();
            reply.events = page[1..].to_vec();
            reply.terminal = true;
            write_json_frame(subscription.as_mut().unwrap(), &reply)
                .await
                .unwrap();
        }
        drop(held);
        assert_eq!(stops, 2);
    };
    let (_, ()) = tokio::time::timeout(Duration::from_secs(6), async {
        tokio::join!(steer, exercise)
    })
    .await
    .unwrap();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(4), settled.recv())
            .await
            .unwrap()
            .unwrap()
            .status,
        AgentRunStatus::Cancelled
    );
}

#[tokio::test]
async fn disconnected_live_host_requires_stalled_cancellation_and_matching_pidfd() {
    let (_root, port, request, attempt) = notification_host().await;
    let run = request.agent_run_id;
    let id = attempt.run_attempt_id;
    let mut host = Command::new("sleep")
        .arg("60")
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut provider = Command::new("sleep")
        .arg("60")
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let (attachment, _, page) = replay_fixture(
        &utils::assets::asset_dir(),
        &request,
        &attempt,
        provider.id().unwrap(),
        0,
        false,
    )
    .await;
    let instance = Uuid::parse_str(attachment.host_instance_id.as_ref().unwrap()).unwrap();
    attach(&port, &attempt, instance, "127.0.0.1:1", host.id()).await;
    port.apply_host_events(&request, &attempt, page)
        .await
        .unwrap();
    let mut terminal = port.subscribe_terminal_events();
    port.reconcile_process_hosts().await;
    tokio::time::timeout(Duration::from_secs(10), async {
        while !port.host_status(run).await.unwrap().connection_failed {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();
    assert!(port.force_stop(run, id).await.is_err());
    assert_eq!(
        port.query(run).await.unwrap().state.status,
        AgentRunStatus::Running
    );
    let service = AgentRunCommandService::new(&port.db.pool, &port);
    let cancel = || {
        service.dispatch(command(
            run,
            AgentRunPortCommand::Cancel {
                reason: "cancel".into(),
            },
        ))
    };
    cancel().await.unwrap();
    assert!(port.force_stop(run, id).await.is_err());
    let accepted = Utc::now() - chrono::Duration::minutes(1);
    sqlx::query("UPDATE agent_events SET created_at=? WHERE json_extract(event_envelope,'$.payload.data.status')='cancelling'").bind(accepted.to_rfc3339()).execute(&port.db.pool).await.unwrap();
    cancel().await.unwrap();
    let restarted = LocalAgentRunPort::new(port.db.clone());
    let status = restarted.host_status(run).await.unwrap();
    assert_eq!(status.cancelling_since, Some(accepted));
    assert!(status.force_allowed && status.cancellation_stalled);
    assert!(port.force_stop(run, Uuid::new_v4()).await.is_err());

    assert!(host.try_wait().unwrap().is_none() && provider.try_wait().unwrap().is_none());
    port.force_stop(run, id).await.unwrap();
    assert!(!host.wait().await.unwrap().success());
    assert!(terminal.try_recv().is_err());
    tokio::time::timeout(Duration::from_secs(15), async {
        assert!(!provider.wait().await.unwrap().success());
        assert_eq!(
            terminal.recv().await.unwrap().status,
            AgentRunStatus::Cancelled
        );
    })
    .await
    .unwrap();
}

async fn record_error(
    port: &LocalAgentRunPort,
    request: &AgentRunRequestEnvelope,
    attempt: &RunAttemptRequest,
    error: AgentRuntimeError,
) {
    port.append_event(
        request,
        attempt,
        AgentEventPayload::Error { error },
        vec![],
        Utc::now(),
        None,
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn retry_keeps_captured_descendants_after_leader_exit() {
    use AgentRunStatus::{Cancelled, Cancelling, Crashed, Running};
    use tokio::io::{AsyncBufReadExt, BufReader};
    for (initial, expected, event, restart) in [
        (Cancelling, Cancelled, "run.cancelled", false),
        (Cancelling, Cancelled, "run.cancelled", true),
        (Running, Crashed, "run.failed", true),
    ] {
        let (_root, port, request, attempt) = notification_host().await;
        let mut child = Command::new("sh")
            .args([
                "-c",
                "exec 3<&0; setsid sh -c 'echo $$; exec cat <&3' & wait",
            ])
            .process_group(0)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let release = child.stdin.take().unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let detached: u32 = lines.next_line().await.unwrap().unwrap().parse().unwrap();
        let leader = child.id().unwrap();
        let assets = utils::assets::asset_dir();
        let (host, _, page) = replay_in_group(
            &assets,
            &request,
            &attempt,
            leader,
            Some(leader),
            std::iter::empty(),
            None,
        )
        .await;
        port.apply_host_events(&request, &attempt, page)
            .await
            .unwrap();
        if initial == Cancelling {
            port.append_lifecycle(&request, &attempt, AgentRunStatus::Cancelling)
                .await
                .unwrap();
        }
        attach_dead_host(&port, &attempt, &host).await;
        let history = recovery_history(&port, "");
        let mut settled = port.subscribe_terminal_events();
        let mut cleanup = ProviderCleanup::default();
        cleanup.deny_descendant_stop = true;
        let run_state = async || port.query(request.agent_run_id).await.unwrap().state;
        let sequence = run_state().await.last_event_sequence;
        if !restart {
            reject_diagnostic_writes(&port, true).await;
        }
        let mut recover = async || {
            port.recover_dead_process_host(&request, &attempt, &host, &assets, &mut cleanup)
                .await
        };
        let (first, _) = tokio::time::timeout(Duration::from_secs(10), async {
            tokio::join!(recover(), child.wait())
        })
        .await
        .unwrap();
        let failure = first.unwrap_err();
        assert!(
            port.provider_is_confirmed_absent(leader, Some(leader))
                .await
        );
        // Only the write failure needs a retry before checking the recorded identities.
        if !restart {
            assert!(failure.to_string().contains("fixture diagnostic failure"));
            assert_eq!(run_state().await.last_event_sequence, sequence);
            reject_diagnostic_writes(&port, false).await;
            assert!(recover().await.is_err());
        }
        assert!(
            tokio::time::timeout(Duration::from_millis(50), lines.next_line())
                .await
                .is_err()
        );
        let state = run_state().await;
        assert_eq!(state.status, initial);
        let error = state
            .last_error
            .expect("stop failure before recovery backoff");
        assert_eq!(state.last_event_sequence, sequence + 1);
        assert!(error.message.starts_with(ProviderCleanup::FAILURE));
        assert!(
            error
                .message
                .contains(&std::io::Error::from(std::io::ErrorKind::PermissionDenied).to_string())
        );
        let ids = error.unconfirmed_descendants.unwrap();
        let captured = ids.iter().find(|id| id.pid == detached).unwrap();
        assert!(!captured.exited().unwrap());
        let registry = || {
            sqlx::query_scalar::<_, String>("SELECT registry_status FROM agent_process_registry")
                .fetch_one(&port.db.pool)
        };
        assert_eq!(registry().await.unwrap(), "running");
        assert!(settled.try_recv().is_err() && history().is_empty());

        let history;
        if restart {
            // Lose the original pidfds before a second recovery can run.
            drop(cleanup);
            let mut restarted = LocalAgentRunPort::new(port.db.clone());
            restarted.process_registry = port.process_registry.clone();
            // A more recent error must not conceal an unconfirmed child.
            let later = AgentRuntimeError::new(AgentRuntimeErrorKind::Unknown, "later diagnostic");
            record_error(&port, &request, &attempt, later).await;
            settled = restarted.subscribe_terminal_events();
            let before_exit = recovery_history(&restarted, "");
            restarted.reconcile_process_hosts().await;
            // The third disconnect enters recovery at about three seconds.
            assert!(
                tokio::time::timeout(Duration::from_secs(5), settled.recv())
                    .await
                    .is_err()
            );
            let status = restarted.host_status(request.agent_run_id).await.unwrap();
            assert!(status.connection_failed);
            assert_eq!(registry().await.unwrap(), "running");
            let state = restarted.query(request.agent_run_id).await.unwrap().state;
            assert_eq!(state.status, initial);
            assert!(before_exit().is_empty());
            assert!(!captured.exited().unwrap());
            history = recovery_history(&restarted, "");
            drop(release);
            restarted.reconcile_process_hosts().await;
        } else {
            // Another failed stop must not append the same diagnostic again.
            assert!(recover().await.is_err());
            assert_eq!(run_state().await.last_event_sequence, sequence + 1);
            cleanup.deny_descendant_stop = false;
            history = recovery_history(&port, "");
            assert!(
                port.recover_dead_process_host(&request, &attempt, &host, &assets, &mut cleanup)
                    .await
                    .unwrap()
            );
        }
        assert!(
            tokio::time::timeout(Duration::from_secs(2), lines.next_line())
                .await
                .unwrap()
                .unwrap()
                .is_none()
        );
        let end = tokio::time::timeout(Duration::from_secs(10), settled.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(end.status, expected);
        port.reconcile_process_hosts().await;
        assert_eq!(history(), [event]);
        assert_eq!(registry().await.unwrap(), "exited");
        assert!(settled.try_recv().is_err());
    }
}

#[tokio::test]
async fn descendant_failure_without_identity_is_not_exit_evidence() {
    let (_root, port, request, attempt) = notification_host().await;
    let error = AgentRuntimeError::new(
        AgentRuntimeErrorKind::ProcessCrashed,
        format!("{}permission denied", ProviderCleanup::FAILURE),
    );
    record_error(&port, &request, &attempt, error).await;
    assert!(
        port.confirm_recorded_descendants(attempt.run_attempt_id)
            .await
            .is_err()
    );
    assert!(
        !port
            .confirm_recorded_descendants(Uuid::new_v4())
            .await
            .unwrap()
    );
}
