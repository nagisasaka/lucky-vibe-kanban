-- The first request stays on the receipt. A retry has a new command UUID
-- and an exact question-scoped key. Never infer delivery from a key alone.
WITH RECURSIVE question_commands AS NOT MATERIALIZED (
    SELECT a.session_id, a.question_id, c.agent_run_id, t.id AS run_attempt_id, c.command_id,
           c.delivery_status, c.created_at, c.rowid AS command_row
    FROM agent_run_commands c
    -- Both receipt keys are indexed. Look up the original request or the
    -- question embedded in a retry key before validating the exact suffix.
    JOIN agent_question_answers a ON a.request_id=c.command_id
        OR (a.question_id=CAST(substr(CAST(c.idempotency_key AS BLOB), length('question:')+1,
                    length(CAST(c.idempotency_key AS BLOB))-length('question::')-36) AS TEXT)
            AND c.idempotency_key='question:' || a.question_id || ':' || json_extract(c.command_envelope,'$.command_id'))
    JOIN agent_runs r ON r.id=c.agent_run_id AND r.session_id=a.session_id
    JOIN agent_run_attempts t ON t.agent_run_id=r.id
        AND hex(t.id) = upper(replace(substr(a.question_id, 1, 36), '-', ''))
    WHERE lower(hex(c.command_id)) = replace(json_extract(c.command_envelope,'$.command_id'), '-', '')
      AND json_extract(c.command_envelope,'$.command.type') = 'steer'
      -- TEXT substr stops at embedded NULs in the answer. Match the suffix in bytes.
      AND substr(CAST(json_extract(c.command_envelope,'$.command.data.content') AS BLOB),
                 -length(CAST(char(10)||'LVK question: '||a.question_id||char(10)||'LVK question answer: ' AS BLOB))-36)
          = CAST(char(10)||'LVK question: '||a.question_id||char(10)||'LVK question answer: '||
            json_extract(c.command_envelope,'$.command_id') AS BLOB)
)
