-- Destructive: applying this migration permanently deletes legacy Project TODO notes.
-- The retired remote MCP writers stored the tool name verbatim as the operation.
-- Create and update receipts can also contain the full note in the result.
DELETE FROM remote_mcp_operations
WHERE operation IN ('create_todo', 'update_todo', 'delete_todo');

DROP TABLE project_todos;
DROP TABLE project_todo_counters;
