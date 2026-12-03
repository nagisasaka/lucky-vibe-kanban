-- The old schema could not order a saved Started against a manual assignment.
-- A saved Running still makes the attempt a live peer after later projection
-- failures. A saved owner can continue independently of either marker.
ALTER TABLE agent_process_registry
    ADD COLUMN kanban_start_at_upgrade TEXT
    CHECK (kanban_start_at_upgrade IN ('projected', 'unprojected'));

UPDATE agent_process_registry AS p
SET kanban_start_at_upgrade = CASE WHEN EXISTS (
    SELECT 1 FROM agent_run_attempts a
    JOIN agent_events e
      ON e.agent_run_id = a.agent_run_id AND e.run_attempt_number = a.attempt_number
    WHERE a.id = p.run_attempt_id
      AND json_extract(e.event_envelope, '$.payload.type') = 'lifecycle_changed'
      AND json_extract(e.event_envelope, '$.payload.data.status') = 'running'
) THEN 'projected' ELSE 'unprojected' END
WHERE p.process_started_at IS NOT NULL;
