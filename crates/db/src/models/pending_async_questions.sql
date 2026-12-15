-- Callers select eligible attempts first. A closing Attempt may still receive
-- a delivery result after replacement. Interactive readers select only the latest.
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
    JOIN question_attempts a ON a.agent_run_id=r.id
    -- The composite attempt FK already pins the Run. Seek the partial
    -- provider metadata index by attempt instead of scanning all Run events.
    JOIN agent_events e ON e.run_attempt_id=a.id
    JOIN json_each(e.event_envelope,'$.payload.data.payload.questions') q
    WHERE json_extract(e.event_envelope,'$.payload.type')='provider_extension'
      AND json_extract(e.event_envelope,'$.payload.data.provider_namespace')='codex'
      AND json_extract(e.event_envelope,'$.payload.data.provider_event')='async_questions'
), unresolved AS MATERIALIZED (
    SELECT q.*, a.request_id
    FROM questions q
    LEFT JOIN agent_question_answers a ON a.question_id=q.id AND a.session_id=q.session_id
    WHERE q.id IS NOT NULL AND a.result IS NULL
), deliveries AS (
    -- Only Attempts with an outstanding receipt need command evidence.
    -- Group once so an unacknowledged retry cannot cause a per-ID Run scan.
    SELECT c.question_id, max(c.delivery_status='delivered') AS delivered,
           sum(c.delivery_status='delivering') AS sending
    FROM (SELECT DISTINCT agent_run_id,run_attempt_id FROM unresolved WHERE request_id IS NOT NULL) t
    CROSS JOIN question_commands c ON c.agent_run_id=t.agent_run_id AND c.run_attempt_id=t.run_attempt_id
    GROUP BY c.question_id
), unconfirmed AS MATERIALIZED (
    SELECT q.*, d.sending
    FROM unresolved q LEFT JOIN deliveries d ON d.question_id=q.id
    WHERE NOT coalesce(d.delivered,0)
), replies AS (
    -- A successful Steer can reach history before the command ACK. Seek user
    -- messages once per relevant Attempt, starting at its first open question.
    -- Work in bytes: answer text can contain NULs and multibyte text.
    SELECT m.run_attempt_id, m.sequence, q.max_id_bytes,
           CAST(char(10)||'LVK question: ' AS BLOB) AS marker,
           CAST(json_extract(m.event_envelope,'$.payload.data.message.content') AS BLOB) AS body,
           CAST(char(10)||'LVK question answer: '||
                json_extract(m.event_envelope,'$.payload.data.message.message_id') AS BLOB) AS trailer
    FROM (SELECT run_attempt_id, min(question_sequence) AS first_sequence,
                 max(length(CAST(id AS BLOB))) AS max_id_bytes
          FROM unconfirmed GROUP BY run_attempt_id) q
    CROSS JOIN agent_events m ON m.run_attempt_id=q.run_attempt_id AND m.sequence>q.first_sequence
    WHERE json_extract(m.event_envelope,'$.payload.type')='message'
      AND json_extract(m.event_envelope,'$.payload.data.message.role')='user'
), markers(run_attempt_id,sequence,tail,marker,matched) AS (
    -- Keep only enough bytes for a question ID and its marker. A quoted
    -- marker in the answer must not hide the real one or count as proof.
    SELECT run_attempt_id, sequence,
           substr(substr(body,1,length(body)-length(trailer)), -max_id_bytes-length(marker)),
           marker, false
    FROM replies
    WHERE length(trailer)=length(char(10)||'LVK question answer: ')+36
      AND substr(body,-length(trailer))=trailer
    UNION ALL
    SELECT run_attempt_id, sequence, substr(tail,instr(tail,marker)+length(marker)), marker, true
    FROM markers WHERE instr(tail,marker)>0
), answered AS (
    SELECT run_attempt_id, tail AS id, max(sequence) AS last_sequence
    FROM markers WHERE matched GROUP BY run_attempt_id,tail
), pending_async_questions AS (
    SELECT q.* FROM unconfirmed q
    LEFT JOIN answered a ON a.run_attempt_id=q.run_attempt_id AND a.id=CAST(q.id AS BLOB)
    WHERE a.last_sequence IS NULL OR a.last_sequence<=q.question_sequence
)
