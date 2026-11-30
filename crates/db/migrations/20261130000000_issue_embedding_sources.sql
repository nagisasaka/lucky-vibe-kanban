-- Keep unchanged documents available to the indexer when one source changes.
-- Search reads only complete, current-fingerprint Issue indices.
ALTER TABLE issue_embedding_index ADD COLUMN complete INTEGER NOT NULL DEFAULT 1 CHECK (complete IN (0, 1));
ALTER TABLE issue_embedding_chunks ADD COLUMN source_kind INTEGER NOT NULL DEFAULT 0 CHECK (source_kind BETWEEN 0 AND 2);
ALTER TABLE issue_embedding_chunks ADD COLUMN source_id BLOB
    CHECK ((source_kind = 0 AND source_id IS NULL) OR
           (source_kind IN (1, 2) AND source_id IS NOT NULL AND length(source_id) = 16));
CREATE INDEX issue_embedding_chunks_by_source ON issue_embedding_chunks(issue_id, source_kind, source_id);

DROP TRIGGER issue_embedding_invalidate;
CREATE TRIGGER issue_embedding_invalidate_title
AFTER UPDATE OF title ON local_issues WHEN OLD.title IS NOT NEW.title
BEGIN
    UPDATE issue_embedding_index SET complete = 0 WHERE issue_id = NEW.id;
    DELETE FROM issue_embedding_chunks WHERE issue_id = NEW.id AND source_kind = 0;
END;

CREATE TRIGGER issue_embedding_invalidate_specification_selection
AFTER UPDATE OF current_version_id ON local_issues WHEN OLD.current_version_id IS NOT NEW.current_version_id
BEGIN
    UPDATE issue_embedding_index SET complete = 0 WHERE issue_id = NEW.id;
    DELETE FROM issue_embedding_chunks WHERE issue_id = NEW.id AND source_kind = 1;
END;

CREATE TRIGGER issue_embedding_invalidate_specification_body
AFTER UPDATE OF description ON issue_versions
WHEN OLD.description IS NOT NEW.description
     AND EXISTS (SELECT 1 FROM local_issues WHERE id = NEW.issue_id AND current_version_id = NEW.id)
BEGIN
    UPDATE issue_embedding_index SET complete = 0 WHERE issue_id = NEW.issue_id;
    DELETE FROM issue_embedding_chunks WHERE issue_id = NEW.issue_id AND source_kind = 1;
END;

CREATE TRIGGER issue_embedding_invalidate_comment_insert
AFTER INSERT ON local_issue_comments
BEGIN
    UPDATE issue_embedding_index SET complete = 0 WHERE issue_id = NEW.issue_id;
END;

CREATE TRIGGER issue_embedding_invalidate_comment_update
AFTER UPDATE OF id, issue_id, message ON local_issue_comments
WHEN OLD.id IS NOT NEW.id OR OLD.issue_id IS NOT NEW.issue_id OR OLD.message IS NOT NEW.message
BEGIN
    UPDATE issue_embedding_index SET complete = 0 WHERE issue_id IN (OLD.issue_id, NEW.issue_id);
    DELETE FROM issue_embedding_chunks WHERE issue_id = OLD.issue_id AND source_kind = 2 AND source_id = OLD.id;
END;

CREATE TRIGGER issue_embedding_invalidate_comment_delete
AFTER DELETE ON local_issue_comments
BEGIN
    UPDATE issue_embedding_index SET complete = 0 WHERE issue_id = OLD.issue_id;
    DELETE FROM issue_embedding_chunks WHERE issue_id = OLD.issue_id AND source_kind = 2 AND source_id = OLD.id;
END;
