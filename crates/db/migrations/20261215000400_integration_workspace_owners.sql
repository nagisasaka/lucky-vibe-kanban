-- Membership checks must not walk unrelated integration history.
CREATE INDEX idx_integration_runs_workspace_project
ON integration_runs(workspace_id, project_id)
WHERE workspace_id IS NOT NULL;
