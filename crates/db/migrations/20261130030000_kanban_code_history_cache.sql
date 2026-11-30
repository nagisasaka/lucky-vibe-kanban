-- Rebuildable, fixed-Git-object facts for Kanban code relationships.
-- Aggregated relationships and active selection state do not live here.
CREATE TABLE kanban_code_comparisons (
    repository_id BLOB NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    policy INTEGER NOT NULL,
    base_commit TEXT NOT NULL,
    source_commit TEXT NOT NULL,
    payload TEXT NOT NULL CHECK(json_valid(payload)),
    PRIMARY KEY (repository_id, policy, base_commit, source_commit)
);
CREATE TABLE kanban_code_blame (
    repository_id BLOB NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    policy INTEGER NOT NULL,
    base_commit TEXT NOT NULL,
    path TEXT NOT NULL,
    first_line INTEGER NOT NULL CHECK(first_line > 0),
    after_line INTEGER NOT NULL CHECK(after_line > first_line),
    payload TEXT NOT NULL CHECK(json_valid(payload)),
    PRIMARY KEY (repository_id, policy, base_commit, path, first_line, after_line)
);
