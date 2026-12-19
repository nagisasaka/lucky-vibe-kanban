-- Unassigned workspaces keep the existing local lifecycle. Revocation is
-- explicit and must not implicitly grant Main permission to run locally.
CREATE TABLE workspace_assignments (
    workspace_id    BLOB PRIMARY KEY NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    worker_id       BLOB NOT NULL,
    generation      INTEGER NOT NULL CHECK(generation > 0),
    pending         TEXT CHECK(pending IS NULL OR json_valid(pending)),
    last_synced_at  TEXT,
    revoked         INTEGER NOT NULL DEFAULT 0 CHECK(revoked IN (0,1))
);

-- One immutable receipt for the whole final collection. Neither transfer
-- progress nor a list of paths from the initial archive belongs in this DB.
CREATE TABLE workspace_collections (
    id              INTEGER PRIMARY KEY,
    workspace_id    BLOB NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    generation      INTEGER NOT NULL,
    request_id      BLOB NOT NULL,
    tree            TEXT NOT NULL,
    heads           TEXT NOT NULL CHECK(json_valid(heads)),
    completed_at    TEXT NOT NULL DEFAULT (datetime('now','subsec')),
    UNIQUE(workspace_id, generation, request_id)
);

-- A remote process can have stopped while its result is still being collected.
-- The receipt's request_id is the Attempt id. Manifests retain their Run id.
ALTER TABLE agent_run_attempts ADD COLUMN worker_id BLOB;
ALTER TABLE agent_run_attempts ADD COLUMN assignment_generation INTEGER;
ALTER TABLE agent_run_attempts ADD COLUMN remote_terminal TEXT;
ALTER TABLE agent_run_attempts ADD COLUMN collection_error TEXT;
ALTER TABLE sessions ADD COLUMN assignment_generation INTEGER;
CREATE TRIGGER pin_session_location AFTER INSERT ON sessions
WHEN EXISTS(SELECT 1 FROM workspace_assignments WHERE workspace_id=NEW.workspace_id)
BEGIN
    UPDATE sessions SET assignment_generation =
        (SELECT generation FROM workspace_assignments WHERE workspace_id=NEW.workspace_id)
    WHERE id=NEW.id;
END;
