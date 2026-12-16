-- Settings belong to the instance. NULL explicitly subscribes to all Projects.
-- Deleting the last selected Project must never broaden a subscription.
CREATE TABLE webhook_destinations (
    id BLOB PRIMARY KEY NOT NULL,
    revision BLOB NOT NULL,
    generation INTEGER NOT NULL CHECK (generation > 0),
    name TEXT NOT NULL,
    enabled INTEGER NOT NULL,
    project_ids TEXT CHECK (project_ids IS NULL OR json_array_length(project_ids) > 0),
    events TEXT NOT NULL CHECK (json_array_length(events) > 0),
    origin TEXT NOT NULL,
    has_auth INTEGER NOT NULL,
    sealed BLOB NOT NULL
);
