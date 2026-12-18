//! Only the APH transport changes for remote Runs. The existing journal
//! cursor, canonical event reducer, command admission and notification bus
//! remain authoritative on Main.
use std::sync::atomic::Ordering;

use anyhow::{Context, ensure};
use executors::{
    aph::{AgentCommand, AgentOperation, AgentResponse, AgentStop},
    runtime::NativeAuditManifest,
};
use serde::Deserialize;
use services::services::remote_workspace::{
    collect_run,
    transport::{self, Target},
};

use super::*;

#[derive(Serialize, Deserialize)]
pub(super) struct Pending {
    through: u64,
    events: Vec<AgentEventEnvelope>,
    manifest: Option<NativeAuditManifest>,
}

impl Pending {
    pub(super) fn unstarted(event: AgentEventEnvelope) -> Self {
        Self {
            through: 0,
            events: vec![event],
            manifest: None,
        }
    }

    fn status(&self) -> anyhow::Result<AgentRunStatus> {
        match self.events.last().map(|ev| &ev.payload) {
            Some(AgentEventPayload::LifecycleChanged { status }) if status.is_terminal() => {
                Ok(*status)
            }
            _ => anyhow::bail!("Missing settled terminal"),
        }
    }
}

pub(super) fn unavailable(error: impl std::fmt::Display) -> AgentRunPortError {
    AgentRunPortError::Unavailable(error.to_string())
}

impl LocalAgentRunPort {
    /// A missing assignment never turns a remote Attempt into a local one.
    pub(super) async fn remote_target(
        &self,
        attempt: &RunAttemptRequest,
    ) -> Result<Option<Target>, AgentRunPortError> {
        let worker: Option<Uuid> =
            sqlx::query_scalar("SELECT worker_id FROM agent_run_attempts WHERE id=?")
                .bind(attempt.run_attempt_id)
                .fetch_one(&self.db.pool)
                .await
                .map_err(port_database)?;
        let Some(worker_id) = worker else {
            return Ok(None);
        };
        let assignment = Assignment::find(&self.db.pool, attempt.workspace.workspace_id)
            .await
            .map_err(port_database)?
            .ok_or_else(|| {
                AgentRunPortError::Rejected("Remote Workspace no longer assigned".into())
            })?;
        assignment
            .check_attempt(
                &mut *self.db.pool.acquire().await.map_err(port_database)?,
                attempt.agent_run_id,
                attempt.run_attempt_id,
                false,
            )
            .await
            .map_err(|e| AgentRunPortError::Rejected(e.to_string()))?;
        Ok(Some(Target {
            worker_id,
            workspace_id: assignment.workspace_id,
            generation: assignment.generation,
            run_id: Some(attempt.agent_run_id),
            attempt_id: Some(attempt.run_attempt_id),
        }))
    }

    pub(super) async fn agent_call(
        &self,
        attempt: &RunAttemptRequest,
        operation: AgentOperation,
    ) -> Result<AgentResponse, AgentRunPortError> {
        let target = self
            .remote_target(attempt)
            .await?
            .ok_or_else(|| AgentRunPortError::Rejected("Missing remote Attempt".into()))?;
        let instance:String=sqlx::query_scalar("SELECT host_instance_id FROM agent_process_registry WHERE run_attempt_id=? AND registry_status='reserved'")
            .bind(attempt.run_attempt_id).fetch_one(&self.db.pool).await.map_err(port_database)?;
        let instance = Uuid::parse_str(&instance).map_err(unavailable)?;
        let value = serde_json::to_value(AgentCommand {
            instance,
            session: attempt.session_id,
            operation,
        })
        .map_err(unavailable)?;
        let result = transport::call(&self.db.pool, &target, "agent.call", value, None, None)
            .await
            .map_err(unavailable)?;
        let page: AgentResponse = serde_json::from_value(result).map_err(unavailable)?;
        if page.instance != instance {
            return Err(AgentRunPortError::Rejected("Foreign remote APH".into()));
        }
        if let Some(error) = page.error {
            return Err(unavailable(error));
        }
        Ok(page)
    }

    pub(super) async fn launch_remote(
        &self,
        request: &AgentRunRequestEnvelope,
        attempt: &RunAttemptRequest,
        launch: &FrozenDirectProviderLaunchSpec,
        mut host: HostLaunchRequest,
    ) -> Result<(), AgentRunPortError> {
        let id = attempt.run_attempt_id;
        let mut tx = self
            .db
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(port_database)?;
        AgentRunRecord::check_pending_launch_issue(&mut tx, id)
            .await
            .map_err(|e| AgentRunPortError::Rejected(e.to_string()))?;
        let reserved=sqlx::query("UPDATE agent_process_registry SET host_instance_id=?,host_protocol_version=?,launch_requested=0,updated_at=?
            WHERE run_attempt_id=? AND launch_requested=1 AND starting_failure_pending=0 AND registry_status='reserved'
            AND host_instance_id IS NULL AND EXISTS(SELECT 1 FROM agent_run_attempts a WHERE a.id=? AND a.worker_id IS NOT NULL
            AND a.status='starting' AND a.remote_terminal IS NULL)")
            .bind(Uuid::new_v4().to_string()).bind(i64::from(HOST_PROTOCOL_VERSION)).bind(Utc::now()).bind(id).bind(id)
            .execute(&mut *tx).await.map_err(port_database)?;
        if reserved.rows_affected() != 1 {
            return Err(AgentRunPortError::Rejected(
                "Launch already claimed or superseded".into(),
            ));
        }
        tx.commit().await.map_err(port_database)?;
        // Worker builds the audited payload after adding local instructions
        // and MCP paths. Never send Main's credentials or artifact locations.
        host.audited_launch_payload.clear();
        let operation = AgentOperation::Launch {
            launch: Box::new(host),
            source_completion: launch.source_completion,
            issue: launch.issue,
        };
        if let Err(error) = self.agent_call(attempt, operation).await {
            tracing::warn!(%error,%id,"Launch unconfirmed. Recovering through APH observations");
        }
        self.observe(request.clone(), attempt.clone());
        Ok(())
    }

    /// Keep the result pending across disconnects and restarts. No lifecycle,
    /// Session notification or new Attempt can pass the collection barrier.
    pub(super) async fn stage_remote(
        &self,
        attempt: &RunAttemptRequest,
        result: Pending,
    ) -> Result<(), AgentRunPortError> {
        let mut tx = self
            .db
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(port_database)?;
        let saved=sqlx::query("UPDATE agent_run_attempts SET collecting=?,remote_terminal=? WHERE id=? AND worker_id IS NOT NULL
            AND remote_terminal IS NULL AND status NOT IN ('succeeded','failed','cancelled','crashed','audit_failed')
            AND EXISTS(SELECT 1 FROM agent_runs r JOIN workspace_assignments w ON r.workspace_id=w.workspace_id
            WHERE r.id=agent_run_attempts.agent_run_id AND w.worker_id=agent_run_attempts.worker_id
            AND w.generation=agent_run_attempts.assignment_generation AND NOT w.revoked)
            AND NOT EXISTS(SELECT 1 FROM agent_run_attempts later WHERE later.agent_run_id=agent_run_attempts.agent_run_id
            AND later.attempt_number>agent_run_attempts.attempt_number)")
            .bind(result.status().map_err(unavailable)?==AgentRunStatus::Succeeded).bind(Json(result)).bind(attempt.run_attempt_id).execute(&mut *tx).await.map_err(port_database)?;
        if saved.rows_affected() != 1 {
            return Err(AgentRunPortError::Rejected(
                "Remote result is no longer current".into(),
            ));
        }
        sqlx::query("UPDATE agent_process_registry SET launch_requested=0, starting_failure_pending=0 WHERE run_attempt_id=?")
            .bind(attempt.run_attempt_id).execute(&mut *tx).await.map_err(port_database)?;
        db::ui_changes::commit(tx, &self.db.pool, db::ui_changes::UiChange::Workspaces)
            .await
            .map_err(port_database)?;
        Ok(())
    }

    pub(crate) async fn close_interrupted_collections(&self) -> Result<(), sqlx::Error> {
        sqlx::query("UPDATE agent_run_attempts AS a SET collecting=0,
            collection_error=CASE WHEN EXISTS(SELECT 1 FROM workspace_collections c WHERE c.request_id=a.id AND c.generation=a.assignment_generation) THEN NULL ELSE coalesce(collection_error,'Collection interrupted') END
            WHERE collecting OR remote_terminal IS NOT NULL")
            .execute(&self.db.pool).await?;
        Ok(())
    }

    pub async fn retry_collection(&self, workspace: Uuid, attempt: Uuid) -> anyhow::Result<()> {
        let pool = &self.db.pool;
        let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
        let a = Assignment::find(&mut *tx, workspace)
            .await?
            .context("No remote assignment")?;
        a.check_next_run(&mut tx).await?;
        ensure!(
            a.latest(&mut tx).await? == Some(attempt) && a.uncollected(&mut tx).await?,
            "Stale collection request"
        );
        let run=sqlx::query_scalar("UPDATE agent_run_attempts SET collecting=1 WHERE id=? AND status='succeeded' AND collection_error IS NOT NULL RETURNING agent_run_id")
           .bind(attempt).fetch_one(&mut *tx).await?;
        tx.commit().await?;
        self.transfer_result(workspace, run, attempt, true).await
    }

    async fn transfer_result(
        &self,
        workspace: Uuid,
        run: Uuid,
        attempt: Uuid,
        retry: bool,
    ) -> anyhow::Result<()> {
        let result = collect_run(&self.db.pool, workspace, run, attempt, retry).await;
        let error = result.as_ref().err().map(|e| format!("{e:#}"));
        sqlx::query("UPDATE agent_run_attempts SET collecting=0,collection_error=? WHERE id=? AND (collecting OR remote_terminal IS NOT NULL)")
            .bind(error).bind(attempt).execute(&self.db.pool).await?;
        if let Some(sender) = &self.publications {
            let _ = sender.send(workspace);
        }
        result
    }

    pub(super) async fn finish_collection(
        &self,
        workspace: Uuid,
        run: Uuid,
        attempt: Uuid,
    ) -> anyhow::Result<()> {
        let (Json(pending), start): (Json<Pending>, bool) =
            sqlx::query_as("SELECT remote_terminal,collecting FROM agent_run_attempts WHERE id=?")
                .bind(attempt)
                .fetch_one(&self.db.pool)
                .await?;
        if pending.status()? == AgentRunStatus::Succeeded && start {
            // Consume the automatic attempt before any RPC. The saved terminal
            // still blocks admission until projection, including on DB errors.
            let claimed=sqlx::query("UPDATE agent_run_attempts SET collecting=0,collection_error='Collection interrupted' WHERE id=? AND collecting AND remote_terminal IS NOT NULL")
                .bind(attempt).execute(&self.db.pool).await?;
            ensure!(claimed.rows_affected() == 1, "Collection superseded");
            if let Err(error) = self.transfer_result(workspace, run, attempt, false).await {
                tracing::warn!(%error,%attempt,"Remote collection failed");
            }
        } else if pending.status()? != AgentRunStatus::Succeeded {
            sqlx::query("UPDATE agent_run_attempts SET collection_error=NULL WHERE id=?")
                .bind(attempt)
                .execute(&self.db.pool)
                .await?;
        }
        self.project_remote(run, attempt, pending, ProcessSettlement::Released)
            .await
    }

    async fn project_remote(
        &self,
        run: Uuid,
        attempt: Uuid,
        pending: Pending,
        process: ProcessSettlement,
    ) -> anyhow::Result<()> {
        let guard = self.event_write_lock.lock().await;
        let committed = AgentEventRecord::append_and_project_host_batch(
            &self.db.pool,
            &pending.events,
            &[],
            &[],
            attempt,
            pending.through,
            Some(&HostSettlement {
                process,
                manifest: pending.manifest,
            }),
        )
        .await?;
        drop(guard);
        let mut notification = None;
        for event in committed.value {
            if let AgentEventPayload::LifecycleChanged { status } = event.payload
                && status.is_terminal()
            {
                notification = Some(AgentRunTerminalEvent {
                    agent_run_id: run,
                    session_id: event.session_id,
                    status,
                });
            }
            self.event_senders.send(run, event);
        }
        if let Some(notification) = notification {
            let _ = self.terminal_event_sender.send(notification);
        }
        db::domain_events::publish(&self.db.pool, committed.events);
        Ok(())
    }

    pub async fn resume_remote(&self, worker: Uuid) {
        let runs=sqlx::query_scalar::<_,Uuid>("SELECT a.agent_run_id FROM agent_run_attempts a JOIN agent_process_registry p ON p.run_attempt_id=a.id
            WHERE a.worker_id=? AND (a.remote_terminal IS NOT NULL OR p.host_instance_id IS NOT NULL)
            AND a.status NOT IN ('succeeded','failed','cancelled','crashed','audit_failed')")
            .bind(worker).fetch_all(&self.db.pool).await;
        match runs {
            Ok(runs) => {
                for run in runs {
                    match self.load_request(run).await {
                        Ok((request, attempt)) => self.observe(request, attempt),
                        Err(error) => tracing::warn!(%run,%error,"Cannot recover remote Attempt"),
                    }
                }
            }
            Err(error) => tracing::warn!(%worker,%error,"Cannot discover remote Attempts"),
        }
    }

    pub(super) async fn monitor_remote(
        &self,
        request: &AgentRunRequestEnvelope,
        attempt: &RunAttemptRequest,
        observer: &AttemptObserver,
    ) {
        let id = attempt.run_attempt_id;
        loop {
            let result = self.poll_remote(request, attempt, observer).await;
            match result {
                Ok(true) => {
                    observer.connection_failed.store(false, Ordering::Relaxed);
                }
                Ok(false) => return,
                Err(error) => {
                    observer.connection_failed.store(true, Ordering::Relaxed);
                    tracing::debug!(%error,%id,"Remote APH observation interrupted");
                    tokio::select! {
                        _=observer.wake.notified()=>{},
                        _=tokio::time::sleep(Duration::from_secs(3))=>{},
                    }
                }
            }
        }
    }

    pub(super) async fn poll_remote(
        &self,
        request: &AgentRunRequestEnvelope,
        attempt: &RunAttemptRequest,
        observer: &AttemptObserver,
    ) -> anyhow::Result<bool> {
        let id = attempt.run_attempt_id;
        let Some(host) = self.host_observation(attempt).await? else {
            return Ok(false);
        };
        if host.attempt_status.is_terminal() {
            return Ok(false);
        }
        if host.collecting {
            self.finish_collection(request.workspace.workspace_id, request.agent_run_id, id)
                .await?;
            return Ok(false);
        }
        require_host_protocol(host.host_protocol_version)?;
        let after = u64::try_from(host.last_host_event_sequence)?;
        // Only a pending read can be interrupted by a cancellation wake.
        // Never drop collection or a DB commit in response to reconnection.
        let page = tokio::select! {
            _=observer.wake.notified()=>return Ok(true),
            reply=self.agent_call(attempt,AgentOperation::Observe{after,cancel:host.attempt_status==AgentRunStatus::Cancelling})=>reply?,
        };
        let last = page.event.as_ref().map_or(after, |e| e.sequence);
        let terminal = match page.event {
            Some(event) if matches!(event.payload, HostEventPayload::Terminal { .. }) => {
                Some(event)
            }
            Some(event) => {
                self.apply_host_events(request, attempt, vec![event])
                    .await?;
                None
            }
            None => None,
        };
        if terminal.is_none() && page.stopped.is_none() {
            return Ok(true);
        }
        let _command = self
            .command_locks
            .get(request.agent_run_id)
            .await
            .lock_owned()
            .await;
        let _controls = self
            .control_locks
            .get(request.agent_run_id)
            .await
            .lock_owned()
            .await;
        let guard = self.event_write_lock.lock().await;
        let host = self
            .host_observation(attempt)
            .await?
            .context("Attempt replaced")?;
        let cursor = u64::try_from(host.last_host_event_sequence)?;
        let (settled, at, event_id) = if let Some(event) = terminal {
            ensure!(
                event.sequence == cursor + 1 && crate::process_host::journal::identity(&event, id),
                "Invalid remote Terminal sequence or identity"
            );
            let HostEventPayload::Terminal {
                observations,
                audit_manifest,
            } = event.payload
            else {
                unreachable!()
            };
            ensure!(
                audit_manifest.session_id == request.session_id
                    && audit_manifest.agent_run_id == request.agent_run_id,
                "Foreign remote audit"
            );
            (
                Terminal::observed(
                    *observations,
                    Some(audit_manifest),
                    event.timestamp,
                    cursor > 0,
                    matches!(page.stopped, Some(AgentStop::RecoveredExit)).then(Utc::now),
                )?,
                event.timestamp,
                Some(event.event_id),
            )
        } else {
            ensure!(cursor == last, "Incomplete remote recovery");
            let missing = || {
                Terminal::missing(ProcessSettlement::Exited {
                    code: None,
                    observed_at: Utc::now(),
                })
            };
            let terminal = match page.stopped {
                Some(AgentStop::Unsent(reason)) if cursor == 0 => Terminal::launch_failed(reason),
                Some(AgentStop::Unconfirmed(reason)) => Terminal::unconfirmed(reason),
                Some(AgentStop::AuditFailed(reason)) => missing().audit_failure(reason),
                Some(AgentStop::MissingTerminal) if cursor > 0 => missing(),
                _ => anyhow::bail!("Missing remote stop evidence"),
            };
            (terminal, Utc::now(), None)
        };
        let ack_target = if event_id.is_some() {
            self.remote_target(attempt).await?
        } else {
            None
        };
        let events = settled.events(request, attempt, host.attempt_status, at, event_id);
        self.stage_remote(
            attempt,
            Pending {
                through: last,
                events,
                manifest: settled.settlement.manifest,
            },
        )
        .await?;
        drop(guard);
        drop(_command);
        if let Some(target) = ack_target {
            let pool = self.db.pool.clone();
            let input = serde_json::to_value(AgentCommand {
                instance: page.instance,
                session: request.session_id,
                operation: AgentOperation::Ack { through: last },
            })?;
            tokio::spawn(async move {
                let _ = transport::call(&pool, &target, "agent.call", input, None, None).await;
            });
        }
        Ok(true)
    }
}

impl LocalAgentRunPort {
    /// Offline relocation or archival has revoked the assignment. No signal is sent.
    pub async fn abandon_remote(&self, workspace: Uuid, generation: i64) -> anyhow::Result<()> {
        let pool = &self.db.pool;
        let current = Assignment::find(pool, workspace)
            .await?
            .context("Remote assignment missing")?;
        ensure!(
            current.revoked && current.generation == generation,
            "Assignment must be revoked before rescue"
        );
        let runs:Vec<Uuid>=sqlx::query_scalar("SELECT r.id FROM agent_runs r JOIN agent_run_attempts a ON a.agent_run_id=r.id
            WHERE r.workspace_id=? AND a.assignment_generation=? AND a.status NOT IN ('succeeded','failed','cancelled','crashed','audit_failed')")
            .bind(workspace).bind(generation).fetch_all(pool).await?;
        for run in runs {
            let _command = self.command_locks.get(run).await.lock_owned().await;
            let (request, attempt) = self.load_request(run).await?;
            let id = attempt.run_attempt_id;
            // Revocation fences new observations. Keep a terminal result already
            // received on Main, even if its transfers did not finish.
            let saved: Option<Json<Pending>> =
                sqlx::query_scalar("SELECT remote_terminal FROM agent_run_attempts WHERE id=?")
                    .bind(id)
                    .fetch_one(pool)
                    .await?;
            let pending = if let Some(Json(pending)) = saved {
                if pending.status()? == AgentRunStatus::Succeeded {
                    sqlx::query("UPDATE agent_run_attempts SET collection_error=coalesce(collection_error,'Collection interrupted')
                       WHERE id=? AND NOT EXISTS(SELECT 1 FROM workspace_collections WHERE request_id=? AND generation=?)")
                       .bind(id).bind(id).bind(generation).execute(pool).await?;
                }
                pending
            } else {
                let terminal = Terminal::missing(ProcessSettlement::Abandoned);
                let mut events = terminal.events(
                    &request,
                    &attempt,
                    AgentRunStatus::Running,
                    Utc::now(),
                    None,
                );
                // A Retry must enter its own lifecycle before any diagnostic.
                events.rotate_right(1);
                Pending {
                    events,
                    through: self.load_host_cursor(&attempt).await?,
                    manifest: None,
                }
            };
            self.project_remote(run, id, pending, ProcessSettlement::Abandoned)
                .await?;
            if let Some(observer) = self.observers.lock().unwrap().get(&id) {
                observer.wake.notify_one();
            }
        }
        let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
        sqlx::query("UPDATE execution_processes SET status='failed',completed_at=?,updated_at=? WHERE status='running'
            AND session_id IN (SELECT id FROM sessions WHERE workspace_id=? AND assignment_generation=?)
            AND EXISTS(SELECT 1 FROM workspace_assignments WHERE workspace_id=? AND generation=? AND revoked)")
            .bind(Utc::now()).bind(Utc::now()).bind(workspace).bind(generation).bind(workspace).bind(generation).execute(&mut *tx).await?;
        db::ui_changes::commit(tx, pool, db::ui_changes::UiChange::ExecutionProcesses).await?;
        Ok(())
    }
}
