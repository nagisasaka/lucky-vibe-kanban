-- A link and every historical integration must agree on a single Project.
-- Correlate by Workspace so a single lookup can seek both source indexes.
WITH workspace_candidates AS (
    SELECT w.*, l.issue_id, COALESCE(l.project_id, (
        SELECT r.project_id FROM integration_runs r WHERE r.workspace_id=w.id LIMIT 1
    )) AS project_id
    FROM workspaces w
    LEFT JOIN local_workspace_links l ON l.workspace_id=w.id
    WHERE l.workspace_id IS NULL OR EXISTS (
        SELECT 1 FROM local_issues i WHERE i.id=l.issue_id AND i.project_id=l.project_id
    )
), membership AS (
    SELECT * FROM workspace_candidates w WHERE NOT EXISTS (
        SELECT 1 FROM integration_runs r WHERE r.workspace_id=w.id AND r.project_id<>w.project_id
    )
)
