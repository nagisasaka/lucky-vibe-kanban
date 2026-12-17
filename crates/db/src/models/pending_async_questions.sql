-- Callers select eligible attempts first. A closing Attempt may still receive
-- a delivery result after replacement. Interactive readers select only the latest.
-- Session, Push and Board all use this snapshot. Board also keeps non-answerable
-- references for speech, without returning titles, options or answer content.
, questions AS (
    SELECT e.rowid AS event_row, e.agent_run_id, r.session_id, r.workspace_id,
           e.run_attempt_id, e.created_at, q.key AS ordinal,
           json_extract(e.event_envelope,'$.payload.data.payload.message_id') AS message_id,
           lower(substr(hex(a.id),1,8)||'-'||substr(hex(a.id),9,4)||'-'||
                 substr(hex(a.id),13,4)||'-'||substr(hex(a.id),17,4)||'-'||
                 substr(hex(a.id),21,12)) || ':' ||
                json_extract(e.event_envelope,'$.payload.data.payload.message_id') || ':' || q.key AS id,
           CASE WHEN q.type='object' THEN CASE
                WHEN json_type(e.event_envelope,'$.payload.data.payload.questions')='array'
                 AND json_extract(e.event_envelope,'$.payload.data.payload.schema_version')=1
                 AND json_type(e.event_envelope,'$.payload.data.payload.message_id')='text'
                 AND json_type(q.value,'$.title')='text'
                THEN json_extract(q.value,'$.title') END END AS title,
           CASE WHEN q.type='object' THEN CASE WHEN json_type(q.value,'$.options')='array'
                THEN json_extract(q.value,'$.options') ELSE '[]' END END AS options
    FROM agent_runs r
    JOIN question_attempts a ON a.agent_run_id=r.id
    -- The composite attempt FK already pins the Run. Seek the partial
    -- provider metadata index by attempt instead of scanning all Run events.
    JOIN agent_events e ON e.run_attempt_id=a.id
    JOIN json_each(e.event_envelope,'$.payload.data.payload.questions') q
    WHERE json_extract(e.event_envelope,'$.payload.type')='provider_extension'
      AND json_extract(e.event_envelope,'$.payload.data.provider_namespace')='codex'
      AND json_extract(e.event_envelope,'$.payload.data.provider_event')='async_questions'
), pending_async_questions AS (
    SELECT q.* FROM questions q
    WHERE q.id IS NOT NULL AND NOT EXISTS (
        SELECT 1 FROM question_commands c
        WHERE c.question_id=q.id AND c.agent_run_id=q.agent_run_id
          AND c.run_attempt_id=q.run_attempt_id AND c.delivery_status='delivered'
    )
)
