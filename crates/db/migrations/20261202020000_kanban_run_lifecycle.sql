ALTER TABLE local_issues ADD COLUMN agent_status_return_id BLOB
    REFERENCES local_project_statuses(id) ON DELETE SET NULL;
ALTER TABLE local_issues ADD COLUMN agent_status_manual_changed_at TEXT;

DROP TRIGGER local_issue_status_owner_reset;
CREATE TRIGGER local_issue_status_owner_reset
AFTER UPDATE OF status_id ON local_issues
WHEN OLD.status_id IS NOT NEW.status_id
BEGIN
    UPDATE local_issues SET agent_status_owner = NULL, agent_status_return_id = NULL
    WHERE id = NEW.id;
END;
