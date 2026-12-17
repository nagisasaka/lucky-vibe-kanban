-- The question ID names the emitting Attempt. Earlier commands can lack
-- an admission snapshot, but must belong to the same Run and Session.
WITH question_commands AS NOT MATERIALIZED (
    SELECT r.session_id, c.question_id, c.agent_run_id, t.id AS run_attempt_id, c.command_id,
           c.delivery_status, c.rowid AS command_row
    FROM agent_run_commands c
    JOIN agent_runs r ON r.id=c.agent_run_id
    JOIN agent_run_attempts t ON t.agent_run_id=r.id
        AND hex(t.id)=upper(replace(substr(c.question_id,1,36),'-',''))
        AND (c.admitted_attempt_id IS NULL OR c.admitted_attempt_id=t.id)
    WHERE c.question_id IS NOT NULL
)
