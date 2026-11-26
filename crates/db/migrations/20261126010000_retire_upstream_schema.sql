-- Remove retired Arena orchestration with normal FK actions; agent_runs and
-- agent_events are not children of orchestration_runs and remain untouched.
DELETE FROM orchestration_runs WHERE product_kind = 'arena';

-- SQLx wraps migrations in a transaction. Disable FK actions only while
-- rebuilding tables; every retained row is copied and constraints restored.
COMMIT;
PRAGMA foreign_keys = OFF;
BEGIN TRANSACTION;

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

CREATE TABLE workflow_runs_new (
    id BLOB PRIMARY KEY,
    workflow_id BLOB NOT NULL REFERENCES workflows(id) ON DELETE RESTRICT,
    issue_id BLOB REFERENCES local_issues(id) ON DELETE CASCADE,
    repository_id BLOB REFERENCES repos(id) ON DELETE RESTRICT,
    workspace_id BLOB REFERENCES workspaces(id) ON DELETE SET NULL,
    trigger_source TEXT NOT NULL DEFAULT 'manual',
    input_text TEXT NOT NULL,
    output_text TEXT,
    status TEXT NOT NULL DEFAULT 'pending' CHECK (status IN (
        'pending', 'running', 'awaiting_human',  'cancelling',
        'succeeded', 'failed', 'canceled'
    )),
    started_at TEXT,
    finished_at TEXT,
    error_text TEXT,
    created_at TEXT NOT NULL DEFAULT (datetime('now', 'subsec')),
    updated_at TEXT NOT NULL DEFAULT (datetime('now', 'subsec')),
    attempt_id BLOB REFERENCES workflow_attempts(id) ON DELETE SET NULL,
    orchestration_run_id BLOB REFERENCES orchestration_runs(id) ON DELETE SET NULL,
    graph_snapshot TEXT,
    CHECK ((issue_id IS NOT NULL AND repository_id IS NULL) OR
           (issue_id IS NULL AND repository_id IS NOT NULL AND attempt_id IS NULL))
);
INSERT INTO workflow_runs_new (id, workflow_id, issue_id, repository_id, workspace_id, trigger_source, input_text, output_text, status, started_at, finished_at, error_text, created_at, updated_at, attempt_id, orchestration_run_id, graph_snapshot)
SELECT id, workflow_id, issue_id, repository_id, workspace_id, trigger_source, input_text, output_text, CASE WHEN status = 'awaiting_arena' THEN 'failed' ELSE status END, started_at, finished_at, error_text, created_at, updated_at, attempt_id, orchestration_run_id, graph_snapshot FROM workflow_runs;
DROP TABLE workflow_runs;
ALTER TABLE workflow_runs_new RENAME TO workflow_runs;
CREATE INDEX idx_workflow_runs_attempt_id ON workflow_runs(attempt_id);
CREATE INDEX idx_workflow_runs_issue_id ON workflow_runs(issue_id);
CREATE UNIQUE INDEX idx_workflow_runs_orchestration_run_id
    ON workflow_runs(orchestration_run_id) WHERE orchestration_run_id IS NOT NULL;
CREATE INDEX idx_workflow_runs_repository_id ON workflow_runs(repository_id);
CREATE INDEX idx_workflow_runs_status ON workflow_runs(status);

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

CREATE TABLE workflow_attempts_new (
    id             BLOB PRIMARY KEY,
    project_id     BLOB NOT NULL,
    issue_id       BLOB NOT NULL,
    workflow_id    BLOB NOT NULL,
    latest_run_id  BLOB,
    workspace_id   BLOB,
    name           TEXT NOT NULL,
    status         TEXT NOT NULL DEFAULT 'draft'
                   CHECK (status IN (
                       'draft',
                       'ready',
                       'running',
                       'awaiting_human',

                       'cancelling',
                       'succeeded',
                       'failed',
                       'canceled'
                   )),
    created_at     TEXT NOT NULL DEFAULT (datetime('now', 'subsec')),
    updated_at     TEXT NOT NULL DEFAULT (datetime('now', 'subsec')),
    FOREIGN KEY (project_id)    REFERENCES projects(id)       ON DELETE CASCADE,
    FOREIGN KEY (issue_id)      REFERENCES local_issues(id)   ON DELETE CASCADE,
    FOREIGN KEY (workflow_id)   REFERENCES workflows(id)      ON DELETE RESTRICT,
    FOREIGN KEY (latest_run_id) REFERENCES workflow_runs(id)  ON DELETE SET NULL,
    FOREIGN KEY (workspace_id)  REFERENCES workspaces(id)     ON DELETE SET NULL,
    UNIQUE (workflow_id)
);
INSERT INTO workflow_attempts_new (id, project_id, issue_id, workflow_id, latest_run_id, workspace_id, name, status, created_at, updated_at) SELECT id, project_id, issue_id, workflow_id, latest_run_id, workspace_id, name, CASE WHEN status='awaiting_arena' THEN 'failed' ELSE status END, created_at, updated_at FROM workflow_attempts;
DROP TABLE workflow_attempts;
ALTER TABLE workflow_attempts_new RENAME TO workflow_attempts;
CREATE INDEX idx_workflow_attempts_issue_id ON workflow_attempts(issue_id);
CREATE INDEX idx_workflow_attempts_latest_run_id ON workflow_attempts(latest_run_id);
CREATE INDEX idx_workflow_attempts_project_issue
    ON workflow_attempts(project_id, issue_id);
CREATE INDEX idx_workflow_attempts_workflow_id ON workflow_attempts(workflow_id);

CREATE TABLE orchestration_runs_new (
    id                    BLOB PRIMARY KEY,
    request_id            BLOB NOT NULL UNIQUE,
    idempotency_key       TEXT NOT NULL UNIQUE CHECK (length(trim(idempotency_key)) > 0),
    correlation_id        BLOB NOT NULL,
    source_definition_id  BLOB NOT NULL,
    source_definition_version TEXT NOT NULL,
    plan_schema_version   INTEGER NOT NULL CHECK (plan_schema_version > 0),
    plan_snapshot         TEXT NOT NULL,
    status                TEXT NOT NULL DEFAULT 'pending' CHECK (status IN (
                              'pending',
                              'running',
                              'waiting_for_input',
                              'waiting_for_approval',
                              'cancelling',
                              'succeeded',
                              'failed',
                              'cancelled'
                          )),
    projection_status     TEXT NOT NULL DEFAULT 'current' CHECK (projection_status IN (
                              'current',
                              'projection_degraded',
                              'rebuilding'
                          )),
    created_at            TEXT NOT NULL DEFAULT (datetime('now', 'subsec')),
    updated_at            TEXT NOT NULL DEFAULT (datetime('now', 'subsec'))
, product_kind TEXT NOT NULL
    DEFAULT 'workflow' CHECK(product_kind IN ('workflow','integration')));
INSERT INTO orchestration_runs_new (id, request_id, idempotency_key, correlation_id, source_definition_id, source_definition_version, plan_schema_version, plan_snapshot, status, projection_status, created_at, updated_at, product_kind)
SELECT id, request_id, idempotency_key, correlation_id, source_definition_id, source_definition_version, plan_schema_version, plan_snapshot, status, projection_status, created_at, updated_at, product_kind FROM orchestration_runs;
DROP TABLE orchestration_runs;
ALTER TABLE orchestration_runs_new RENAME TO orchestration_runs;
CREATE INDEX idx_orchestration_runs_source_definition ON orchestration_runs(product_kind,source_definition_id);
CREATE INDEX idx_orchestration_runs_status ON orchestration_runs(status);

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
-- Fail and roll back the rebuild if any retained reference is invalid.
CREATE TEMP TABLE retirement_fk_guard (violations INTEGER CHECK (violations = 0));
INSERT INTO retirement_fk_guard SELECT count(*) FROM pragma_foreign_key_check;
DROP TABLE retirement_fk_guard;
COMMIT;
PRAGMA foreign_keys = ON;
-- Match the repository's rebuild migration contract for SQLx callers.
BEGIN TRANSACTION;
