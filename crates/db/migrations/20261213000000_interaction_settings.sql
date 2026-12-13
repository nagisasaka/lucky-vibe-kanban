-- Only explicit overrides are stored. Empty strings suppress the bundled text.
CREATE TABLE interaction_settings (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    revision INTEGER NOT NULL,
    settings TEXT NOT NULL
);
