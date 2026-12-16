-- The subscription survives access token expiry, independently of the HTTP
-- connection. A new grant after expiry/revocation gets a fresh job generation.
CREATE TABLE mcp_event_subscriptions (
    id BLOB PRIMARY KEY NOT NULL,
    generation INTEGER NOT NULL,
    member_id TEXT NOT NULL REFERENCES access_members(id) ON DELETE CASCADE,
    auth_revision INTEGER NOT NULL,
    project_id BLOB NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    issue_id BLOB REFERENCES local_issues(id) ON DELETE CASCADE,
    event_name TEXT NOT NULL,
    expires_ns INTEGER NOT NULL,
    encrypted BLOB NOT NULL,
    previous_key BLOB,
    rotate_until_ns INTEGER
);
CREATE INDEX mcp_event_filter ON mcp_event_subscriptions (project_id, event_name, expires_ns);
CREATE INDEX mcp_event_member ON mcp_event_subscriptions (member_id);
CREATE INDEX mcp_event_expiry ON mcp_event_subscriptions (expires_ns);

-- Do not resurrect consent if the same member is later re-enabled.
CREATE TRIGGER mcp_event_member_revoked
AFTER UPDATE OF state, issuer, subject ON access_members
WHEN NEW.state <> 'active' OR OLD.issuer <> NEW.issuer OR OLD.subject <> NEW.subject
BEGIN
    DELETE FROM mcp_event_subscriptions WHERE member_id = OLD.id;
END;
CREATE TRIGGER mcp_event_access_changed
AFTER UPDATE OF revision ON access_settings WHEN NEW.revision <> OLD.revision
BEGIN
    DELETE FROM mcp_event_subscriptions;
END;
CREATE TRIGGER mcp_event_access_removed
AFTER DELETE ON access_settings
BEGIN
    DELETE FROM mcp_event_subscriptions;
END;
CREATE TRIGGER mcp_event_issue_moved
AFTER UPDATE OF project_id ON local_issues WHEN OLD.project_id <> NEW.project_id
BEGIN
    DELETE FROM mcp_event_subscriptions WHERE issue_id = OLD.id;
END;
