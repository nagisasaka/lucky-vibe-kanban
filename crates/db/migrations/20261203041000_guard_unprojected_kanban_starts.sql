-- The old schema could not order a saved Started against a manual assignment.
-- Previously projected starts still count as live peers, while a saved owner
-- can continue independently of either marker.
ALTER TABLE agent_process_registry
    ADD COLUMN kanban_start_at_upgrade TEXT
    CHECK (kanban_start_at_upgrade IN ('projected', 'unprojected'));

UPDATE agent_process_registry AS p
SET kanban_start_at_upgrade = CASE WHEN EXISTS (
    SELECT 1 FROM agent_run_attempts a
    WHERE a.id = p.run_attempt_id
      AND a.projection_status = 'current'
      AND (a.status NOT IN ('pending', 'starting', 'cancelling') OR (
          a.status = 'cancelling' AND EXISTS (
              SELECT 1 FROM agent_events e
              WHERE e.agent_run_id = a.agent_run_id
                AND e.run_attempt_number = a.attempt_number
                AND json_extract(e.event_envelope, '$.payload.type') = 'lifecycle_changed'
                AND json_extract(e.event_envelope, '$.payload.data.status') = 'running'
          )
      ))
) THEN 'projected' ELSE 'unprojected' END
WHERE p.process_started_at IS NOT NULL;
