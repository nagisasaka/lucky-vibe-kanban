-- Session, Push and Board all use this snapshot. Board also keeps non-answerable
-- references for speech, without returning titles, options or answer content.
, questions AS (
    SELECT e.rowid AS event_row, e.sequence AS question_sequence, e.agent_run_id, r.session_id, r.workspace_id,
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
    JOIN agent_run_attempts a ON a.agent_run_id=r.id
    JOIN agent_events e ON e.agent_run_id=r.id AND e.run_attempt_id=a.id
    JOIN json_each(e.event_envelope,'$.payload.data.payload.questions') q
    WHERE r.status IN ('pending','starting','running','awaiting_input','awaiting_approval')
      AND a.status IN ('pending','starting','running','awaiting_input','awaiting_approval')
      AND NOT EXISTS(SELECT 1 FROM agent_run_attempts newer
                     WHERE newer.agent_run_id=r.id AND newer.attempt_number>a.attempt_number)
      AND json_extract(e.event_envelope,'$.payload.type')='provider_extension'
      AND json_extract(e.event_envelope,'$.payload.data.provider_namespace')='codex'
      AND json_extract(e.event_envelope,'$.payload.data.provider_event')='async_questions'
), pending_async_questions AS (
    SELECT q.*, a.request_id
    FROM questions q
    LEFT JOIN agent_question_answers a ON a.question_id=q.id AND a.session_id=q.session_id
    WHERE q.id IS NOT NULL AND a.result IS NULL
      AND NOT EXISTS(
          SELECT 1 FROM question_commands c
          WHERE c.question_id=a.question_id AND c.session_id=q.session_id
            AND c.agent_run_id=q.agent_run_id AND c.delivery_status='delivered'
      )
      -- A successful Steer can reach canonical history before the command ACK.
      AND NOT EXISTS(
          SELECT 1 FROM agent_events m
          WHERE m.agent_run_id=q.agent_run_id AND m.run_attempt_id=q.run_attempt_id
            AND m.sequence>q.question_sequence
            AND json_extract(m.event_envelope,'$.payload.type')='message'
            AND json_extract(m.event_envelope,'$.payload.data.message.role')='user'
            -- TEXT substr stops at embedded NULs in the answer. Match the suffix in bytes.
            AND substr(CAST(json_extract(m.event_envelope,'$.payload.data.message.content') AS BLOB),
                       -length(CAST(char(10)||'LVK question: '||q.id||char(10)||'LVK question answer: ' AS BLOB))-36)
                = CAST(char(10)||'LVK question: '||q.id||char(10)||'LVK question answer: '||
                  json_extract(m.event_envelope,'$.payload.data.message.message_id') AS BLOB)
      )
)
