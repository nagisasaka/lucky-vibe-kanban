-- A nullable timestamp marks pending imports, including rows predating this
-- migration. Only derived state lives here. Never infer ownership from a Run.
CREATE TABLE manifest_search (
    key INTEGER PRIMARY KEY,
    repository_id BLOB NOT NULL,
    event_id BLOB NOT NULL,
    issue_id BLOB NOT NULL,
    project_id BLOB,
    created_at TEXT,
    workspace_id BLOB NOT NULL,
    source_commit TEXT,
    changed_paths TEXT,
    UNIQUE(repository_id, event_id)
);
CREATE INDEX manifest_search_timeline ON manifest_search(project_id, created_at, repository_id, event_id);
CREATE INDEX manifest_search_issue ON manifest_search(issue_id);
CREATE INDEX manifest_search_pending ON manifest_search(project_id, key) WHERE created_at IS NULL;

CREATE VIRTUAL TABLE manifest_search_fts USING fts5(
    terms, tokenize='ascii', detail=full, content='', contentless_delete=1
);

CREATE TRIGGER manifest_search_drop BEFORE DELETE ON manifest_search
WHEN OLD.created_at IS NOT NULL
BEGIN
    DELETE FROM manifest_search_fts WHERE rowid=OLD.key;
END;

-- The live Issue is joined again at read time. Keep the indexed projection
-- current across import order, Issue deletion and changes of Project.
CREATE TRIGGER manifest_search_owner AFTER INSERT ON manifest_search
BEGIN
    UPDATE manifest_search SET project_id=(SELECT project_id FROM local_issues WHERE id=NEW.issue_id)
    WHERE key=NEW.key;
END;
CREATE TRIGGER manifest_search_issue_insert AFTER INSERT ON local_issues
BEGIN
    UPDATE manifest_search SET project_id=NEW.project_id WHERE issue_id=NEW.id;
END;
CREATE TRIGGER manifest_search_issue_move AFTER UPDATE OF project_id ON local_issues
BEGIN
    UPDATE manifest_search SET project_id=NEW.project_id WHERE issue_id=NEW.id;
END;
CREATE TRIGGER manifest_search_issue_delete AFTER DELETE ON local_issues
BEGIN
    UPDATE manifest_search SET project_id=NULL WHERE issue_id=OLD.id;
END;

CREATE TRIGGER manifest_search_insert AFTER INSERT ON repository_change_manifests
BEGIN
    -- REPLACE does not always fire the implicit source delete trigger.
    DELETE FROM manifest_search WHERE repository_id=NEW.repository_id AND event_id=NEW.id;
    INSERT INTO manifest_search(repository_id,event_id,workspace_id,issue_id)
    SELECT NEW.repository_id,NEW.id,NEW.workspace_id,unhex(json_extract(NEW.payload,'$.task_id'),'-')
    WHERE json_extract(NEW.payload,'$.task_id') IS NOT NULL;
END;
CREATE TRIGGER manifest_search_update AFTER UPDATE ON repository_change_manifests
BEGIN
    DELETE FROM manifest_search WHERE repository_id=OLD.repository_id AND event_id=OLD.id;
    INSERT INTO manifest_search(repository_id,event_id,workspace_id,issue_id)
    SELECT NEW.repository_id,NEW.id,NEW.workspace_id,unhex(json_extract(NEW.payload,'$.task_id'),'-')
    WHERE json_extract(NEW.payload,'$.task_id') IS NOT NULL;
END;
CREATE TRIGGER manifest_search_delete AFTER DELETE ON repository_change_manifests
BEGIN
    DELETE FROM manifest_search WHERE repository_id=OLD.repository_id AND event_id=OLD.id;
END;

-- For a full rebuild clear manifest_search (its trigger clears FTS), repeat
-- this seed in the same transaction, then run the normal startup backfill.
INSERT INTO manifest_search(repository_id,event_id,workspace_id,issue_id)
SELECT repository_id,id,workspace_id,unhex(json_extract(payload,'$.task_id'),'-')
FROM repository_change_manifests WHERE json_extract(payload,'$.task_id') IS NOT NULL;
