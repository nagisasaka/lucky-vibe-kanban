SELECT i.project_id, i.id AS issue_id, i.simple_id, i.status_id,
       COALESCE(s.kind, 'custom') AS status, i.archived, i.title
FROM local_issues i
JOIN local_project_statuses s ON s.id = i.status_id AND s.project_id = i.project_id
