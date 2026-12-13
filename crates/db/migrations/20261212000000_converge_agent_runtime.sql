-- Abort the entire upgrade if any discarded value is still needed. Leave
-- historical evidence untouched for inspection with the previous binary.
CREATE TEMP TABLE runtime_cutover (
    turn_inputs_match INTEGER CHECK (turn_inputs_match),
    usage_matches INTEGER CHECK (usage_matches),
    no_old_usage INTEGER CHECK (no_old_usage),
    unused_registry_columns INTEGER CHECK (unused_registry_columns),
    settled_kanban_starts INTEGER CHECK (settled_kanban_starts),
    current_hosts INTEGER CHECK (current_hosts),
    current_settings INTEGER CHECK (current_settings),
    identifiable_answers INTEGER CHECK (identifiable_answers),
    no_retry_start_collision INTEGER CHECK (no_retry_start_collision)
);

INSERT INTO runtime_cutover SELECT
    NOT EXISTS (
        SELECT 1 FROM agent_turns t LEFT JOIN agent_runs r ON r.id=t.agent_run_id
        WHERE json(t.input_message) IS NOT json_extract(r.request_envelope,'$.input')
    ),
    NOT EXISTS (
        SELECT 1 FROM agent_run_usage_snapshots
        WHERE input_tokens IS NOT json_extract(event_json,'$.payload.data.input_tokens')
           OR output_tokens IS NOT json_extract(event_json,'$.payload.data.output_tokens')
           OR cached_input_tokens IS NOT json_extract(event_json,'$.payload.data.cached_input_tokens')
    ),
    NOT EXISTS (
        SELECT 1 FROM agent_events WHERE json_extract(event_envelope,'$.payload.type')='token_usage'
    ),
    NOT EXISTS (
        SELECT 1 FROM agent_process_registry WHERE supervisor_instance_id IS NOT NULL
            OR command_fingerprint IS NOT NULL OR lease_owner IS NOT NULL OR lease_expires_at IS NOT NULL
    ),
    NOT EXISTS (
        SELECT 1 FROM agent_process_registry p JOIN agent_run_attempts a ON a.id=p.run_attempt_id
        JOIN agent_runs r ON r.id=a.agent_run_id
        WHERE p.kanban_start_at_upgrade IS NOT NULL AND (
            r.status NOT IN ('succeeded','failed','cancelled','crashed','audit_failed')
            OR EXISTS (SELECT 1 FROM local_issues WHERE agent_status_owner=a.id)
        )
    ),
    NOT EXISTS (
        SELECT 1 FROM agent_process_registry WHERE host_protocol_version IS NOT 2
            AND (host_endpoint IS NOT NULL OR registry_status IN ('running','spawned','unreachable'))
    ),
    NOT EXISTS (
        SELECT 1 FROM agent_run_attempts
        WHERE json_type(request_envelope,'$.executor_config.profile') IS NOT NULL
           OR json_extract(request_envelope,'$.executor_config.executor') NOT IN ('CODEX','CLAUDE_CODE')
           OR (json_extract(request_envelope,'$.executor_config.executor')='CODEX' AND json_extract(request_envelope,'$.executor_config.permission_policy')='PLAN')
    ),
    NOT EXISTS (
        SELECT 1 FROM agent_question_answers a
        WHERE a.result IS NULL AND NOT EXISTS (
            SELECT 1 FROM agent_run_commands c JOIN agent_runs r ON r.id=c.agent_run_id
            JOIN agent_run_attempts t ON t.agent_run_id=r.id
                AND hex(t.id)=upper(replace(substr(a.question_id,1,36),'-',''))
            WHERE c.command_id=a.request_id AND r.session_id=a.session_id
              AND json_extract(c.command_envelope,'$.command.type')='steer'
              -- TEXT substr stops at embedded NULs in the answer. Match the suffix in bytes.
              AND substr(CAST(json_extract(c.command_envelope,'$.command.data.content') AS BLOB),
                         -length(CAST(char(10)||'LVK question: '||a.question_id||char(10)||'LVK question answer: ' AS BLOB))-36)
                  = CAST(char(10)||'LVK question: '||a.question_id||char(10)||'LVK question answer: '||
                    json_extract(c.command_envelope,'$.command_id') AS BLOB)
        )
    ),
    NOT EXISTS (
        SELECT 1 FROM agent_projection_failures f JOIN agent_run_state s ON s.agent_run_id=f.agent_run_id
        WHERE s.projection_status='projection_degraded' AND s.last_run_attempt_id=f.run_attempt_id
          AND s.last_run_attempt_number>1 AND f.host_event_sequence=1
          AND f.error_kind='non_retryable_projection'
          AND f.reason LIKE 'idempotency key % was reused with different agent event identity or payload'
    );
DROP TABLE runtime_cutover;

ALTER TABLE agent_turns DROP COLUMN input_message;
ALTER TABLE agent_run_usage_snapshots DROP COLUMN input_tokens;
ALTER TABLE agent_run_usage_snapshots DROP COLUMN output_tokens;
ALTER TABLE agent_run_usage_snapshots DROP COLUMN cached_input_tokens;

DROP INDEX idx_agent_events_observation_legacy_answers;
-- Limit each question’s search for later messages to user replies in its attempt.
CREATE INDEX idx_agent_events_attempt_user_messages
ON agent_events (run_attempt_id, sequence)
WHERE json_extract(event_envelope, '$.payload.type') = 'message'
  AND json_extract(event_envelope, '$.payload.data.message.role') = 'user';

-- UNIQUE(agent_run_id,attempt_number) covers the same leading key.
DROP INDEX idx_agent_run_attempts_agent_run_id;

DROP TRIGGER release_unstarted_agent_reservation;
DROP TRIGGER workspace_diff_stats_on_process_start;

CREATE TABLE agent_process_registry_next (
    id                    BLOB PRIMARY KEY,
    run_attempt_id        BLOB NOT NULL UNIQUE,
    registry_status       TEXT NOT NULL DEFAULT 'reserved' CHECK (registry_status IN (
                              'reserved',
                              'spawned',
                              'running',
                              'exited',
                              'unreachable',
                              'not_started'
                          )),
    host_endpoint         TEXT,
    host_token            TEXT,
    host_instance_id      TEXT,
    host_pid              INTEGER,
    last_host_event_sequence INTEGER NOT NULL DEFAULT 0,
    pid                   INTEGER,
    process_group_id      INTEGER,
    process_started_at    TEXT,
    executable            TEXT,
    exit_code             INTEGER,
    observed_exited_at    TEXT,
    created_at            TEXT NOT NULL DEFAULT (datetime('now', 'subsec')),
    updated_at            TEXT NOT NULL DEFAULT (datetime('now', 'subsec')),
    host_protocol_version INTEGER,
    host_start_identity TEXT,
    launch_requested INTEGER NOT NULL DEFAULT 0 CHECK (launch_requested IN (0, 1)),
    starting_write_attempts INTEGER NOT NULL DEFAULT 0 CHECK (starting_write_attempts >= 0),
    starting_failure_pending INTEGER NOT NULL DEFAULT 0 CHECK (starting_failure_pending IN (0, 1)),
    workspace_diff_pending INTEGER NOT NULL DEFAULT 0 CHECK (workspace_diff_pending IN (0, 1)),
    FOREIGN KEY (run_attempt_id) REFERENCES agent_run_attempts(id) ON DELETE CASCADE,
    CHECK (pid IS NULL OR pid > 0),
    CHECK (host_pid IS NULL OR host_pid > 0),
    CHECK ((host_endpoint IS NULL) = (host_token IS NULL)),
    CHECK (last_host_event_sequence >= 0),
    CHECK (process_group_id IS NULL OR process_group_id > 0),
    CHECK (
        (registry_status = 'reserved'
            AND pid IS NULL
            AND process_started_at IS NULL
            AND observed_exited_at IS NULL
            AND exit_code IS NULL)
        OR
        (registry_status IN ('spawned', 'running', 'unreachable')
            AND pid IS NOT NULL
            AND process_started_at IS NOT NULL
            AND observed_exited_at IS NULL
            AND exit_code IS NULL)
        OR
        (registry_status = 'not_started'
            AND launch_requested = 0
            AND host_endpoint IS NULL AND host_token IS NULL
            AND host_instance_id IS NULL AND host_pid IS NULL
            AND host_protocol_version IS NULL AND host_start_identity IS NULL
            AND pid IS NULL AND process_group_id IS NULL
            AND process_started_at IS NULL AND observed_exited_at IS NULL
            AND exit_code IS NULL AND last_host_event_sequence = 0
            AND executable IS NULL)
        OR
        (registry_status = 'exited'
            AND pid IS NOT NULL
            AND process_started_at IS NOT NULL
            AND observed_exited_at IS NOT NULL)
    )
);

INSERT INTO agent_process_registry_next (
    rowid, id, run_attempt_id, registry_status,
    host_endpoint, host_token, host_instance_id, host_pid,
    last_host_event_sequence, pid, process_group_id, process_started_at,
    executable, exit_code, observed_exited_at, created_at,
    updated_at, host_protocol_version, host_start_identity, launch_requested,
    starting_write_attempts, starting_failure_pending, workspace_diff_pending
) SELECT
    rowid, id, run_attempt_id, registry_status,
    host_endpoint, host_token, host_instance_id, host_pid,
    last_host_event_sequence, pid, process_group_id, process_started_at,
    executable, exit_code, observed_exited_at, created_at,
    updated_at, host_protocol_version, host_start_identity, launch_requested,
    starting_write_attempts, starting_failure_pending, workspace_diff_pending
FROM agent_process_registry;
DROP TABLE agent_process_registry;
ALTER TABLE agent_process_registry_next RENAME TO agent_process_registry;

CREATE UNIQUE INDEX idx_agent_process_registry_process_identity
    ON agent_process_registry(pid, process_started_at)
    WHERE pid IS NOT NULL AND process_started_at IS NOT NULL;
CREATE INDEX idx_agent_process_registry_status
    ON agent_process_registry(registry_status);

CREATE INDEX idx_agent_process_registry_prelaunch_recovery
    ON agent_process_registry(run_attempt_id)
    WHERE launch_requested = 1 AND registry_status = 'reserved' AND host_endpoint IS NULL;

-- Canonical terminal projection and reservation release commit or roll back
-- together. A concurrent host reservation wins first or remains fenced by the
-- terminal projection; NULL provider PID alone is never sufficient evidence.
CREATE TRIGGER release_unstarted_agent_reservation
AFTER UPDATE OF status ON agent_run_attempts
WHEN OLD.status NOT IN ('succeeded','failed','cancelled','crashed','audit_failed')
 AND NEW.status IN ('failed','cancelled','crashed','audit_failed')
BEGIN
    UPDATE agent_process_registry
    SET registry_status='not_started', launch_requested=0,
        updated_at=NEW.updated_at
    WHERE run_attempt_id=NEW.id AND registry_status='reserved'
      AND host_endpoint IS NULL AND host_token IS NULL
      AND host_instance_id IS NULL AND host_pid IS NULL
      AND host_protocol_version IS NULL AND host_start_identity IS NULL
      AND pid IS NULL AND process_group_id IS NULL
      AND process_started_at IS NULL AND observed_exited_at IS NULL
      AND exit_code IS NULL AND last_host_event_sequence=0
      AND executable IS NULL
      AND NOT EXISTS(SELECT 1 FROM native_audit_streams n WHERE n.run_attempt_id=NEW.id);
END;

CREATE INDEX idx_agent_process_registry_workspace_diff_pending
    ON agent_process_registry(run_attempt_id) WHERE workspace_diff_pending = 1;

CREATE TRIGGER workspace_diff_stats_on_process_start
AFTER UPDATE OF process_started_at ON agent_process_registry
WHEN OLD.process_started_at IS NULL AND NEW.process_started_at IS NOT NULL
  AND EXISTS (
      SELECT 1 FROM agent_run_attempts a
      JOIN agent_runs r ON r.id = a.agent_run_id
      JOIN workspaces w ON w.id = r.workspace_id
      WHERE a.id = NEW.run_attempt_id AND w.usage = 'interactive'
  )
BEGIN
    UPDATE agent_process_registry SET workspace_diff_pending = 1
    WHERE run_attempt_id = NEW.run_attempt_id;
END;
