WITH owners AS (
    SELECT workspace_id, project_id FROM local_workspace_links
    UNION SELECT workspace_id, project_id FROM integration_runs
), visible AS (
    SELECT w.*, o.project_id, l.issue_id
    FROM workspaces w
    LEFT JOIN owners o ON o.workspace_id=w.id
    LEFT JOIN local_workspace_links l ON l.workspace_id=w.id
    WHERE (o.project_id IS NULL OR lower(hex(o.project_id)) IN (SELECT value FROM json_each(?1)))
      AND NOT EXISTS (SELECT 1 FROM owners other WHERE other.workspace_id=w.id AND other.project_id<>o.project_id)
      AND (l.workspace_id IS NULL OR EXISTS (
          SELECT 1 FROM local_issues i WHERE i.id=l.issue_id AND i.project_id=l.project_id
      ))
)
, first_runs AS (
    SELECT r.workspace_id, r.session_id, MIN((
        SELECT e.rowid FROM agent_events e WHERE e.agent_run_id=r.id
          AND json_extract(e.event_envelope,'$.payload.type')='lifecycle_changed'
          AND json_extract(e.event_envelope,'$.payload.data.status') IN
              ('starting','succeeded','failed','cancelled','crashed','audit_failed')
        ORDER BY e.run_attempt_number,e.sequence LIMIT 1
    )) AS first_run
    FROM agent_runs r JOIN visible w ON w.id=r.workspace_id
    GROUP BY r.workspace_id,r.session_id
), numbered_sessions AS (
    SELECT session_id, row_number() OVER (PARTITION BY workspace_id ORDER BY first_run) AS session_number
    FROM first_runs WHERE first_run IS NOT NULL
)
