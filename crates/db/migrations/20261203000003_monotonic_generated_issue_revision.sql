-- Keep the Issue revision advancing through generated lifecycle changes.
-- completed_at still records when the transition happened.
DROP TRIGGER generated_issue_status_apply;

CREATE TRIGGER generated_issue_status_apply AFTER UPDATE OF projected_status ON generated_issue_status
WHEN NEW.projected_status IS NOT NULL AND OLD.projected_status IS NOT NEW.projected_status
BEGIN
 UPDATE local_issues SET
  status_id=(SELECT s.id FROM local_project_statuses s
             WHERE s.project_id=local_issues.project_id AND s.kind=replace(NEW.projected_status,' ','_')),
  completed_at=CASE WHEN NEW.projected_status='done' THEN datetime('now','subsec') ELSE NULL END,
  updated_at=(SELECT next_updated_at FROM local_issue_next_revision WHERE id=local_issues.id)
 WHERE id=(SELECT issue_id FROM generated_issue_workspaces WHERE workspace_id=NEW.workspace_id)
   AND status_id IN (SELECT id FROM local_project_statuses WHERE project_id=local_issues.project_id
                     AND kind IN ('ready','in_progress','in_review','done'));
END;
