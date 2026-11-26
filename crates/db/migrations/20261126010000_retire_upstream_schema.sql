-- Remove retired Arena orchestration with normal FK actions; agent_runs and
-- agent_events are not children of orchestration_runs and remain untouched.
DELETE FROM orchestration_runs WHERE product_kind = 'arena';

-- Retired embedded preview, upstream Task, cloud migration bookkeeping and
-- database log storage have no current writers. Current Issue attachments,
-- access sessions, file logs and agent_events remain authoritative.
DROP TABLE access_preview_grants;
DROP TABLE access_preview_sessions;
DROP TABLE migration_state;
DROP INDEX idx_projects_remote_project_id;
ALTER TABLE projects DROP COLUMN remote_project_id;
DROP TABLE task_attachments;
DROP TABLE tasks;
DROP TABLE execution_process_logs;

DROP INDEX idx_workspaces_task_id_created_at;
ALTER TABLE workspaces DROP COLUMN task_id;

-- Remove retired payloads before removing their deserialization variants.
DELETE FROM scratch WHERE scratch_type = 'PREVIEW_SETTINGS';

-- The retired arbitrary-workflow scheduler has no supported launch path.
DROP TABLE scheduled_tasks;

-- Arena belongs to the retired arbitrary graph entry, not the current presets.
DROP INDEX idx_workspaces_arena_group_id;
ALTER TABLE workspaces DROP COLUMN arena_group_id;
ALTER TABLE workspaces DROP COLUMN arena_status;
ALTER TABLE local_project_metadata DROP COLUMN arena_max_workspaces;
DROP TRIGGER generated_issue_status_agent;
DROP TRIGGER generated_issue_status_agent_insert;
DROP TRIGGER generated_issue_status_bind;
DROP TRIGGER generated_issue_status_integration;
DROP TRIGGER generated_issue_status_integration_insert;
DROP TRIGGER generated_issue_status_node;
DROP TRIGGER generated_issue_status_node_insert;
DROP TRIGGER generated_issue_status_owner;
DROP TRIGGER generated_issue_status_register;
DROP TRIGGER generated_issue_status_workflow;
DROP TRIGGER generated_issue_status_workflow_insert;
DROP VIEW generated_issue_status_projection;

-- SQLite runs cascading actions on DROP TABLE even with deferred FK checks.
-- Preserve the referenced tables and replace only their column-level checks.
DROP INDEX idx_workflow_runs_status;
ALTER TABLE workflow_runs ADD COLUMN status_new TEXT NOT NULL DEFAULT 'pending'
    CHECK (status_new IN (
        'pending', 'running', 'awaiting_human', 'cancelling',
        'succeeded', 'failed', 'canceled'
    ));
UPDATE workflow_runs SET status_new = CASE WHEN status = 'awaiting_arena' THEN 'failed' ELSE status END;
ALTER TABLE workflow_runs DROP COLUMN status;
ALTER TABLE workflow_runs RENAME COLUMN status_new TO status;
CREATE INDEX idx_workflow_runs_status ON workflow_runs(status);

-- This table has no incoming foreign key. Rebuild it to remove the
-- table-level Arena FK as well as the retired status.
CREATE TABLE node_executions_new (
    id             BLOB PRIMARY KEY,
    run_id         BLOB NOT NULL,
    node_id        TEXT NOT NULL,
    node_type      TEXT NOT NULL,
    iteration      INTEGER NOT NULL DEFAULT 0,
    status         TEXT NOT NULL DEFAULT 'pending'
                   CHECK (status IN (
                       'pending',
                       'running',
                       'awaiting_human',

                       'cancelling',
                       'succeeded',
                       'failed',
                       'cancelled',
                       'skipped'
                   )),
    input_text     TEXT,
    output_text    TEXT,
    session_id     BLOB,
    tokens_used    INTEGER,
    cost_estimate  REAL,
    started_at     TEXT,
    finished_at    TEXT,
    error_text     TEXT,
    created_at     TEXT NOT NULL DEFAULT (datetime('now', 'subsec')),
    updated_at     TEXT NOT NULL DEFAULT (datetime('now', 'subsec')), execution_process_id BLOB REFERENCES execution_processes(id) ON DELETE SET NULL, orchestration_node_execution_id BLOB
    REFERENCES orchestration_node_executions(id) ON DELETE SET NULL, agent_run_id BLOB
    REFERENCES agent_runs(id) ON DELETE SET NULL, source_snapshot TEXT, source_base TEXT,
    FOREIGN KEY (run_id)         REFERENCES workflow_runs(id) ON DELETE CASCADE,
    FOREIGN KEY (session_id)     REFERENCES sessions(id)      ON DELETE SET NULL,
    UNIQUE (run_id, node_id, iteration)
);
INSERT INTO node_executions_new (id, run_id, node_id, node_type, iteration, status, input_text, output_text, session_id, tokens_used, cost_estimate, started_at, finished_at, error_text, created_at, updated_at, execution_process_id, orchestration_node_execution_id, agent_run_id, source_snapshot, source_base)
SELECT id, run_id, node_id, node_type, iteration, CASE WHEN status = 'awaiting_arena' THEN 'failed' ELSE status END, input_text, output_text, session_id, tokens_used, cost_estimate, started_at, finished_at, error_text, created_at, updated_at, execution_process_id, orchestration_node_execution_id, agent_run_id, source_snapshot, source_base FROM node_executions;
DROP TABLE node_executions;
ALTER TABLE node_executions_new RENAME TO node_executions;
CREATE INDEX idx_node_executions_agent_run_id
    ON node_executions(agent_run_id);
CREATE INDEX idx_node_executions_execution_process_id
ON node_executions(execution_process_id);
CREATE UNIQUE INDEX idx_node_executions_orchestration_node_execution_id
    ON node_executions(orchestration_node_execution_id)
    WHERE orchestration_node_execution_id IS NOT NULL;
CREATE INDEX idx_node_executions_run_id ON node_executions(run_id);
CREATE INDEX idx_node_executions_status ON node_executions(status);

ALTER TABLE workflow_attempts ADD COLUMN status_new TEXT NOT NULL DEFAULT 'draft'
    CHECK (status_new IN (
        'draft', 'ready', 'running', 'awaiting_human', 'cancelling',
        'succeeded', 'failed', 'canceled'
    ));
UPDATE workflow_attempts SET status_new = CASE WHEN status = 'awaiting_arena' THEN 'failed' ELSE status END;
ALTER TABLE workflow_attempts DROP COLUMN status;
ALTER TABLE workflow_attempts RENAME COLUMN status_new TO status;

DROP INDEX idx_orchestration_runs_source_definition;
ALTER TABLE orchestration_runs ADD COLUMN product_kind_new TEXT NOT NULL DEFAULT 'workflow'
    CHECK (product_kind_new IN ('workflow', 'integration'));
UPDATE orchestration_runs SET product_kind_new = product_kind;
ALTER TABLE orchestration_runs DROP COLUMN product_kind;
ALTER TABLE orchestration_runs RENAME COLUMN product_kind_new TO product_kind;
CREATE INDEX idx_orchestration_runs_source_definition ON orchestration_runs(product_kind,source_definition_id);

DROP TABLE arena_events;
DROP TABLE arena_groups;
CREATE VIEW generated_issue_status_projection AS
SELECT g.workspace_id, g.issue_id, g.project_id,
 CASE
  WHEN g.owner_kind='integration' THEN
   CASE WHEN json_extract(i.payload,'$.published')=1 THEN 'done'
        WHEN i.status IN ('blocked','failed','cancelled','recovery_required','succeeded') THEN 'in review'
        WHEN i.status='integrating'
         AND a.status IN ('awaiting_input','awaiting_approval','failed','cancelled','crashed','audit_failed') THEN 'in review'
        ELSE 'in progress' END
  WHEN g.owner_kind='openwiki_sync' AND a.id IS NOT NULL
       AND json_extract(w.execution_owner,'$.result.status')='succeeded' THEN 'done'
  WHEN json_extract(w.execution_owner,'$.result.status') IN ('failed','cancelled') THEN 'in review'
  WHEN g.owner_kind='openwiki_bootstrap' THEN
   CASE WHEN f.status='succeeded' THEN 'done'
        WHEN f.status IN ('awaiting_human','failed','canceled') THEN 'in review'
        WHEN EXISTS(SELECT 1 FROM node_executions n JOIN agent_runs child ON child.id=n.agent_run_id
                    WHERE n.run_id=f.id AND n.status IN ('running','awaiting_human')
                      AND child.workspace_id=w.id
                      AND child.status IN ('awaiting_input','awaiting_approval')) THEN 'in review'
        ELSE 'in progress' END
  WHEN a.status IN ('awaiting_input','awaiting_approval','failed','cancelled','crashed','audit_failed') THEN 'in review'
  ELSE 'in progress'
 END AS desired_status
FROM generated_issue_workspaces g
JOIN workspaces w ON w.id=g.workspace_id
JOIN local_workspace_links l ON l.workspace_id=w.id AND l.issue_id=g.issue_id AND l.project_id=g.project_id
JOIN local_issues issue ON issue.id=g.issue_id AND issue.project_id=g.project_id
JOIN local_project_statuses current_status ON current_status.id=issue.status_id
LEFT JOIN integration_runs i ON lower(hex(i.id))=replace(g.owner_run_id,'-','')
 AND i.workspace_id=w.id AND i.repository_id=g.repository_id AND i.project_id=g.project_id
 AND replace(json_extract(i.payload,'$.card_id'),'-','')=lower(hex(g.issue_id))
LEFT JOIN workflow_runs f ON lower(hex(f.id))=replace(g.owner_run_id,'-','')
 AND f.workspace_id=w.id AND f.repository_id=g.repository_id AND f.trigger_source='openwiki_bootstrap'
LEFT JOIN agent_runs a ON a.workspace_id=w.id AND
 ((g.owner_kind='openwiki_sync' AND lower(hex(a.id))=replace(g.owner_run_id,'-',''))
  OR (g.owner_kind='integration' AND a.id=i.agent_run_id))
WHERE g.owner_kind=json_extract(w.execution_owner,'$.kind')
 AND replace(json_extract(w.execution_owner,'$.repository_id'),'-','')=lower(hex(g.repository_id))
 AND json_extract(w.execution_owner,'$.run_id') IS g.owner_run_id
 AND g.owner_kind IN ('integration','openwiki_bootstrap','openwiki_sync')
 AND (g.owner_kind!='integration' OR i.id IS NOT NULL)
 -- An explicit whole-Issue cancellation belongs to the operator.
 AND lower(current_status.name) NOT IN ('cancelled','canceled');

CREATE TRIGGER generated_issue_status_agent AFTER UPDATE OF status ON agent_runs
BEGIN
 UPDATE generated_issue_status SET projected_status=(SELECT desired_status FROM generated_issue_status_projection p WHERE p.workspace_id=generated_issue_status.workspace_id)
 WHERE workspace_id=NEW.workspace_id AND projected_status IS NOT 'done'
 AND EXISTS(SELECT 1 FROM generated_issue_status_projection p JOIN local_project_statuses s
            ON s.project_id=p.project_id AND s.hidden=0 AND lower(s.name)=p.desired_status
            WHERE p.workspace_id=generated_issue_status.workspace_id AND p.desired_status IS NOT generated_issue_status.projected_status);
END;
CREATE TRIGGER generated_issue_status_agent_insert AFTER INSERT ON agent_runs
BEGIN
 UPDATE generated_issue_status SET projected_status=(SELECT desired_status FROM generated_issue_status_projection p WHERE p.workspace_id=generated_issue_status.workspace_id)
 WHERE workspace_id=NEW.workspace_id AND projected_status IS NOT 'done'
 AND EXISTS(SELECT 1 FROM generated_issue_status_projection p JOIN local_project_statuses s
            ON s.project_id=p.project_id AND s.hidden=0 AND lower(s.name)=p.desired_status
            WHERE p.workspace_id=generated_issue_status.workspace_id AND p.desired_status IS NOT generated_issue_status.projected_status);
END;
CREATE TRIGGER generated_issue_status_bind AFTER UPDATE OF owner_run_id ON generated_issue_workspaces
BEGIN
 UPDATE generated_issue_status SET projected_status=(SELECT desired_status FROM generated_issue_status_projection p WHERE p.workspace_id=generated_issue_status.workspace_id)
 WHERE workspace_id=NEW.workspace_id AND projected_status IS NOT 'done'
 AND EXISTS(SELECT 1 FROM generated_issue_status_projection p JOIN local_project_statuses s
            ON s.project_id=p.project_id AND s.hidden=0 AND lower(s.name)=p.desired_status
            WHERE p.workspace_id=generated_issue_status.workspace_id AND p.desired_status IS NOT generated_issue_status.projected_status);
END;
CREATE TRIGGER generated_issue_status_integration AFTER UPDATE OF status,payload,agent_run_id ON integration_runs
BEGIN
 UPDATE generated_issue_status SET projected_status=(SELECT desired_status FROM generated_issue_status_projection p WHERE p.workspace_id=generated_issue_status.workspace_id)
 WHERE workspace_id=NEW.workspace_id AND projected_status IS NOT 'done'
 AND EXISTS(SELECT 1 FROM generated_issue_status_projection p JOIN local_project_statuses s
            ON s.project_id=p.project_id AND s.hidden=0 AND lower(s.name)=p.desired_status
            WHERE p.workspace_id=generated_issue_status.workspace_id AND p.desired_status IS NOT generated_issue_status.projected_status);
END;
CREATE TRIGGER generated_issue_status_integration_insert AFTER INSERT ON integration_runs
BEGIN
 UPDATE generated_issue_status SET projected_status=(SELECT desired_status FROM generated_issue_status_projection p WHERE p.workspace_id=generated_issue_status.workspace_id)
 WHERE workspace_id=NEW.workspace_id AND projected_status IS NOT 'done'
 AND EXISTS(SELECT 1 FROM generated_issue_status_projection p JOIN local_project_statuses s
            ON s.project_id=p.project_id AND s.hidden=0 AND lower(s.name)=p.desired_status
            WHERE p.workspace_id=generated_issue_status.workspace_id AND p.desired_status IS NOT generated_issue_status.projected_status);
END;
CREATE TRIGGER generated_issue_status_node AFTER UPDATE OF status,agent_run_id ON node_executions
BEGIN
 UPDATE generated_issue_status SET projected_status=(SELECT desired_status FROM generated_issue_status_projection p WHERE p.workspace_id=generated_issue_status.workspace_id)
 WHERE workspace_id=(SELECT workspace_id FROM workflow_runs WHERE id=NEW.run_id) AND projected_status IS NOT 'done'
 AND EXISTS(SELECT 1 FROM generated_issue_status_projection p JOIN local_project_statuses s
            ON s.project_id=p.project_id AND s.hidden=0 AND lower(s.name)=p.desired_status
            WHERE p.workspace_id=generated_issue_status.workspace_id AND p.desired_status IS NOT generated_issue_status.projected_status);
END;
CREATE TRIGGER generated_issue_status_node_insert AFTER INSERT ON node_executions
BEGIN
 UPDATE generated_issue_status SET projected_status=(SELECT desired_status FROM generated_issue_status_projection p WHERE p.workspace_id=generated_issue_status.workspace_id)
 WHERE workspace_id=(SELECT workspace_id FROM workflow_runs WHERE id=NEW.run_id) AND projected_status IS NOT 'done'
 AND EXISTS(SELECT 1 FROM generated_issue_status_projection p JOIN local_project_statuses s
            ON s.project_id=p.project_id AND s.hidden=0 AND lower(s.name)=p.desired_status
            WHERE p.workspace_id=generated_issue_status.workspace_id AND p.desired_status IS NOT generated_issue_status.projected_status);
END;
CREATE TRIGGER generated_issue_status_owner AFTER UPDATE OF execution_owner ON workspaces
BEGIN
 UPDATE generated_issue_status SET projected_status=(SELECT desired_status FROM generated_issue_status_projection p WHERE p.workspace_id=generated_issue_status.workspace_id)
 WHERE workspace_id=NEW.id AND projected_status IS NOT 'done'
 AND EXISTS(SELECT 1 FROM generated_issue_status_projection p JOIN local_project_statuses s
            ON s.project_id=p.project_id AND s.hidden=0 AND lower(s.name)=p.desired_status
            WHERE p.workspace_id=generated_issue_status.workspace_id AND p.desired_status IS NOT generated_issue_status.projected_status);
END;
CREATE TRIGGER generated_issue_status_register AFTER INSERT ON generated_issue_workspaces
BEGIN
 INSERT INTO generated_issue_status(workspace_id) VALUES(NEW.workspace_id);
 UPDATE generated_issue_status SET projected_status=(SELECT desired_status FROM generated_issue_status_projection p WHERE p.workspace_id=generated_issue_status.workspace_id)
 WHERE workspace_id=NEW.workspace_id AND projected_status IS NOT 'done'
 AND EXISTS(SELECT 1 FROM generated_issue_status_projection p JOIN local_project_statuses s
            ON s.project_id=p.project_id AND s.hidden=0 AND lower(s.name)=p.desired_status
            WHERE p.workspace_id=generated_issue_status.workspace_id AND p.desired_status IS NOT generated_issue_status.projected_status);
END;
CREATE TRIGGER generated_issue_status_workflow AFTER UPDATE OF status ON workflow_runs
BEGIN
 UPDATE generated_issue_status SET projected_status=(SELECT desired_status FROM generated_issue_status_projection p WHERE p.workspace_id=generated_issue_status.workspace_id)
 WHERE workspace_id=NEW.workspace_id AND projected_status IS NOT 'done'
 AND EXISTS(SELECT 1 FROM generated_issue_status_projection p JOIN local_project_statuses s
            ON s.project_id=p.project_id AND s.hidden=0 AND lower(s.name)=p.desired_status
            WHERE p.workspace_id=generated_issue_status.workspace_id AND p.desired_status IS NOT generated_issue_status.projected_status);
END;
CREATE TRIGGER generated_issue_status_workflow_insert AFTER INSERT ON workflow_runs
BEGIN
 UPDATE generated_issue_status SET projected_status=(SELECT desired_status FROM generated_issue_status_projection p WHERE p.workspace_id=generated_issue_status.workspace_id)
 WHERE workspace_id=NEW.workspace_id AND projected_status IS NOT 'done'
 AND EXISTS(SELECT 1 FROM generated_issue_status_projection p JOIN local_project_statuses s
            ON s.project_id=p.project_id AND s.hidden=0 AND lower(s.name)=p.desired_status
            WHERE p.workspace_id=generated_issue_status.workspace_id AND p.desired_status IS NOT generated_issue_status.projected_status);
END;
-- Let SQLx commit the schema, data and application receipt together.
-- Abort before that commit if any retained reference is invalid.
CREATE TEMP TABLE retirement_fk_guard (violations INTEGER CHECK (violations = 0));
INSERT INTO retirement_fk_guard SELECT count(*) FROM pragma_foreign_key_check;
DROP TABLE retirement_fk_guard;
