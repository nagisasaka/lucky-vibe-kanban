-- Apply after LOCAL-516 (20261126010000), which recreates the explicit
-- workflow_attempts(workflow_id) index while rebuilding that table.
-- These non-UNIQUE indexes duplicate the complete key, collation and sort
-- order of retained non-partial UNIQUE indexes. Keep all constraints intact.
-- migration_state belongs to the separate legacy-schema retirement.
DROP INDEX idx_agent_provider_sessions_session_id;
-- Retained: idx_agent_provider_sessions_session (session_id).
DROP INDEX idx_agent_turns_agent_run_id;
-- Retained: sqlite_autoindex_agent_turns_2 (agent_run_id).
DROP INDEX idx_eprs_process_repo;
-- Retained: sqlite_autoindex_execution_process_repo_states_2
--           (execution_process_id, repo_id).
DROP INDEX idx_workflow_attempts_workflow_id;
-- Retained: sqlite_autoindex_workflow_attempts_2 (workflow_id).
DROP INDEX idx_workspace_repos_lookup;
-- Retained: sqlite_autoindex_workspace_repos_2 (workspace_id, repo_id).
