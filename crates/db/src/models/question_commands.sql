-- The first request stays on the receipt. A retry has a new command UUID
-- and an exact question-scoped key. Never infer delivery from a key alone.
-- Keep command and question filters available to indexed lookups when
-- more than one delivery status is consulted in the same snapshot.
WITH question_commands AS NOT MATERIALIZED (
    SELECT a.session_id, a.question_id, c.agent_run_id, t.id AS run_attempt_id, c.command_id,
           c.delivery_status, c.created_at, c.rowid AS command_row
    FROM agent_question_answers a
    JOIN agent_runs r ON r.session_id = a.session_id
    JOIN agent_run_attempts t ON t.agent_run_id = r.id
        AND hex(t.id) = upper(replace(substr(a.question_id, 1, 36), '-', ''))
    JOIN agent_run_commands c ON c.agent_run_id = r.id
    WHERE (c.command_id = a.request_id
           OR c.idempotency_key = 'question:' || a.question_id || ':' || json_extract(c.command_envelope,'$.command_id'))
      AND lower(hex(c.command_id)) = replace(json_extract(c.command_envelope,'$.command_id'), '-', '')
      AND json_extract(c.command_envelope,'$.command.type') = 'steer'
      -- TEXT substr stops at embedded NULs in the answer. Match the suffix in bytes.
      AND substr(CAST(json_extract(c.command_envelope,'$.command.data.content') AS BLOB),
                 -length(CAST(char(10)||'LVK question: '||a.question_id||char(10)||'LVK question answer: ' AS BLOB))-36)
          = CAST(char(10)||'LVK question: '||a.question_id||char(10)||'LVK question answer: '||
            json_extract(c.command_envelope,'$.command_id') AS BLOB)
)
