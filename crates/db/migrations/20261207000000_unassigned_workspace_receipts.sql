-- A Workspace can exist without a Project. Keep the original owner and key.
CREATE TABLE new_remote_mcp_operations (
    id BLOB PRIMARY KEY NOT NULL,
    principal TEXT NOT NULL,
    request_id BLOB NOT NULL,
    project_id BLOB REFERENCES projects(id),
    operation TEXT NOT NULL,
    input_hash TEXT NOT NULL,
    targets TEXT NOT NULL,
    process_instance BLOB NOT NULL,
    status TEXT NOT NULL DEFAULT 'accepted'
        CHECK (status IN ('accepted','running','succeeded','failed','uncertain')),
    result TEXT,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    UNIQUE(principal, request_id)
);
INSERT INTO new_remote_mcp_operations SELECT * FROM remote_mcp_operations;
DROP TABLE remote_mcp_operations;
ALTER TABLE new_remote_mcp_operations RENAME TO remote_mcp_operations;
CREATE INDEX remote_mcp_operations_project ON remote_mcp_operations(project_id, created_at, id);
