-- Notification admission happens in the worker after the source commits.
DROP TRIGGER web_push_question;
DROP TRIGGER web_push_async_questions;
DROP TRIGGER web_push_started;
DROP TRIGGER web_push_terminal;

CREATE TABLE web_push_projection (
    singleton INTEGER PRIMARY KEY CHECK(singleton=1),
    enabled_after REAL NOT NULL
);
INSERT INTO web_push_projection VALUES(1,unixepoch('subsec'));

-- Re-enabling an event must never admit work from before this opt-in. A
-- renewal keeps the original registration boundary and unaffected options.
ALTER TABLE web_push_subscriptions ADD COLUMN enabled_after REAL NOT NULL DEFAULT 0;
ALTER TABLE web_push_subscriptions ADD COLUMN event_opt_in TEXT NOT NULL DEFAULT '{}';

CREATE TRIGGER web_push_subscription_registered AFTER INSERT ON web_push_subscriptions
BEGIN
    UPDATE web_push_subscriptions SET enabled_after=unixepoch('subsec') WHERE id=NEW.id;
END;

CREATE TRIGGER web_push_subscription_opt_in AFTER UPDATE OF event_mask ON web_push_subscriptions
WHEN NEW.event_mask & ~OLD.event_mask != 0
BEGIN
    UPDATE web_push_subscriptions
    SET event_opt_in=json_patch(OLD.event_opt_in, (
        SELECT json_group_object(bit,unixepoch('subsec'))
        FROM (SELECT 1 AS bit UNION ALL SELECT 2 UNION ALL SELECT 4 UNION ALL SELECT 8
              UNION ALL SELECT 16 UNION ALL SELECT 32 UNION ALL SELECT 64)
        WHERE bit & NEW.event_mask & ~OLD.event_mask != 0
    ))
    WHERE id=NEW.id;
END;

-- Date range reads use the same timestamp conversion for SQLx's RFC 3339
-- timestamps and SQLite's datetime defaults.
CREATE INDEX idx_agent_events_created_epoch ON agent_events(unixepoch(created_at,'subsec'));
CREATE INDEX idx_agent_process_registry_started_epoch ON agent_process_registry(unixepoch(process_started_at,'subsec'))
    WHERE process_started_at IS NOT NULL;
CREATE INDEX idx_agent_run_attempts_finished_epoch ON agent_run_attempts(unixepoch(finished_at,'subsec'))
    WHERE finished_at IS NOT NULL;
