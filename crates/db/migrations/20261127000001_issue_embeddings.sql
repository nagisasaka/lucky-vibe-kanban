CREATE TABLE issue_embedding_index (
    issue_id BLOB NOT NULL PRIMARY KEY REFERENCES local_issues(id) ON DELETE CASCADE,
    content_hash BLOB NOT NULL CHECK (length(content_hash) = 32),
    model_fingerprint TEXT NOT NULL
) WITHOUT ROWID;

CREATE TABLE issue_embedding_chunks (
    issue_id BLOB NOT NULL REFERENCES issue_embedding_index(issue_id) ON DELETE CASCADE,
    chunk_index INTEGER NOT NULL CHECK (chunk_index >= 0),
    embedding BLOB NOT NULL CHECK (typeof(embedding) = 'blob' AND length(embedding) = 1536),
    PRIMARY KEY (issue_id, chunk_index)
) WITHOUT ROWID;

CREATE TRIGGER issue_embedding_invalidate
AFTER UPDATE OF title, description ON local_issues
WHEN OLD.title IS NOT NEW.title OR OLD.description IS NOT NEW.description
BEGIN
    DELETE FROM issue_embedding_index WHERE issue_id = OLD.id;
END;
