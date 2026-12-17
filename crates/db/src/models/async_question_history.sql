-- UI/MCP reads and writer-locked admission must see the same predecessor.
, history AS (
    SELECT q.id AS question, max(c.command_row) AS latest,
           max(c.delivery_status!='failed') AS busy,
           max(a.delivery_attempts>0 OR a.failure_kind IS 'unconfirmed') AS uncertain
    FROM pending_async_questions q JOIN question_commands c
      ON c.question_id=q.id AND c.run_attempt_id=q.run_attempt_id
    JOIN agent_run_commands a ON a.rowid=c.command_row GROUP BY q.id
)
