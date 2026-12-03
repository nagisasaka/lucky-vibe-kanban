-- Notification admission happens in the worker after the source commits.
DROP TRIGGER web_push_question;
DROP TRIGGER web_push_async_questions;
DROP TRIGGER web_push_started;
DROP TRIGGER web_push_terminal;

-- Date range reads use the same timestamp conversion for SQLx's RFC 3339
-- timestamps and SQLite's datetime defaults.
CREATE INDEX idx_agent_events_created_epoch ON agent_events(unixepoch(created_at,'subsec'));
CREATE INDEX idx_agent_process_registry_started_epoch ON agent_process_registry(unixepoch(process_started_at,'subsec'))
    WHERE process_started_at IS NOT NULL;
CREATE INDEX idx_agent_run_attempts_finished_epoch ON agent_run_attempts(unixepoch(finished_at,'subsec'))
    WHERE finished_at IS NOT NULL;

-- SQLite's clock is stable within a statement (including its triggers) but
-- several commits can share one millisecond. A boundary records the source IDs
-- it already saw in that tick so events on the next commit remain eligible.
-- The view reads only authoritative runtime tables.
CREATE VIEW agent_runtime_current_tick_sources AS
SELECT r.workspace_id,'event:' || hex(e.event_id) AS source_id
FROM agent_events e JOIN agent_runs r ON r.id=e.agent_run_id
WHERE unixepoch(e.created_at,'subsec')=unixepoch('subsec')
UNION ALL
SELECT r.workspace_id,'started:' || hex(p.run_attempt_id)
FROM agent_process_registry p JOIN agent_run_attempts a ON a.id=p.run_attempt_id
JOIN agent_runs r ON r.id=a.agent_run_id
WHERE p.process_started_at IS NOT NULL AND unixepoch(p.process_started_at,'subsec')=unixepoch('subsec')
UNION ALL
SELECT r.workspace_id,'terminal:' || hex(a.id)
FROM agent_run_attempts a JOIN agent_runs r ON r.id=a.agent_run_id
WHERE a.finished_at IS NOT NULL AND unixepoch(a.finished_at,'subsec')=unixepoch('subsec');

CREATE TABLE web_push_projection (
    singleton INTEGER PRIMARY KEY CHECK(singleton=1),
    boundary TEXT NOT NULL
);
INSERT INTO web_push_projection
SELECT 1,json_array(unixepoch('subsec'),json_group_array(source_id))
FROM agent_runtime_current_tick_sources;

-- A link saves its starting point on the link itself. It has no dependency
-- on any Web Push table or on the success of any notification registration.
ALTER TABLE local_workspace_links ADD COLUMN runtime_link_boundary TEXT NOT NULL DEFAULT '[0,[]]';
-- Preserve the existing link lifecycle for updates to its logical columns.
-- Internal updates to the observation boundary must not consume the
-- generated-archive eligibility or count as a second link change.
DROP TRIGGER IF EXISTS issue_archive_link_update;
CREATE TRIGGER issue_archive_link_update
AFTER UPDATE OF workspace_id,project_id,issue_id,created_at,updated_at ON local_workspace_links
BEGIN
    UPDATE local_issues SET archive_link_revision=archive_link_revision+1 WHERE id=OLD.issue_id;
    UPDATE local_issues SET archive_link_revision=archive_link_revision+1 WHERE id=NEW.issue_id AND id!=OLD.issue_id;
END;
DROP TRIGGER IF EXISTS generated_archive_link_update;
CREATE TRIGGER generated_archive_link_update
AFTER UPDATE OF workspace_id,project_id,issue_id,created_at,updated_at ON local_workspace_links
BEGIN
    UPDATE generated_issue_workspaces
    SET eligibility_revision=eligibility_revision+1,
        attempt_result=CASE WHEN workspace_id=OLD.workspace_id OR workspace_id=NEW.workspace_id
            THEN COALESCE(attempt_result,'generated link changed') ELSE attempt_result END
    WHERE workspace_id=OLD.workspace_id OR workspace_id=NEW.workspace_id
        OR issue_id=OLD.issue_id OR issue_id=NEW.issue_id;
END;
CREATE TRIGGER runtime_boundary_on_workspace_link AFTER INSERT ON local_workspace_links
BEGIN
    UPDATE local_workspace_links SET runtime_link_boundary=(
        SELECT json_array(unixepoch('subsec'),json_group_array(source_id))
        FROM agent_runtime_current_tick_sources WHERE workspace_id=NEW.workspace_id
    ) WHERE workspace_id=NEW.workspace_id;
END;
CREATE TRIGGER runtime_boundary_on_workspace_relink AFTER UPDATE OF project_id,issue_id ON local_workspace_links
WHEN NEW.project_id<>OLD.project_id OR NEW.issue_id<>OLD.issue_id
BEGIN
    UPDATE local_workspace_links SET runtime_link_boundary=(
        SELECT json_array(unixepoch('subsec'),json_group_array(source_id))
        FROM agent_runtime_current_tick_sources WHERE workspace_id=NEW.workspace_id
    ) WHERE workspace_id=NEW.workspace_id;
END;

-- A renewal keeps the original registration boundary and unaffected options.
ALTER TABLE web_push_subscriptions ADD COLUMN registration_boundary TEXT NOT NULL DEFAULT '[0,[]]';
ALTER TABLE web_push_subscriptions ADD COLUMN event_opt_in TEXT NOT NULL DEFAULT '{}';

CREATE VIEW web_push_current_project_boundaries AS
SELECT l.project_id, json_array(unixepoch('subsec'),json_group_array(t.source_id)) AS boundary
FROM agent_runtime_current_tick_sources t JOIN local_workspace_links l ON l.workspace_id=t.workspace_id
GROUP BY l.project_id;

CREATE TRIGGER web_push_subscription_registered AFTER INSERT ON web_push_subscriptions
BEGIN
    UPDATE web_push_subscriptions SET registration_boundary=coalesce((
        SELECT boundary FROM web_push_current_project_boundaries WHERE project_id=NEW.project_id
    ),json_array(unixepoch('subsec'),json_array()))
    WHERE id=NEW.id;
END;

CREATE TRIGGER web_push_subscription_opt_in AFTER UPDATE OF event_mask ON web_push_subscriptions
WHEN NEW.event_mask & ~OLD.event_mask != 0
BEGIN
    UPDATE web_push_subscriptions
    SET event_opt_in=json_patch(OLD.event_opt_in, (
        SELECT json_group_object(bit,json(coalesce((
            SELECT boundary FROM web_push_current_project_boundaries WHERE project_id=NEW.project_id
        ),json_array(unixepoch('subsec'),json_array()))))
        FROM (SELECT 1 AS bit UNION ALL SELECT 2 UNION ALL SELECT 4 UNION ALL SELECT 8
              UNION ALL SELECT 16 UNION ALL SELECT 32 UNION ALL SELECT 64)
        WHERE bit & NEW.event_mask & ~OLD.event_mask != 0
    ))
    WHERE id=NEW.id;
END;
