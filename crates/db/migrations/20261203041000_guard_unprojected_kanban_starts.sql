-- A saved Started awaiting projection at upgrade may predate an explicit
-- column assignment that the old schema could not timestamp.
ALTER TABLE agent_process_registry
    ADD COLUMN kanban_start_order_unknown BOOLEAN NOT NULL DEFAULT FALSE;

UPDATE agent_process_registry AS p
SET kanban_start_order_unknown = TRUE
WHERE p.process_started_at IS NOT NULL
  AND EXISTS (
      SELECT 1 FROM agent_run_attempts a
      WHERE a.id = p.run_attempt_id
        AND (a.projection_status = 'projection_degraded'
             OR a.status IN ('pending', 'starting') OR (
            a.status = 'cancelling' AND NOT EXISTS (
                SELECT 1 FROM agent_events e
                WHERE e.agent_run_id = a.agent_run_id
                  AND e.run_attempt_number = a.attempt_number
                  AND json_extract(e.event_envelope, '$.payload.type') = 'lifecycle_changed'
                  AND json_extract(e.event_envelope, '$.payload.data.status') = 'running'
            )
        ))
  );
