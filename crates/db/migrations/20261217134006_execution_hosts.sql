-- Instance-wide enrollment only. Connections, bearer credentials and observations
-- are deliberately process-local.
CREATE TABLE worker_enrollment_tokens (
    digest BLOB PRIMARY KEY NOT NULL,
    display_name TEXT NOT NULL,
    expires_at INTEGER NOT NULL
);
CREATE TABLE execution_hosts (
    id BLOB PRIMARY KEY NOT NULL,
    display_name TEXT NOT NULL,
    public_key BLOB NOT NULL UNIQUE,
    registered_at TEXT NOT NULL,
    revoked_at TEXT
);
