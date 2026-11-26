CREATE TABLE issue_search_keys (
    key INTEGER PRIMARY KEY AUTOINCREMENT,
    issue_id BLOB NOT NULL UNIQUE REFERENCES local_issues(id) ON DELETE CASCADE
);

INSERT INTO issue_search_keys(issue_id) SELECT id FROM local_issues;

CREATE VIRTUAL TABLE issue_search_fts USING fts5(
    title, description, tokenize='ascii', detail=full, content='', contentless_delete=1
);

CREATE TRIGGER issue_search_key_insert AFTER INSERT ON local_issues
BEGIN
    INSERT INTO issue_search_keys(issue_id) VALUES (NEW.id);
END;

CREATE TRIGGER issue_search_fts_invalidate AFTER UPDATE OF title, description ON local_issues
WHEN OLD.title IS NOT NEW.title OR OLD.description IS NOT NEW.description
BEGIN
    DELETE FROM issue_search_fts
    WHERE rowid = (SELECT key FROM issue_search_keys WHERE issue_id = OLD.id);
END;

-- Runs during the foreign-key cascade while the explicit key is still known.
CREATE TRIGGER issue_search_fts_delete BEFORE DELETE ON issue_search_keys
BEGIN
    DELETE FROM issue_search_fts WHERE rowid = OLD.key;
END;
