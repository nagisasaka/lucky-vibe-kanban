ALTER TABLE issue_versions ADD COLUMN acceptance_criteria TEXT;
ALTER TABLE issue_versions ADD COLUMN acceptance_result TEXT;
ALTER TABLE issue_versions ADD COLUMN acceptance_result_updated_at TEXT;

CREATE TRIGGER issue_search_fts_invalidate_version_selection
AFTER UPDATE OF current_version_id ON local_issues
WHEN OLD.current_version_id IS NOT NEW.current_version_id
BEGIN
    DELETE FROM issue_search_fts
    WHERE rowid = (SELECT key FROM issue_search_keys WHERE issue_id = NEW.id);
END;

CREATE TRIGGER issue_search_fts_invalidate_acceptance
AFTER UPDATE OF acceptance_criteria, acceptance_result ON issue_versions
WHEN (OLD.acceptance_criteria IS NOT NEW.acceptance_criteria
      OR OLD.acceptance_result IS NOT NEW.acceptance_result)
     AND EXISTS (SELECT 1 FROM local_issues WHERE id = NEW.issue_id AND current_version_id = NEW.id)
BEGIN
    DELETE FROM issue_search_fts
    WHERE rowid = (SELECT key FROM issue_search_keys WHERE issue_id = NEW.issue_id);
END;

-- Copy existing chunks and keep the valid index rows and their complete flags.
-- Drop the triggers referring to chunks before replacing the checked table.
DROP TRIGGER issue_embedding_invalidate_title;
DROP TRIGGER issue_embedding_invalidate_specification_selection;
DROP TRIGGER issue_embedding_invalidate_specification_body;
DROP TRIGGER issue_embedding_invalidate_comment_update;
DROP TRIGGER issue_embedding_invalidate_comment_delete;

CREATE TABLE issue_embedding_chunks_new (
    issue_id BLOB NOT NULL REFERENCES issue_embedding_index(issue_id) ON DELETE CASCADE,
    chunk_index INTEGER NOT NULL CHECK (chunk_index >= 0),
    embedding BLOB NOT NULL CHECK (typeof(embedding) = 'blob' AND length(embedding) = 1536),
    source_kind INTEGER NOT NULL DEFAULT 0 CHECK (source_kind BETWEEN 0 AND 3),
    source_id BLOB CHECK (
        (source_kind = 0 AND source_id IS NULL) OR
        (source_kind IN (1, 2, 3) AND source_id IS NOT NULL AND length(source_id) = 16)
    ),
    PRIMARY KEY (issue_id, chunk_index)
) WITHOUT ROWID;

INSERT INTO issue_embedding_chunks_new(issue_id, chunk_index, embedding, source_kind, source_id)
    SELECT issue_id, chunk_index, embedding, source_kind, source_id FROM issue_embedding_chunks;
DROP TABLE issue_embedding_chunks;
ALTER TABLE issue_embedding_chunks_new RENAME TO issue_embedding_chunks;
CREATE INDEX issue_embedding_chunks_by_source ON issue_embedding_chunks(issue_id, source_kind, source_id);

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
    DELETE FROM issue_embedding_chunks WHERE issue_id = NEW.id AND source_kind IN (1, 3);
END;

CREATE TRIGGER issue_embedding_invalidate_specification_body
AFTER UPDATE OF description, acceptance_criteria ON issue_versions
WHEN (OLD.description IS NOT NEW.description OR OLD.acceptance_criteria IS NOT NEW.acceptance_criteria)
     AND EXISTS (SELECT 1 FROM local_issues WHERE id = NEW.issue_id AND current_version_id = NEW.id)
BEGIN
    UPDATE issue_embedding_index SET complete = 0 WHERE issue_id = NEW.issue_id;
    DELETE FROM issue_embedding_chunks WHERE issue_id = NEW.issue_id AND source_kind = 1;
END;

CREATE TRIGGER issue_embedding_invalidate_acceptance_result
AFTER UPDATE OF acceptance_result ON issue_versions
WHEN OLD.acceptance_result IS NOT NEW.acceptance_result
     AND EXISTS (SELECT 1 FROM local_issues WHERE id = NEW.issue_id AND current_version_id = NEW.id)
BEGIN
    UPDATE issue_embedding_index SET complete = 0 WHERE issue_id = NEW.issue_id;
    DELETE FROM issue_embedding_chunks WHERE issue_id = NEW.issue_id AND source_kind = 3;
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
