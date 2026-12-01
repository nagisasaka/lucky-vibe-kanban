-- Destructive: applying this migration permanently deletes legacy Project TODO notes.
DROP TABLE project_todos;
DROP TABLE project_todo_counters;
