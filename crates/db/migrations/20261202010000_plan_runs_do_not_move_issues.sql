-- Retire non-implementation Run ownership without moving existing cards.
UPDATE local_issues SET agent_status_owner=NULL
WHERE agent_status_owner IN (
    SELECT a.id FROM agent_run_attempts a JOIN agent_runs r ON r.id=a.agent_run_id
    WHERE r.execution_mode IS NULL OR r.execution_mode NOT IN ('code','goal')
);

DROP TRIGGER generated_issue_status_agent;
DROP TRIGGER generated_issue_status_agent_insert;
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
  WHEN g.owner_kind='openwiki_bootstrap' THEN
   CASE WHEN f.status='succeeded' THEN 'done'
        WHEN f.status IN ('awaiting_human','failed','canceled') THEN 'in review'
        WHEN EXISTS(SELECT 1 FROM node_executions n JOIN agent_runs child ON child.id=n.agent_run_id
                    WHERE n.run_id=f.id AND child.execution_mode IN ('code','goal') AND n.status IN ('running','awaiting_human')
                      AND child.workspace_id=w.id
                      AND child.status IN ('awaiting_input','awaiting_approval')) THEN 'in review'
        ELSE 'in progress' END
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

CREATE TRIGGER generated_issue_status_agent AFTER UPDATE OF status ON agent_runs
WHEN NEW.execution_mode IN ('code','goal')
BEGIN
 UPDATE generated_issue_status SET projected_status=(SELECT desired_status FROM generated_issue_status_projection p WHERE p.workspace_id=generated_issue_status.workspace_id)
 WHERE workspace_id=NEW.workspace_id AND projected_status IS NOT 'done'
 AND EXISTS(SELECT 1 FROM generated_issue_status_projection p JOIN local_project_statuses s
            ON s.project_id=p.project_id AND s.kind=replace(p.desired_status,' ','_')
            WHERE p.workspace_id=generated_issue_status.workspace_id AND p.desired_status IS NOT generated_issue_status.projected_status);
END;
CREATE TRIGGER generated_issue_status_agent_insert AFTER INSERT ON agent_runs
WHEN NEW.execution_mode IN ('code','goal')
BEGIN
 UPDATE generated_issue_status SET projected_status=(SELECT desired_status FROM generated_issue_status_projection p WHERE p.workspace_id=generated_issue_status.workspace_id)
 WHERE workspace_id=NEW.workspace_id AND projected_status IS NOT 'done'
 AND EXISTS(SELECT 1 FROM generated_issue_status_projection p JOIN local_project_statuses s
            ON s.project_id=p.project_id AND s.kind=replace(p.desired_status,' ','_')
            WHERE p.workspace_id=generated_issue_status.workspace_id AND p.desired_status IS NOT generated_issue_status.projected_status);
END;
