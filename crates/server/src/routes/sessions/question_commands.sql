-- The first request stays on the receipt. A retry has a new command UUID
-- and an exact question-scoped key. Never infer delivery from a key alone.
WITH question_commands AS (
    SELECT a.session_id, a.question_id, c.agent_run_id, c.command_id,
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
      AND substr(json_extract(c.command_envelope,'$.command.data.content'),
                 -length(char(10)||'LVK question: '||a.question_id||char(10)||'LVK question answer: ')-36)
          = char(10)||'LVK question: '||a.question_id||char(10)||'LVK question answer: '||
            json_extract(c.command_envelope,'$.command_id')
)
