DROP TRIGGER runtime_boundary_on_workspace_link;
DROP TRIGGER runtime_boundary_on_workspace_relink;
DROP TRIGGER web_push_subscription_registered;
DROP TRIGGER web_push_subscription_opt_in;
DROP VIEW web_push_current_project_boundaries;
DROP VIEW agent_runtime_current_tick_sources;

ALTER TABLE local_workspace_links DROP COLUMN runtime_link_boundary;
ALTER TABLE web_push_subscriptions DROP COLUMN registration_boundary;
ALTER TABLE web_push_subscriptions DROP COLUMN event_opt_in;

DROP INDEX idx_agent_events_created_epoch;
DROP INDEX idx_agent_process_registry_started_epoch;
DROP INDEX idx_agent_run_attempts_finished_epoch;
DROP TABLE web_push_projection;
DROP TABLE web_push_deliveries;

CREATE INDEX web_push_subscriptions_project ON web_push_subscriptions(project_id);

CREATE TABLE web_push_settings (
    singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
    subject TEXT
);
