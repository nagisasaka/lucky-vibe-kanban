-- Old receipts do not prove an Attempt or event identity. Leave them intact.
ALTER TABLE agent_run_commands ADD COLUMN admitted_attempt_id BLOB;
ALTER TABLE agent_run_commands ADD COLUMN target_event_id BLOB;
ALTER TABLE agent_run_commands ADD COLUMN retry_of BLOB;
ALTER TABLE agent_run_commands ADD COLUMN failure_kind TEXT;

-- Admission under BEGIN IMMEDIATE now checks both native control kinds against
-- the current event and the previous delivery, including explicit retries.
DROP TRIGGER IF EXISTS agent_input_still_pending;
