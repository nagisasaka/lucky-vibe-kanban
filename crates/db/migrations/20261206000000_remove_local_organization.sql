-- Removing the filter is safe only if it did not hide any Projects.
CREATE TEMP TABLE local_organization_migration_guard (
    no_nonlocal_organization INTEGER NOT NULL CHECK (no_nonlocal_organization = 1)
);
INSERT INTO local_organization_migration_guard
SELECT NOT EXISTS (
    SELECT 1 FROM local_project_metadata
    WHERE organization_id IS NOT X'00000000000000000000000000000002'
) AND NOT EXISTS (
    SELECT 1 FROM design_note_projects
    WHERE organization_id IS NOT NULL
      AND organization_id IS NOT X'00000000000000000000000000000002'
);
DROP TABLE local_organization_migration_guard;

DROP TRIGGER design_notes_retain_project;
DROP TRIGGER design_note_requests_retain_project;
DROP TRIGGER design_notes_project_deleted;

ALTER TABLE local_project_metadata DROP COLUMN organization_id;
ALTER TABLE design_note_projects DROP COLUMN organization_id;

CREATE TRIGGER design_notes_retain_project BEFORE INSERT ON design_notes
BEGIN
    INSERT OR IGNORE INTO design_note_projects(id, name)
    SELECT id, name FROM projects WHERE id = NEW.project_id;
END;

CREATE TRIGGER design_note_requests_retain_project BEFORE INSERT ON design_note_requests
BEGIN
    INSERT OR IGNORE INTO design_note_projects(id, name)
    SELECT id, name FROM projects WHERE id = NEW.project_id;
END;

CREATE TRIGGER design_notes_project_deleted BEFORE DELETE ON projects
BEGIN
    UPDATE design_note_projects SET name = OLD.name,
        deleted_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = OLD.id;
END;

UPDATE scratch SET payload = json_remove(payload, '$.data.selected_org_id')
WHERE scratch_type = 'UI_PREFERENCES'
  AND CASE WHEN json_valid(payload) THEN json_type(payload, '$.data.selected_org_id') IS NOT NULL ELSE 0 END;
