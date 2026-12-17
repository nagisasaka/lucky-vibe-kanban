//! One owner per Attempt, from first launch through reconnection and recovery.
use std::sync::atomic::{AtomicBool, Ordering};

use services::services::agent_runtime::AgentHostStatus;
use tokio::sync::Notify;

use super::*;

const FORCE_AFTER: chrono::Duration = chrono::Duration::seconds(30);
const FAILURE_THRESHOLD: usize = 3;

#[derive(Default)]
pub(super) struct AttemptObserver {
    pub(super) wake: Notify,
    pub(super) connection_failed: AtomicBool,
}

impl LocalAgentRunPort {
    /// Startup never resends Launch. Load the envelopes together with the
    /// reservation so a second failed lookup cannot silently lose a watcher.
    pub async fn reconcile_process_hosts(&self) {
        loop {
            let rows = sqlx::query(
                "SELECT r.request_envelope,a.request_envelope FROM agent_process_registry p
                 JOIN agent_run_attempts a ON a.id=p.run_attempt_id
                 JOIN agent_runs r ON r.id=a.agent_run_id
                 WHERE a.status NOT IN ('succeeded','failed','cancelled','crashed','audit_failed')
                   AND p.registry_status IN ('reserved','running','spawned','unreachable')
                   AND ((p.host_endpoint IS NOT NULL AND p.host_token IS NOT NULL) OR (a.worker_id IS NOT NULL AND (p.host_instance_id IS NOT NULL OR a.remote_terminal IS NOT NULL)))
                   AND NOT EXISTS(SELECT 1 FROM agent_run_attempts later
                       WHERE later.agent_run_id=a.agent_run_id AND later.attempt_number>a.attempt_number)"
            ).fetch_all(&self.db.pool).await;
            match rows {
                Ok(rows) => {
                    use sqlx::Row;
                    for row in rows {
                        match (
                            row.try_get::<Json<AgentRunRequestEnvelope>, _>(0),
                            row.try_get::<Json<RunAttemptRequest>, _>(1),
                        ) {
                            (Ok(request), Ok(attempt)) => self.observe(request.0, attempt.0),
                            (Err(error), _) | (_, Err(error)) => {
                                tracing::error!(%error, "invalid persisted host attachment")
                            }
                        }
                    }
                    return;
                }
                Err(error) => {
                    tracing::warn!(%error, "retrying process host discovery");
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            }
        }
    }

    pub(super) fn observe(&self, request: AgentRunRequestEnvelope, attempt: RunAttemptRequest) {
        let id = attempt.run_attempt_id;
        let mut observers = self.observers.lock().unwrap();
        let observer = match observers.entry(id) {
            Entry::Occupied(entry) => {
                entry.get().wake.notify_one();
                return;
            }
            Entry::Vacant(entry) => entry.insert(Arc::default()).clone(),
        };
        let port = self.clone();
        tokio::spawn(async move {
            port.monitor(&request, &attempt, &observer).await;
            port.observers.lock().unwrap().remove(&id);
        });
    }

    async fn monitor(
        &self,
        request: &AgentRunRequestEnvelope,
        attempt: &RunAttemptRequest,
        observer: &AttemptObserver,
    ) {
        let mut cleanup = ProviderCleanup::default();
        let mut failures = 0usize;
        let mut subscription = None;
        let mut cancel_sent = false;
        let mut checked_idle = false;
        loop {
            let host = match self.host_observation(attempt).await {
                Ok(Some(row)) if !row.attempt_status.is_terminal() => row,
                Ok(_) => return,
                Err(error) => {
                    tracing::warn!(%error, "cannot read process host cursor; retrying");
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    continue;
                }
            };
            if host.worker_id.is_some() {
                return self.monitor_remote(request, attempt, observer).await;
            }
            let (Some(endpoint), Some(token), Some(instance)) = (
                &host.host_endpoint,
                &host.host_token,
                &host.host_instance_id,
            ) else {
                return;
            };
            if let Err(error) = require_host_protocol(host.host_protocol_version) {
                tracing::error!(%error, "cannot observe process host");
                return;
            }
            let after_sequence = host.last_host_event_sequence as u64;
            if host.pid.is_none() && (!checked_idle || host.host_pid.is_none()) {
                // Takes the Host's Launch fence. A Launch in progress or
                // already accepted is never interrupted by this probe.
                checked_idle = send_host_command(endpoint, token, HostCommand::ReleaseIfIdle)
                    .await
                    .is_ok_and(|reply| {
                        reply.host_instance_id.to_string() == *instance && reply.error.is_none()
                    });
                if host.host_pid.is_none() && after_sequence == 0 {
                    // v3 writes the Host PID before sending Launch. Only a
                    // restarted Server sees an abandoned pre-handshake fence.
                    match self.release_unsent(request, attempt).await {
                        Ok(()) => return,
                        Err(error) => {
                            tracing::warn!(%error, "retrying pre-Launch release");
                            tokio::time::sleep(Duration::from_secs(1)).await;
                            continue;
                        }
                    }
                }
            }
            let cancelling = host.attempt_status == AgentRunStatus::Cancelling;
            if cancelling && !cancel_sent {
                cancel_sent = send_host_command(
                    endpoint,
                    token,
                    HostCommand::Control {
                        bytes: vec![],
                        control: Some(DirectControl::Cancel),
                        cancel: true,
                        after_sequence,
                    },
                )
                .await
                .is_ok_and(|reply| {
                    reply.host_instance_id.to_string() == *instance && reply.error.is_none()
                });
            }
            let next = async {
                if subscription.is_none() {
                    subscription =
                        Some(subscribe_host_events(endpoint, token, after_sequence).await?);
                }
                let response = read_host_subscription(subscription.as_mut().unwrap()).await?;
                if response.host_instance_id.to_string() != *instance {
                    return Err(crate::transport::TransportError::Protocol(
                        "host identity mismatch".into(),
                    ));
                }
                if let Some(error) = response.error {
                    return Err(crate::transport::TransportError::Protocol(error));
                }
                Ok(response)
            };
            let response = tokio::select! {
                response = next => response,
                _ = observer.wake.notified() => {
                    // A partially read frame cannot be reused.
                    subscription = None;
                    continue;
                }
                _ = tokio::time::sleep(Duration::from_secs(2)), if cancelling && !cancel_sent =>
                    Err(crate::transport::TransportError::TemporarilyUnavailable("stop and subscription unavailable".into())),
            };
            match response {
                Ok(response) => {
                    failures = 0;
                    observer.connection_failed.store(false, Ordering::Relaxed);
                    if let Err(error) = self
                        .apply_host_events(request, attempt, response.events)
                        .await
                    {
                        tracing::warn!(%error, "retrying Host page from committed cursor");
                        subscription = None;
                    } else {
                        if response.terminal {
                            subscription = None;
                        }
                        continue;
                    }
                }
                Err(error) => {
                    subscription = None;
                    cancel_sent = false;
                    failures = failures.saturating_add(1);
                    if failures >= FAILURE_THRESHOLD {
                        observer.connection_failed.store(true, Ordering::Relaxed);
                        tracing::debug!(%error, "process host disconnected");
                        match self
                            .recover_dead_process_host(
                                request,
                                attempt,
                                &host,
                                &utils::assets::asset_dir(),
                                &mut cleanup,
                            )
                            .await
                        {
                            Ok(true) => return,
                            Ok(false) => {}
                            Err(error) => tracing::warn!(%error, "process host recovery pending"),
                        }
                    }
                }
            }
            tokio::select! {
                _ = observer.wake.notified() => {},
                _ = tokio::time::sleep(Duration::from_secs(1 << failures.saturating_sub(1).min(3))) => {},
            }
        }
    }

    pub async fn host_status(
        &self,
        agent_run_id: Uuid,
    ) -> Result<AgentHostStatus, AgentRunPortError> {
        let (status, _) = self.force_target(agent_run_id).await?;
        Ok(status)
    }

    pub async fn force_stop(
        &self,
        agent_run_id: Uuid,
        run_attempt_id: Uuid,
    ) -> Result<(), AgentRunPortError> {
        // Serialize the last identity check and signal with terminal projection.
        let _guard = self.event_write_lock.lock().await;
        let (status, target) = self.force_target(agent_run_id).await?;
        if status.force_allowed && status.run_attempt_id == run_attempt_id && target.is_none() {
            let (_, attempt) = self.load_request(agent_run_id).await?;
            if attempt.run_attempt_id != run_attempt_id {
                return Err(AgentRunPortError::Rejected("Attempt replaced".into()));
            }
            drop(_guard);
            self.agent_call(&attempt, AgentOperation::ForceStop).await?;
            return Ok(());
        }
        let Some(target) = target.filter(|_| status.run_attempt_id == run_attempt_id) else {
            return Err(AgentRunPortError::Rejected(
                "force stop is not available for this Attempt".into(),
            ));
        };
        target.kill()?;
        if let Some(observer) = self.observers.lock().unwrap().get(&run_attempt_id) {
            observer.wake.notify_one();
        }
        Ok(())
    }

    async fn force_target(
        &self,
        run: Uuid,
    ) -> Result<(AgentHostStatus, Option<ForceTarget>), AgentRunPortError> {
        type HostRow = (
            Uuid,
            Option<i64>,
            Option<String>,
            Option<Uuid>,
            Option<chrono::DateTime<Utc>>,
        );
        let (id, pid, identity, worker, since): HostRow =
            sqlx::query_as(
                "SELECT a.id,p.host_pid,p.host_start_identity,a.worker_id,
                 CASE WHEN a.status='cancelling' AND a.remote_terminal IS NULL THEN (
                    SELECT e.created_at FROM agent_events e
                    WHERE e.run_attempt_id=a.id AND json_extract(e.event_envelope,'$.payload.type')='lifecycle_changed'
                    AND json_extract(e.event_envelope,'$.payload.data.status')='cancelling' ORDER BY e.sequence LIMIT 1
                 ) END
                 FROM agent_run_attempts a JOIN agent_process_registry p ON p.run_attempt_id=a.id
                 WHERE a.agent_run_id=? ORDER BY a.attempt_number DESC LIMIT 1"
            ).bind(run).fetch_optional(&self.db.pool).await.map_err(port_database)?
            .ok_or(AgentRunPortError::NotFound(run))?;
        let cancellation_stalled = since.is_some_and(|at| Utc::now() - at >= FORCE_AFTER);
        let target = cancellation_stalled
            .then_some(())
            .and_then(|_| ForceTarget::open(pid?, identity.as_deref()?));
        let connection_failed = self
            .observers
            .lock()
            .unwrap()
            .get(&id)
            .is_some_and(|o| o.connection_failed.load(Ordering::Relaxed));
        Ok((
            AgentHostStatus {
                run_attempt_id: id,
                connection_failed,
                cancelling_since: since,
                cancellation_stalled,
                force_allowed: target.is_some()
                    || (cancellation_stalled
                        && if let Some(worker) = worker {
                            remote_workspace::transport::online(&self.db.pool, worker).await
                        } else {
                            false
                        }),
            },
            target,
        ))
    }
}

use executors::aph::ForceTarget;

#[cfg(all(test, target_os = "linux"))]
#[test]
fn mismatched_host_identity_cannot_be_targeted() {
    assert!(ForceTarget::open(i64::from(std::process::id()), "replaced").is_none());
}
