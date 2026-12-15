-- The notification writer reads the unresolved native requests once per
-- affected batch. Keep unrelated provider output out of this lookup.
CREATE INDEX idx_agent_events_native_questions
ON agent_events (run_attempt_id, sequence)
WHERE json_extract(event_envelope, '$.payload.type') IN
      ('input_requested','input_resolved','approval_requested','approval_resolved');
