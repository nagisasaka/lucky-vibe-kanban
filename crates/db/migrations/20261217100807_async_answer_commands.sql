ALTER TABLE agent_run_commands ADD COLUMN question_id TEXT;

-- Only this upgrade knows the legacy Steer trailer and retry key. Original
-- requests may predate question-scoped keys and admitted_attempt_id.
-- Preserve every receipt, delivery outcome and attempt as recorded.
WITH matched AS (
    SELECT c.command_id, a.question_id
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
    WHERE (c.admitted_attempt_id IS NULL OR c.admitted_attempt_id=t.id)
      AND lower(hex(c.command_id)) = replace(json_extract(c.command_envelope,'$.command_id'), '-', '')
      AND json_extract(c.command_envelope,'$.command.type') = 'steer'
      -- TEXT substr stops at embedded NULs in the answer. Match the suffix in bytes.
      AND substr(CAST(json_extract(c.command_envelope,'$.command.data.content') AS BLOB),
                 -length(CAST(char(10)||'LVK question: '||a.question_id||char(10)||'LVK question answer: ' AS BLOB))-36)
          = CAST(char(10)||'LVK question: '||a.question_id||char(10)||'LVK question answer: '||
            json_extract(c.command_envelope,'$.command_id') AS BLOB)
)
UPDATE agent_run_commands AS c SET question_id=m.question_id
FROM matched m WHERE c.command_id=m.command_id;

CREATE INDEX idx_agent_run_commands_question
ON agent_run_commands(question_id, agent_run_id, delivery_status)
WHERE question_id IS NOT NULL;

DROP INDEX IF EXISTS idx_agent_events_attempt_user_messages;
