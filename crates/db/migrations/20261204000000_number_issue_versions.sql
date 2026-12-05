-- Retain all version IDs and keep the adopted version current.
CREATE TEMP TABLE issue_version_migration_guard (valid INTEGER CHECK (valid = 1));
INSERT INTO issue_version_migration_guard
SELECT NOT EXISTS (
    SELECT 1 FROM local_issues i
    LEFT JOIN issue_versions v ON v.id = i.current_version_id AND v.issue_id = i.id
    WHERE v.id IS NULL OR v.description IS NOT i.description
);
DROP TABLE issue_version_migration_guard;

ALTER TABLE issue_versions ADD COLUMN version_number INTEGER NOT NULL DEFAULT 1
    CHECK (typeof(version_number) = 'integer' AND version_number > 0);
WITH numbered AS MATERIALIZED (
    SELECT v.id, row_number() OVER (
        PARTITION BY v.issue_id ORDER BY v.id = i.current_version_id, v.rowid
    ) AS number
    FROM issue_versions v JOIN local_issues i ON i.id = v.issue_id
)
UPDATE issue_versions SET version_number = (SELECT number FROM numbered WHERE id = issue_versions.id);

CREATE UNIQUE INDEX issue_versions_number ON issue_versions(issue_id, version_number);
DROP INDEX issue_versions_issue;
DROP TRIGGER issue_initial_version;
DROP TRIGGER issue_current_version_owner;
ALTER TABLE issue_versions DROP COLUMN name;
ALTER TABLE local_issues DROP COLUMN current_version_revision;

CREATE TRIGGER issue_initial_version AFTER INSERT ON local_issues
BEGIN
    INSERT INTO issue_versions(id, issue_id, version_number, description)
    VALUES(randomblob(16), NEW.id, 1, NEW.description);
    UPDATE local_issues SET current_version_id = (
        SELECT id FROM issue_versions WHERE issue_id = NEW.id AND version_number = 1
    ) WHERE id = NEW.id;
END;

CREATE TRIGGER issue_current_version_owner BEFORE UPDATE OF current_version_id ON local_issues
WHEN NEW.current_version_id IS NOT (
    SELECT id FROM issue_versions WHERE issue_id = NEW.id ORDER BY version_number DESC LIMIT 1
) OR NEW.current_version_id IS NULL
BEGIN SELECT RAISE(ABORT, 'Current version must be the highest numbered version of this Issue'); END;
