-- Optional history evidence for isolated data copies. It is read only by the
-- Kanban history resolver and contains no runnable Workspaces or Integrations.
CREATE TABLE kanban_code_history_imports (
    project_id BLOB PRIMARY KEY REFERENCES projects(id) ON DELETE CASCADE,
    evidence TEXT NOT NULL CHECK (json_valid(evidence))
);
