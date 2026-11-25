-- Optional advisory commands, owned by a repository, independent of Git checkouts.
CREATE TABLE repository_validation_settings (
    repo_id BLOB PRIMARY KEY NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    revision TEXT NOT NULL,
    content TEXT
);
