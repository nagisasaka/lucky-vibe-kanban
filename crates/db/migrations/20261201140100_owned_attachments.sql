-- Pet references have already been copied into their dedicated table. Old
-- attachment metadata is retired; SQL never changes the old shared cache.
DROP TABLE issue_attachments;
DROP TABLE project_attachments;
DROP TABLE workspace_attachments;
DROP TABLE attachments;

CREATE TABLE attachments (
    sequence INTEGER PRIMARY KEY AUTOINCREMENT,
    id BLOB NOT NULL UNIQUE,
    issue_id BLOB REFERENCES local_issues(id) ON DELETE CASCADE,
    workspace_id BLOB REFERENCES workspaces(id) ON DELETE CASCADE,
    chat_workspace_id BLOB REFERENCES workspaces(id) ON DELETE SET NULL,
    file_path TEXT NOT NULL UNIQUE,
    original_name TEXT NOT NULL,
    mime_type TEXT,
    size_bytes INTEGER NOT NULL,
    hash TEXT NOT NULL,
    created_at TEXT NOT NULL DEFAULT (datetime('now','subsec')),
    updated_at TEXT NOT NULL DEFAULT (datetime('now','subsec')),
    deleted_at TEXT,
    CHECK ((issue_id IS NULL) <> (workspace_id IS NULL)),
    CHECK (chat_workspace_id IS NULL OR issue_id IS NOT NULL)
);
CREATE INDEX idx_attachments_issue ON attachments(issue_id, sequence);
CREATE INDEX idx_attachments_workspace ON attachments(workspace_id, sequence);

CREATE TRIGGER attachment_owner_immutable
BEFORE UPDATE OF issue_id, workspace_id ON attachments
WHEN OLD.issue_id IS NOT NEW.issue_id OR OLD.workspace_id IS NOT NEW.workspace_id
BEGIN
    SELECT RAISE(ABORT, 'attachment owner cannot change');
END;

-- One watermark per Issue per Workspace for history. Chat uploads record their
-- own Workspace on the attachment. Only bulk Run placement advances the watermark.
CREATE TABLE workspace_attachment_history (
    workspace_id BLOB NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    issue_id BLOB NOT NULL,
    project_id BLOB NOT NULL,
    through_sequence INTEGER NOT NULL,
    PRIMARY KEY (workspace_id, issue_id)
);
CREATE TRIGGER attachment_project_boundary
BEFORE INSERT ON local_workspace_links
WHEN EXISTS (
    SELECT 1 FROM workspace_attachment_history
    WHERE workspace_id = NEW.workspace_id AND project_id <> NEW.project_id
)
BEGIN
    SELECT RAISE(ABORT, 'Workspace contains attachments from another Project');
END;
CREATE TRIGGER attachment_project_boundary_update
BEFORE UPDATE OF workspace_id, project_id ON local_workspace_links
WHEN EXISTS (
    SELECT 1 FROM workspace_attachment_history
    WHERE workspace_id = NEW.workspace_id AND project_id <> NEW.project_id
)
BEGIN
    SELECT RAISE(ABORT, 'Workspace contains attachments from another Project');
END;

-- Filesystem cleanup follows a committed archive/deletion. The queue retains
-- failed work even after owners and their metadata have been deleted.
CREATE TABLE attachment_cleanup (
    id BLOB PRIMARY KEY NOT NULL,
    issue_id BLOB,
    workspace_id BLOB,
    file_path TEXT NOT NULL,
    CHECK ((issue_id IS NULL) <> (workspace_id IS NULL))
);
CREATE INDEX idx_attachment_cleanup_issue ON attachment_cleanup(issue_id);
CREATE INDEX idx_attachment_cleanup_workspace ON attachment_cleanup(workspace_id);
CREATE TRIGGER attachment_cleanup_on_delete AFTER DELETE ON attachments
WHEN OLD.deleted_at IS NULL
BEGIN
    INSERT INTO attachment_cleanup (id, issue_id, workspace_id, file_path)
    VALUES (OLD.id, OLD.issue_id, OLD.workspace_id, OLD.file_path);
END;
CREATE TRIGGER attachment_cleanup_on_archive AFTER UPDATE OF deleted_at ON attachments
WHEN OLD.deleted_at IS NULL AND NEW.deleted_at IS NOT NULL
BEGIN
    INSERT INTO attachment_cleanup (id, issue_id, workspace_id, file_path)
    VALUES (OLD.id, OLD.issue_id, OLD.workspace_id, OLD.file_path);
END;

UPDATE scratch
SET payload = json_remove(payload, '$.data.attachments')
WHERE scratch_type = 'DRAFT_WORKSPACE' AND json_valid(payload);
