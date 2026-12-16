-- Shared by interactive reads and command admission under the writer lock.
WITH requests AS (
  SELECT e.rowid AS event_row,e.event_envelope,e.agent_run_id,e.run_attempt_id,e.created_at,
         json_extract(e.event_envelope,'$.event_id') AS event_id,
         json_extract(e.event_envelope,'$.payload.type') AS kind,
         coalesce(json_extract(e.event_envelope,'$.payload.data.input_id'),
                  json_extract(e.event_envelope,'$.payload.data.approval_id')) AS control_id
  FROM agent_events e JOIN agent_runs r ON r.id=e.agent_run_id
  JOIN agent_run_state s ON s.agent_run_id=r.id
  JOIN agent_run_attempts a ON a.id=e.run_attempt_id AND a.agent_run_id=r.id
  WHERE r.workspace_id=? AND e.run_attempt_number=s.last_run_attempt_number
    AND r.status IN ('pending','starting','running','awaiting_input','awaiting_approval')
    AND a.status IN ('pending','starting','running','awaiting_input','awaiting_approval')
    AND NOT EXISTS(SELECT 1 FROM agent_run_attempts newer
        WHERE newer.agent_run_id=r.id AND newer.attempt_number>a.attempt_number)
    AND json_extract(e.event_envelope,'$.payload.type') IN ('input_requested','approval_requested')
    AND NOT EXISTS(SELECT 1 FROM agent_events x WHERE x.run_attempt_id=e.run_attempt_id
        AND x.sequence>e.sequence AND (
          (json_extract(x.event_envelope,'$.payload.type') IN ('input_resolved','input_requested')
           AND json_extract(x.event_envelope,'$.payload.data.input_id')=json_extract(e.event_envelope,'$.payload.data.input_id'))
          OR (json_extract(x.event_envelope,'$.payload.type') IN ('approval_resolved','approval_requested')
           AND json_extract(x.event_envelope,'$.payload.data.approval_id')=json_extract(e.event_envelope,'$.payload.data.approval_id'))))
), history AS (
  SELECT q.event_row, max(c.rowid) AS latest,
         max(c.delivery_status!='failed') AS reserved,
         max(coalesce(c.failure_kind='unconfirmed', c.delivery_attempts>0)) AS uncertain
  FROM requests q JOIN agent_run_commands c ON c.agent_run_id=q.agent_run_id
    -- The port rechecks after waiting on the Run lock. Exclude only its own reservation.
    AND c.command_id IS NOT ?
    AND (lower(hex(c.target_event_id))=replace(q.event_id,'-','')
      OR (c.target_event_id IS NULL AND julianday(c.created_at)>=julianday(q.created_at)
          AND ((q.kind='input_requested' AND json_extract(c.command_envelope,'$.command.type')='submit_input'
                  AND json_extract(c.command_envelope,'$.command.data.input_id')=q.control_id)
            OR (q.kind='approval_requested' AND json_extract(c.command_envelope,'$.command.type')='resolve_approval'
                  AND json_extract(c.command_envelope,'$.command.data.approval_id')=q.control_id))))
  GROUP BY q.event_row
)
SELECT q.*, c.command_id AS retry_of,
       CASE WHEN h.uncertain THEN 'unconfirmed' WHEN h.latest IS NOT NULL THEN 'undelivered' END AS delivery_status
FROM requests q LEFT JOIN history h USING(event_row)
LEFT JOIN agent_run_commands c ON c.rowid=h.latest
WHERE NOT coalesce(h.reserved,0)
