-- Same ownership rules as visible_workspaces.sql, before viewer filtering.
-- Filter both sources here so even a materialized UNION stays local.
WITH owners AS (
    SELECT project_id FROM local_workspace_links WHERE workspace_id=?1
    UNION SELECT project_id FROM integration_runs WHERE workspace_id=?1
)
SELECT (SELECT project_id FROM owners), l.issue_id
FROM workspaces w
LEFT JOIN local_workspace_links l ON l.workspace_id=w.id
WHERE w.id=?1
  AND (SELECT count(*) FROM owners) <= 1
  AND (l.workspace_id IS NULL OR EXISTS (
      SELECT 1 FROM local_issues i WHERE i.id=l.issue_id AND i.project_id=l.project_id
  ))
