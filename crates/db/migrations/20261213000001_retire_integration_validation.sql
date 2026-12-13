-- Retire the validation script exception. Existing processes and logs remain readable.
DROP TRIGGER integration_script_admission;
CREATE TRIGGER integration_script_admission BEFORE INSERT ON execution_processes
WHEN EXISTS(SELECT 1 FROM integration_reservations r JOIN sessions s ON r.resource_key=lower(hex(s.workspace_id))
 WHERE r.resource_kind='workspace' AND s.id=NEW.session_id)
BEGIN SELECT RAISE(ABORT,'Workspace reserved by formal Integration'); END;
