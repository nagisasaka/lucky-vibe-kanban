-- Keep the audit envelope authoritative. This small partial index supports
-- commentary/candidate lookups without scanning an attempt's full audit text.
CREATE INDEX idx_agent_events_observation_metadata
ON agent_events (
    run_attempt_id,
    json_extract(event_envelope, '$.payload.data.payload.message_id')
)
WHERE json_extract(event_envelope, '$.payload.type') = 'provider_extension';

-- Legacy answers must remain discoverable across Runs in the same Session.
-- Bound that check to user messages rather than scanning all retained audits.
CREATE INDEX idx_agent_events_observation_legacy_answers
ON agent_events (session_id, created_at)
WHERE json_extract(event_envelope, '$.payload.type') = 'message'
  AND json_extract(event_envelope, '$.payload.data.message.role') = 'user';
