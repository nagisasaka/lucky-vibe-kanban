DROP TABLE repository_coding_runs;
ALTER TABLE agent_run_attempts ADD COLUMN source_start TEXT CHECK (source_start IS NULL OR json_valid(source_start));

-- An idle scope used to default to pending_changes. Use the current default
-- without rewriting any documentation settings or maintenance ownership.
UPDATE repository_wiki_state
SET payload = json_remove(payload, '$.active_sync_scope')
WHERE json_extract(payload, '$.active_sync_scope.type') = 'pending_changes'
  AND json_extract(payload, '$.active_run_id') IS NULL
  AND json_extract(payload, '$.maintenance_workspace_id') IS NULL
  AND json_extract(payload, '$.active_sync_input_digest') IS NULL
  AND json_extract(payload, '$.active_source_commit') IS NULL
  AND json_extract(payload, '$.error') IS NULL
  AND json_extract(payload, '$.file_operation') IS NULL;
