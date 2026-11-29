ALTER TABLE local_project_statuses ADD COLUMN kind TEXT
    CHECK (kind IN ('todo','ready','in_progress','in_review','done','cancelled'));

CREATE UNIQUE INDEX idx_local_project_statuses_kind
    ON local_project_statuses(project_id,kind) WHERE kind IS NOT NULL;

-- The old schema generated random status IDs and kept no immutable seed marker.
-- These reviewed Project/status pairs are the only untyped rows with known provenance.
-- Use the same evidence when importing old Project packages, before remapping IDs.
CREATE VIEW confirmed_legacy_project_statuses AS
WITH adoption(status_id, kind, name) AS (VALUES
    (X'a5e9a3f79ea545e1a6a79ca39d0a5078', 'todo', 'TODO'),
    (X'a5c46ad088774a4092b16cf0da2ca939', 'ready', 'Ready'),
    (X'b0192391f9414a3cb40b6fa76b7c83e1', 'in_progress', 'In Progress'),
    (X'6815243ea734467f9d6c08ed3b16b943', 'in_review', 'In Review'),
    (X'07ebedbd015347458433616c5612835e', 'done', 'Done'),
    (X'e07a3c96db2f40e79c50e8f671524573', 'cancelled', 'Cancelled')
)
SELECT X'2e066b19db274b8a943eea097aa601c3' AS project_id, status_id, kind, name
FROM adoption;

UPDATE local_project_statuses AS s SET (kind,name) = (a.kind,a.name)
FROM confirmed_legacy_project_statuses a
WHERE s.project_id=a.project_id AND s.id=a.status_id;

WITH defaults(kind,name,color,sort_order,hidden) AS (VALUES
    ('todo','TODO','17 88% 40%',0,0),
    ('ready','Ready','210 80% 52%',100,0),
    ('in_progress','In Progress','38 92% 50%',200,0),
    ('in_review','In Review','265 70% 62%',300,0),
    ('done','Done','145 63% 42%',400,0),
    ('cancelled','Cancelled','0 0% 50%',500,1)
)
INSERT INTO local_project_statuses(id,project_id,kind,name,color,sort_order,hidden)
SELECT randomblob(16),p.id,d.kind,d.name,d.color,
       CASE WHEN d.kind='todo' THEN COALESCE((
           SELECT min(s.sort_order)-1 FROM local_project_statuses s
           WHERE s.project_id=p.id AND s.sort_order > -2147483648
       ),0) ELSE d.sort_order END,d.hidden
FROM projects p CROSS JOIN defaults d
WHERE NOT EXISTS (SELECT 1 FROM local_project_statuses s WHERE s.project_id=p.id AND s.kind=d.kind);

-- Preserve ambiguous/custom rows and their Issue links while keeping the six
-- reserved names unambiguous after upgrade.
WITH manual_names AS (
    SELECT id,trim(name,char(
        9,10,11,12,13,32,133,160,5760,8192,8193,8194,8195,8196,8197,8198,
        8199,8200,8201,8202,8232,8233,8239,8287,12288
    )) AS name
    FROM local_project_statuses WHERE kind IS NULL
)
UPDATE local_project_statuses AS s
SET name=m.name || ' (custom ' || lower(hex(s.id)) || ')'
FROM manual_names m
WHERE s.id=m.id AND lower(m.name) IN ('todo','ready','in progress','in review','done','cancelled');

-- An absent mode in the request meant inheritance. The mutable preset
-- cannot explain a historic Run. Recover accepted Codex REVIEW instructions
-- from canonical adapter evidence before falling back to the recorded intent
-- and explicit mode. Leave the remainder NULL (unknown).
ALTER TABLE agent_runs ADD COLUMN execution_mode TEXT
    CHECK (execution_mode IN ('code','review','plan','goal','plan_with_goal'));
WITH historical_modes AS (
    SELECT r.id, r.provider_id,
           CASE WHEN json_valid(r.request_envelope) THEN json_extract(r.request_envelope,'$.intent') END AS intent,
           (SELECT CASE WHEN json_valid(a.request_envelope)
                        THEN json_extract(a.request_envelope,'$.executor_config.execution_mode') END
            FROM agent_run_attempts a WHERE a.agent_run_id=r.id ORDER BY a.attempt_number LIMIT 1) AS mode
    FROM agent_runs r
), delivered_review AS (
    SELECT DISTINCT e.agent_run_id
    FROM agent_events e JOIN agent_runs r ON r.id=e.agent_run_id AND r.provider_id='codex'
    JOIN agent_run_attempts a ON a.id=e.run_attempt_id AND a.agent_run_id=r.id AND a.attempt_number=1
    WHERE json_extract(e.event_envelope,'$.payload.type')='provider_extension'
      AND json_extract(e.event_envelope,'$.payload.data.provider_namespace')='lvk'
      AND json_extract(e.event_envelope,'$.payload.data.provider_event')='instruction_delivery'
      AND json_extract(e.event_envelope,'$.payload.data.payload.role')='developer'
      AND json_extract(e.event_envelope,'$.payload.data.payload.status')='accepted'
      AND json_extract(e.event_envelope,'$.payload.data.payload.route') IN
          ('thread/start.developerInstructions','thread/resume.developerInstructions')
      AND (
          instr(json_extract(e.event_envelope,'$.payload.data.payload.content'),
                'LVK REVIEW mode: review and investigate the requested target and scope') > 0
          OR instr(json_extract(e.event_envelope,'$.payload.data.payload.content'),
                   'LVK REVIEW mode applies to this Run only: review and investigate the requested target and scope') > 0
      )
      AND instr(json_extract(e.event_envelope,'$.payload.data.payload.content'),
                'Product implementation requires a separate explicit instruction.') > 0
)
UPDATE agent_runs AS r SET execution_mode=CASE
    WHEN d.agent_run_id IS NOT NULL THEN 'review'
    WHEN h.intent='review' AND h.provider_id='codex' THEN 'review'
    WHEN h.mode IN ('code','review','plan','goal','plan_with_goal') THEN h.mode
END
FROM historical_modes h LEFT JOIN delivered_review d ON d.agent_run_id=h.id
WHERE h.id=r.id;

UPDATE local_issues
SET agent_status_owner=NULL
WHERE agent_status_owner IN (
    SELECT a.id FROM agent_run_attempts a JOIN agent_runs r ON r.id=a.agent_run_id
    WHERE r.execution_mode IS NULL OR r.execution_mode='review'
);

-- Keep the projection receipt even when the current column suppresses its board effect.
DROP TRIGGER generated_issue_status_apply;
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

CREATE VIEW generated_issue_status_projection AS
SELECT g.workspace_id, g.issue_id, g.project_id,
 CASE
  WHEN g.owner_kind='integration' THEN
   CASE WHEN json_extract(i.payload,'$.published')=1 THEN 'done'
        WHEN i.status IN ('blocked','failed','cancelled','recovery_required','succeeded') THEN 'in review'
        WHEN i.status='integrating' AND a.execution_mode!='review'
         AND a.status IN ('awaiting_input','awaiting_approval','failed','cancelled','crashed','audit_failed') THEN 'in review'
        ELSE 'in progress' END
  WHEN g.owner_kind='openwiki_sync' AND a.id IS NOT NULL
       AND json_extract(w.execution_owner,'$.result.status')='succeeded' THEN 'done'
  WHEN json_extract(w.execution_owner,'$.result.status') IN ('failed','cancelled') THEN 'in review'
  WHEN g.owner_kind='openwiki_bootstrap' THEN
   CASE WHEN f.status='succeeded' THEN 'done'
        WHEN f.status IN ('awaiting_human','failed','canceled') THEN 'in review'
        WHEN EXISTS(SELECT 1 FROM node_executions n JOIN agent_runs child ON child.id=n.agent_run_id
                    WHERE n.run_id=f.id AND child.execution_mode!='review' AND n.status IN ('running','awaiting_human')
                      AND child.workspace_id=w.id
                      AND child.status IN ('awaiting_input','awaiting_approval')) THEN 'in review'
        ELSE 'in progress' END
  WHEN a.execution_mode!='review' AND a.status IN ('awaiting_input','awaiting_approval','failed','cancelled','crashed','audit_failed') THEN 'in review'
  ELSE 'in progress'
 END AS desired_status
FROM generated_issue_workspaces g
JOIN workspaces w ON w.id=g.workspace_id
JOIN local_workspace_links l ON l.workspace_id=w.id AND l.issue_id=g.issue_id AND l.project_id=g.project_id
JOIN local_issues issue ON issue.id=g.issue_id AND issue.project_id=g.project_id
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
 AND (g.owner_kind!='integration' OR i.id IS NOT NULL);

CREATE TRIGGER generated_issue_status_apply AFTER UPDATE OF projected_status ON generated_issue_status
WHEN NEW.projected_status IS NOT NULL AND OLD.projected_status IS NOT NEW.projected_status
BEGIN
 UPDATE local_issues SET
  status_id=(SELECT s.id FROM local_project_statuses s
             WHERE s.project_id=local_issues.project_id AND s.kind=replace(NEW.projected_status,' ','_')),
  completed_at=CASE WHEN NEW.projected_status='done' THEN datetime('now','subsec') ELSE NULL END,
  updated_at=datetime('now','subsec')
 WHERE id=(SELECT issue_id FROM generated_issue_workspaces WHERE workspace_id=NEW.workspace_id)
   AND status_id IN (SELECT id FROM local_project_statuses WHERE project_id=local_issues.project_id
                     AND kind IN ('ready','in_progress','in_review','done'));
END;

CREATE TRIGGER generated_issue_status_agent AFTER UPDATE OF status ON agent_runs
WHEN NEW.execution_mode!='review'
BEGIN
 UPDATE generated_issue_status SET projected_status=(SELECT desired_status FROM generated_issue_status_projection p WHERE p.workspace_id=generated_issue_status.workspace_id)
 WHERE workspace_id=NEW.workspace_id AND projected_status IS NOT 'done'
 AND EXISTS(SELECT 1 FROM generated_issue_status_projection p JOIN local_project_statuses s
            ON s.project_id=p.project_id AND s.kind=replace(p.desired_status,' ','_')
            WHERE p.workspace_id=generated_issue_status.workspace_id AND p.desired_status IS NOT generated_issue_status.projected_status);
END;
CREATE TRIGGER generated_issue_status_agent_insert AFTER INSERT ON agent_runs
WHEN NEW.execution_mode!='review'
BEGIN
 UPDATE generated_issue_status SET projected_status=(SELECT desired_status FROM generated_issue_status_projection p WHERE p.workspace_id=generated_issue_status.workspace_id)
 WHERE workspace_id=NEW.workspace_id AND projected_status IS NOT 'done'
 AND EXISTS(SELECT 1 FROM generated_issue_status_projection p JOIN local_project_statuses s
            ON s.project_id=p.project_id AND s.kind=replace(p.desired_status,' ','_')
            WHERE p.workspace_id=generated_issue_status.workspace_id AND p.desired_status IS NOT generated_issue_status.projected_status);
END;
CREATE TRIGGER generated_issue_status_bind AFTER UPDATE OF owner_run_id ON generated_issue_workspaces
BEGIN
 UPDATE generated_issue_status SET projected_status=(SELECT desired_status FROM generated_issue_status_projection p WHERE p.workspace_id=generated_issue_status.workspace_id)
 WHERE workspace_id=NEW.workspace_id AND projected_status IS NOT 'done'
 AND EXISTS(SELECT 1 FROM generated_issue_status_projection p JOIN local_project_statuses s
            ON s.project_id=p.project_id AND s.kind=replace(p.desired_status,' ','_')
            WHERE p.workspace_id=generated_issue_status.workspace_id AND p.desired_status IS NOT generated_issue_status.projected_status);
END;
CREATE TRIGGER generated_issue_status_integration AFTER UPDATE OF status,payload,agent_run_id ON integration_runs
BEGIN
 UPDATE generated_issue_status SET projected_status=(SELECT desired_status FROM generated_issue_status_projection p WHERE p.workspace_id=generated_issue_status.workspace_id)
 WHERE workspace_id=NEW.workspace_id AND projected_status IS NOT 'done'
 AND EXISTS(SELECT 1 FROM generated_issue_status_projection p JOIN local_project_statuses s
            ON s.project_id=p.project_id AND s.kind=replace(p.desired_status,' ','_')
            WHERE p.workspace_id=generated_issue_status.workspace_id AND p.desired_status IS NOT generated_issue_status.projected_status);
END;
CREATE TRIGGER generated_issue_status_integration_insert AFTER INSERT ON integration_runs
BEGIN
 UPDATE generated_issue_status SET projected_status=(SELECT desired_status FROM generated_issue_status_projection p WHERE p.workspace_id=generated_issue_status.workspace_id)
 WHERE workspace_id=NEW.workspace_id AND projected_status IS NOT 'done'
 AND EXISTS(SELECT 1 FROM generated_issue_status_projection p JOIN local_project_statuses s
            ON s.project_id=p.project_id AND s.kind=replace(p.desired_status,' ','_')
            WHERE p.workspace_id=generated_issue_status.workspace_id AND p.desired_status IS NOT generated_issue_status.projected_status);
END;
CREATE TRIGGER generated_issue_status_node AFTER UPDATE OF status,agent_run_id ON node_executions
BEGIN
 UPDATE generated_issue_status SET projected_status=(SELECT desired_status FROM generated_issue_status_projection p WHERE p.workspace_id=generated_issue_status.workspace_id)
 WHERE workspace_id=(SELECT workspace_id FROM workflow_runs WHERE id=NEW.run_id) AND projected_status IS NOT 'done'
 AND EXISTS(SELECT 1 FROM generated_issue_status_projection p JOIN local_project_statuses s
            ON s.project_id=p.project_id AND s.kind=replace(p.desired_status,' ','_')
            WHERE p.workspace_id=generated_issue_status.workspace_id AND p.desired_status IS NOT generated_issue_status.projected_status);
END;
CREATE TRIGGER generated_issue_status_node_insert AFTER INSERT ON node_executions
BEGIN
 UPDATE generated_issue_status SET projected_status=(SELECT desired_status FROM generated_issue_status_projection p WHERE p.workspace_id=generated_issue_status.workspace_id)
 WHERE workspace_id=(SELECT workspace_id FROM workflow_runs WHERE id=NEW.run_id) AND projected_status IS NOT 'done'
 AND EXISTS(SELECT 1 FROM generated_issue_status_projection p JOIN local_project_statuses s
            ON s.project_id=p.project_id AND s.kind=replace(p.desired_status,' ','_')
            WHERE p.workspace_id=generated_issue_status.workspace_id AND p.desired_status IS NOT generated_issue_status.projected_status);
END;
CREATE TRIGGER generated_issue_status_owner AFTER UPDATE OF execution_owner ON workspaces
BEGIN
 UPDATE generated_issue_status SET projected_status=(SELECT desired_status FROM generated_issue_status_projection p WHERE p.workspace_id=generated_issue_status.workspace_id)
 WHERE workspace_id=NEW.id AND projected_status IS NOT 'done'
 AND EXISTS(SELECT 1 FROM generated_issue_status_projection p JOIN local_project_statuses s
            ON s.project_id=p.project_id AND s.kind=replace(p.desired_status,' ','_')
            WHERE p.workspace_id=generated_issue_status.workspace_id AND p.desired_status IS NOT generated_issue_status.projected_status);
END;
CREATE TRIGGER generated_issue_status_register AFTER INSERT ON generated_issue_workspaces
BEGIN
 INSERT INTO generated_issue_status(workspace_id) VALUES(NEW.workspace_id);
 UPDATE generated_issue_status SET projected_status=(SELECT desired_status FROM generated_issue_status_projection p WHERE p.workspace_id=generated_issue_status.workspace_id)
 WHERE workspace_id=NEW.workspace_id AND projected_status IS NOT 'done'
 AND EXISTS(SELECT 1 FROM generated_issue_status_projection p JOIN local_project_statuses s
            ON s.project_id=p.project_id AND s.kind=replace(p.desired_status,' ','_')
            WHERE p.workspace_id=generated_issue_status.workspace_id AND p.desired_status IS NOT generated_issue_status.projected_status);
END;
CREATE TRIGGER generated_issue_status_workflow AFTER UPDATE OF status ON workflow_runs
BEGIN
 UPDATE generated_issue_status SET projected_status=(SELECT desired_status FROM generated_issue_status_projection p WHERE p.workspace_id=generated_issue_status.workspace_id)
 WHERE workspace_id=NEW.workspace_id AND projected_status IS NOT 'done'
 AND EXISTS(SELECT 1 FROM generated_issue_status_projection p JOIN local_project_statuses s
            ON s.project_id=p.project_id AND s.kind=replace(p.desired_status,' ','_')
            WHERE p.workspace_id=generated_issue_status.workspace_id AND p.desired_status IS NOT generated_issue_status.projected_status);
END;
CREATE TRIGGER generated_issue_status_workflow_insert AFTER INSERT ON workflow_runs
BEGIN
 UPDATE generated_issue_status SET projected_status=(SELECT desired_status FROM generated_issue_status_projection p WHERE p.workspace_id=generated_issue_status.workspace_id)
 WHERE workspace_id=NEW.workspace_id AND projected_status IS NOT 'done'
 AND EXISTS(SELECT 1 FROM generated_issue_status_projection p JOIN local_project_statuses s
            ON s.project_id=p.project_id AND s.kind=replace(p.desired_status,' ','_')
            WHERE p.workspace_id=generated_issue_status.workspace_id AND p.desired_status IS NOT generated_issue_status.projected_status);
END;
