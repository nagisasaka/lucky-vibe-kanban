-- An old writer or unfinished Git publication must be settled by its owner
-- before upgrading. SQLx rolls back the whole migration on a failed check.
CREATE TEMP TABLE workflow_cutover_check (
    settled INTEGER CONSTRAINT finish_or_cancel_workflow_before_upgrade CHECK (settled = 1)
);
INSERT INTO workflow_cutover_check SELECT NOT EXISTS (
    SELECT 1 FROM workflow_runs WHERE trigger_source='openwiki_bootstrap'
      AND status NOT IN ('succeeded','failed','canceled')
) AND NOT EXISTS (
    SELECT 1 FROM repository_wiki_state s
    WHERE json_extract(s.payload,'$.bootstrap') IS NOT NULL
       OR (json_extract(s.payload,'$.active_source_commit') IS NOT NULL AND EXISTS (
           SELECT 1 FROM workspaces w
           WHERE lower(hex(w.id))=replace(json_extract(s.payload,'$.maintenance_workspace_id'),'-','')
             AND json_extract(w.execution_owner,'$.kind')='openwiki_bootstrap'))
) AND NOT EXISTS (
    SELECT 1 FROM execution_processes p JOIN sessions s ON s.id=p.session_id
    WHERE p.status='running'
      AND (EXISTS (SELECT 1 FROM node_executions n WHERE n.execution_process_id=p.id)
           OR EXISTS (SELECT 1 FROM workspaces w WHERE w.id=s.workspace_id
                      AND json_extract(w.execution_owner,'$.kind')='openwiki_bootstrap'))
) AND NOT EXISTS (
    SELECT 1 FROM agent_runs a
    WHERE (EXISTS (SELECT 1 FROM orchestration_agent_run_links l WHERE l.agent_run_id=a.id)
           OR EXISTS (SELECT 1 FROM node_executions n WHERE n.agent_run_id=a.id)
           OR EXISTS (SELECT 1 FROM workspaces w WHERE w.id=a.workspace_id
                      AND json_extract(w.execution_owner,'$.kind')='openwiki_bootstrap'))
      AND (a.status NOT IN ('succeeded','failed','cancelled','crashed','audit_failed')
           OR EXISTS (SELECT 1 FROM agent_run_attempts t JOIN agent_process_registry p
                      ON p.run_attempt_id=t.id WHERE t.agent_run_id=a.id
                      AND p.registry_status IN ('reserved','spawned','running','unreachable')))
);
DROP TABLE workflow_cutover_check;

DROP TRIGGER generated_issue_status_workflow;
DROP TRIGGER generated_issue_status_workflow_insert;
DROP TRIGGER generated_issue_status_node;
DROP TRIGGER generated_issue_status_node_insert;
DROP VIEW generated_issue_status_projection;

CREATE VIEW generated_issue_status_projection AS
SELECT g.workspace_id, g.issue_id, g.project_id,
 CASE
  WHEN g.owner_kind='integration' THEN
   CASE WHEN json_extract(i.payload,'$.published')=1 THEN 'done'
        WHEN i.status IN ('blocked','failed','cancelled','recovery_required','succeeded') THEN 'in review'
        WHEN i.status='integrating' AND a.execution_mode IN ('code','goal')
         AND a.status IN ('awaiting_input','awaiting_approval','failed','cancelled','crashed','audit_failed') THEN 'in review'
        ELSE 'in progress' END
  WHEN g.owner_kind='openwiki_sync' AND a.id IS NOT NULL
       AND json_extract(w.execution_owner,'$.result.status')='succeeded' THEN 'done'
  WHEN json_extract(w.execution_owner,'$.result.status') IN ('failed','cancelled') THEN 'in review'
  WHEN a.execution_mode IN ('code','goal') AND a.status IN ('awaiting_input','awaiting_approval','failed','cancelled','crashed','audit_failed') THEN 'in review'
  ELSE 'in progress'
 END AS desired_status
FROM generated_issue_workspaces g
JOIN workspaces w ON w.id=g.workspace_id
JOIN local_workspace_links l ON l.workspace_id=w.id AND l.issue_id=g.issue_id AND l.project_id=g.project_id
JOIN local_issues issue ON issue.id=g.issue_id AND issue.project_id=g.project_id
LEFT JOIN integration_runs i ON lower(hex(i.id))=replace(g.owner_run_id,'-','')
 AND i.workspace_id=w.id AND i.repository_id=g.repository_id AND i.project_id=g.project_id
 AND replace(json_extract(i.payload,'$.card_id'),'-','')=lower(hex(g.issue_id))
LEFT JOIN agent_runs a ON a.workspace_id=w.id AND
 ((g.owner_kind='openwiki_sync' AND lower(hex(a.id))=replace(g.owner_run_id,'-',''))
  OR (g.owner_kind='integration' AND a.id=i.agent_run_id))
WHERE g.owner_kind=json_extract(w.execution_owner,'$.kind')
 AND replace(json_extract(w.execution_owner,'$.repository_id'),'-','')=lower(hex(g.repository_id))
 AND json_extract(w.execution_owner,'$.run_id') IS g.owner_run_id
 AND g.owner_kind IN ('integration','openwiki_sync')
 AND (g.owner_kind!='integration' OR i.id IS NOT NULL);

-- Keep Issue status, archive, Workspace, Session, Run and publication history.
-- Retire the generated card registration and its old parent attribution.
DELETE FROM generated_issue_workspaces WHERE owner_kind='openwiki_bootstrap';
-- Keep a terminal failure visible even when the old parent was the only
-- record of it. A stored preparation/publication result takes precedence.
UPDATE workspaces AS w
SET execution_owner=json_set(w.execution_owner,'$.result',json_object(
    'status',CASE f.status WHEN 'canceled' THEN 'cancelled' ELSE 'failed' END,
    'completed_at',strftime('%Y-%m-%dT%H:%M:%fZ',coalesce(f.finished_at,f.updated_at)),
    'error',coalesce(f.error_text,'OpenWiki maintenance ' ||
                      CASE f.status WHEN 'canceled' THEN 'cancelled' ELSE 'failed' END),
    'wiki_commit',NULL, 'no_op',json('false')))
FROM workflow_runs f
WHERE json_extract(w.execution_owner,'$.kind')='openwiki_bootstrap'
  AND json_extract(w.execution_owner,'$.result') IS NULL
  AND replace(json_extract(w.execution_owner,'$.run_id'),'-','')=lower(hex(f.id))
  AND replace(json_extract(w.execution_owner,'$.repository_id'),'-','')=lower(hex(f.repository_id))
  AND w.id=f.workspace_id AND f.trigger_source='openwiki_bootstrap'
  AND f.status IN ('failed','canceled');

UPDATE workspaces SET usage='interactive', execution_owner=CASE
    WHEN json_type(execution_owner,'$.result')='object' THEN
        json_set(execution_owner,'$.kind','openwiki_sync','$.run_id',NULL)
    ELSE NULL END
WHERE json_extract(execution_owner,'$.kind')='openwiki_bootstrap';

DROP TABLE workflow_preset_launches;
DROP TABLE workflow_preset_defaults;
DROP TABLE node_executions;
-- Break the latest_run_id / attempt_id cycle before removing both tables.
DELETE FROM workflow_attempts;
DROP TABLE workflow_runs;
DROP TABLE workflow_attempts;
DROP TABLE workflows;
DROP TABLE orchestration_consumption;
DROP TABLE orchestration_inbox;
DROP TABLE orchestration_outbox;
DROP TABLE orchestration_state;
DROP TABLE orchestration_events;
DROP TABLE orchestration_agent_run_links;
DROP TABLE orchestration_node_executions;
DROP TABLE orchestration_runs;
DROP TABLE orchestration_leases;
