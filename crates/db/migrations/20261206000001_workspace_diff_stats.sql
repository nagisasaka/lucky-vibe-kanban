CREATE TABLE workspace_diff_stats (
    workspace_id BLOB PRIMARY KEY NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    files_changed INTEGER,
    lines_added INTEGER,
    lines_removed INTEGER
);

ALTER TABLE agent_process_registry
    ADD COLUMN workspace_diff_pending INTEGER NOT NULL DEFAULT 0 CHECK (workspace_diff_pending IN (0, 1));

CREATE INDEX idx_agent_process_registry_workspace_diff_pending
    ON agent_process_registry(run_attempt_id) WHERE workspace_diff_pending = 1;

-- Adopt started executions unless both process exit and attempt completion were recorded.
UPDATE agent_process_registry
SET workspace_diff_pending = 1
WHERE process_started_at IS NOT NULL
  AND (
      registry_status IN ('spawned', 'running', 'unreachable')
      OR run_attempt_id IN (
          SELECT id FROM agent_run_attempts
          WHERE status IN ('pending', 'starting', 'running', 'awaiting_input', 'awaiting_approval', 'cancelling')
      )
  )
  AND run_attempt_id IN (
      SELECT a.id FROM agent_run_attempts a
      JOIN agent_runs r ON r.id = a.agent_run_id
      JOIN workspaces w ON w.id = r.workspace_id
      WHERE w.usage = 'interactive'
  );

-- A replayed Started must never re-arm a final sample that has already been saved.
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
