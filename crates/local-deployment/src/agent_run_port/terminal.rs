//! The Server alone maps a settled Attempt and its independent observations
//! to a canonical lifecycle. The DB projects exactly those events.
use executors::runtime::{NativeAuditIntegrityStatus, NativeAuditManifest};

use super::*;

pub(super) struct Terminal {
    observations: HostObservations,
    recovery_diagnostic: Option<&'static str>,
    pub settlement: HostSettlement,
}

impl Terminal {
    pub(super) fn launch_failed(reason: String) -> Self {
        Self {
            observations: HostObservations {
                launch_error: Some(AgentRuntimeError::new(
                    AgentRuntimeErrorKind::StartupFailed,
                    reason,
                )),
                ..Default::default()
            },
            recovery_diagnostic: None,
            settlement: HostSettlement {
                process: ProcessSettlement::Released,
                manifest: None,
            },
        }
    }
    pub(super) fn unconfirmed(reason: String) -> Self {
        Self {
            observations: HostObservations {
                stop_error: Some(reason),
                ..Default::default()
            },
            recovery_diagnostic: None,
            settlement: HostSettlement {
                process: ProcessSettlement::Released,
                manifest: None,
            },
        }
    }
    pub(super) fn missing(process: ProcessSettlement) -> Self {
        Self {
            observations: HostObservations::default(),
            recovery_diagnostic: Some(match process {
                ProcessSettlement::Abandoned => "Worker assignment was revoked. Stop unconfirmed.",
                ProcessSettlement::Released => "Host launch state unknown; work was never sent",
                ProcessSettlement::Exited { .. } => {
                    "Host and provider stopped without a verified terminal record; exit code and exact exit time unavailable"
                }
            }),
            settlement: HostSettlement {
                process,
                manifest: None,
            },
        }
    }

    pub(super) fn observed(
        mut observations: HostObservations,
        manifest: Option<NativeAuditManifest>,
        observed_at: chrono::DateTime<Utc>,
        started: bool,
        confirmed_exit_at: Option<chrono::DateTime<Utc>>,
    ) -> Result<Self, AgentRunPortError> {
        let process = if !started && observations.launch_error.is_some() {
            ProcessSettlement::Released
        } else if started
            && (confirmed_exit_at.is_some()
                || (observations.process_exited && observations.group_stopped))
            && observations.descendants_stopped
        {
            ProcessSettlement::Exited {
                code: observations.exit_code,
                observed_at: if observations.process_exited {
                    observed_at
                } else {
                    confirmed_exit_at.unwrap_or(observed_at)
                },
            }
        } else {
            return Err(AgentRunPortError::Unavailable(
                "provider or descendant stop is unconfirmed".into(),
            ));
        };
        if let Some(manifest) = &manifest
            && !matches!(
                manifest.integrity_status,
                NativeAuditIntegrityStatus::Complete | NativeAuditIntegrityStatus::Recovered
            )
        {
            observations
                .audit_error
                .get_or_insert_with(|| format!("Native Audit {:?}", manifest.integrity_status));
        }
        Ok(Self {
            observations,
            recovery_diagnostic: None,
            settlement: HostSettlement { process, manifest },
        })
    }

    pub(super) fn audit_failure(mut self, reason: String) -> Self {
        self.observations.audit_error.get_or_insert(reason);
        self
    }

    fn decide(&self, current: AgentRunStatus) -> (AgentRunStatus, Vec<AgentRuntimeError>) {
        let facts = &self.observations;
        let mut errors = Vec::new();
        if let Some(reason) = self.recovery_diagnostic {
            errors.push(AgentRuntimeError::new(
                AgentRuntimeErrorKind::ProcessCrashed,
                reason,
            ));
        }
        if let Some(error) = &facts.launch_error {
            errors.push(error.clone());
        }
        if let Some(error) = &facts.protocol_error {
            errors.push(AgentRuntimeError::new(
                AgentRuntimeErrorKind::OutputParseFailed,
                error,
            ));
        }
        let failed = facts.provider_success == Some(false)
            || (facts.natural_exit && facts.exit_code != Some(0));
        if failed {
            errors.push(facts.provider_error.clone().unwrap_or_else(|| {
                AgentRuntimeError::new(
                    AgentRuntimeErrorKind::ProcessCrashed,
                    "Provider reported failure or exited unsuccessfully",
                )
            }));
        }
        if let Some(error) = &facts.stop_error {
            errors.push(AgentRuntimeError::new(
                AgentRuntimeErrorKind::ProcessCrashed,
                error,
            ));
        }
        if let Some(error) = &facts.audit_error {
            errors.push(AgentRuntimeError::new(
                AgentRuntimeErrorKind::Unknown,
                error,
            ));
        }
        let status = if current == AgentRunStatus::Cancelling {
            AgentRunStatus::Cancelled
        } else if facts.audit_error.is_some() {
            AgentRunStatus::AuditFailed
        } else if facts.stop_error.is_some() {
            AgentRunStatus::Crashed
        } else if facts.launch_error.is_some() || facts.protocol_error.is_some() || failed {
            AgentRunStatus::Failed
        } else if facts.provider_success == Some(true) {
            AgentRunStatus::Succeeded
        } else {
            if errors.is_empty() {
                errors.push(AgentRuntimeError::new(
                    AgentRuntimeErrorKind::ProcessCrashed,
                    "Provider exited without provider success evidence",
                ));
            }
            AgentRunStatus::Crashed
        };
        (status, errors)
    }

    pub(super) fn events(
        &self,
        request: &AgentRunRequestEnvelope,
        attempt: &RunAttemptRequest,
        current: AgentRunStatus,
        at: chrono::DateTime<Utc>,
        event_id: Option<Uuid>,
    ) -> Vec<AgentEventEnvelope> {
        let (status, errors) = self.decide(current);
        let mut events = Vec::new();
        for error in errors {
            let error = error.with_provider(Some(request.provider_id.as_str()));
            events.push(LocalAgentRunPort::staged_event(
                request,
                attempt,
                AgentEventPayload::Error { error },
                vec![],
                at,
                None,
            ));
        }
        events.push(LocalAgentRunPort::staged_event(
            request,
            attempt,
            AgentEventPayload::LifecycleChanged { status },
            vec![],
            at,
            event_id,
        ));
        events
    }
}

#[cfg(test)]
#[test]
fn success_needs_provider_confirmation_and_no_observed_failure() {
    use AgentRunStatus::*;
    for (success, natural, code, expected) in [
        (None, true, Some(0), Crashed),
        (Some(false), true, Some(0), Failed),
        (Some(true), true, Some(1), Failed),
        (Some(true), false, None, Succeeded),
    ] {
        let terminal = Terminal::observed(
            HostObservations {
                process_exited: true,
                group_stopped: true,
                descendants_stopped: true,
                provider_success: success,
                natural_exit: natural,
                exit_code: code,
                ..Default::default()
            },
            None,
            Utc::now(),
            true,
            None,
        )
        .unwrap();
        assert_eq!(terminal.decide(Running).0, expected);
        assert_eq!(terminal.decide(Cancelling).0, Cancelled);
    }
}
