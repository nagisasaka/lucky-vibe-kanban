-- Only remove the repository setting. Existing process actions and logs remain readable.
ALTER TABLE repos DROP COLUMN cleanup_script;
