-- Formal collection identifies development commits only.
ALTER TABLE workspace_collections DROP COLUMN tree;
ALTER TABLE agent_run_attempts ADD COLUMN sync_error TEXT;
ALTER TABLE agent_run_attempts ADD COLUMN collecting INTEGER NOT NULL DEFAULT 0;
UPDATE workspace_assignments SET revoked=1, pending=NULL
WHERE workspace_id IN (SELECT id FROM workspaces WHERE archived=1);
