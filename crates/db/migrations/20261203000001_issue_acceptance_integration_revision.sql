-- Selecting another version changes which requirements the Card represents,
-- even if the compatibility description happens to be identical.
DROP TRIGGER integration_issue_revision;
CREATE TRIGGER integration_issue_revision
AFTER UPDATE OF title, description, status_id, project_id, current_version_id ON local_issues
WHEN NEW.title IS NOT OLD.title OR NEW.description IS NOT OLD.description
     OR NEW.status_id IS NOT OLD.status_id OR NEW.project_id IS NOT OLD.project_id
     OR (OLD.current_version_id IS NOT NULL AND NEW.current_version_id IS NOT OLD.current_version_id)
BEGIN UPDATE local_issues SET integration_revision=integration_revision+1 WHERE id=NEW.id; END;

-- Keep the existing guard on Card writes. The initial NULL-to-version
-- assignment happens inside an INSERT and has no prior decision to protect.
CREATE TRIGGER integration_card_select_version
BEFORE UPDATE OF current_version_id ON local_issues
WHEN OLD.current_version_id IS NOT NULL AND NEW.current_version_id IS NOT OLD.current_version_id
     AND EXISTS (SELECT 1 FROM integration_reservations WHERE resource_kind = 'card'
                 AND resource_key = lower(hex(OLD.id)))
BEGIN SELECT RAISE(ABORT,'Card reserved by formal Integration'); END;

CREATE TRIGGER integration_card_update_criteria
BEFORE UPDATE OF acceptance_criteria ON issue_versions
WHEN OLD.acceptance_criteria IS NOT NEW.acceptance_criteria
     AND EXISTS (
         SELECT 1 FROM local_issues i JOIN integration_reservations r
            ON r.resource_kind = 'card' AND r.resource_key = lower(hex(i.id))
         WHERE i.id = OLD.issue_id AND i.current_version_id = OLD.id
     )
BEGIN SELECT RAISE(ABORT,'Card reserved by formal Integration'); END;

CREATE TRIGGER integration_issue_criteria_revision
AFTER UPDATE OF acceptance_criteria ON issue_versions
WHEN OLD.acceptance_criteria IS NOT NEW.acceptance_criteria
BEGIN
    UPDATE local_issues SET integration_revision = integration_revision + 1
    WHERE id = NEW.issue_id AND current_version_id = NEW.id;
END;
