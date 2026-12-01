CREATE TABLE pet_images (
    id BLOB PRIMARY KEY NOT NULL,
    mime_type TEXT,
    size_bytes INTEGER,
    hash TEXT NOT NULL,
    legacy_file_path TEXT
);

-- Preserve the IDs in saved Pet preferences. Startup copies only these
-- referenced originals, verifies them, and clears the legacy path.
INSERT INTO pet_images (id, mime_type, size_bytes, hash, legacy_file_path)
SELECT a.id, a.mime_type, a.size_bytes, a.hash, a.file_path
FROM attachments a
WHERE EXISTS (
    SELECT 1
    FROM scratch s, json_each(
        CASE WHEN json_valid(s.payload)
             THEN CASE WHEN json_type(s.payload, '$.data.pet_preferences.pets') = 'array'
                       THEN json_extract(s.payload, '$.data.pet_preferences.pets')
                       ELSE '[]' END
             ELSE '[]' END
    ) pet
    WHERE s.scratch_type = 'UI_PREFERENCES'
      AND replace(lower(CASE WHEN pet.type = 'object'
          THEN json_extract(pet.value, '$.attachmentId') END), '-', '') = lower(hex(a.id))
);
