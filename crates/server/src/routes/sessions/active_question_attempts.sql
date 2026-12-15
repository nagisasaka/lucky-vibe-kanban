-- Interactive views include questions only while both the Run and Attempt are active.
, question_attempts AS (
    SELECT a.id,a.agent_run_id FROM question_runs r JOIN agent_run_attempts a ON a.agent_run_id=r.id
    WHERE r.status IN ('pending','starting','running','awaiting_input','awaiting_approval')
      AND a.status IN ('pending','starting','running','awaiting_input','awaiting_approval')
      AND NOT EXISTS(SELECT 1 FROM agent_run_attempts newer
                     WHERE newer.agent_run_id=r.id AND newer.attempt_number>a.attempt_number)
)
