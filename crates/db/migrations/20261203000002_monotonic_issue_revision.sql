-- The existing millisecond clock never moves backwards on an Issue write.
-- Project transfer can store RFC 3339 leap seconds that SQLite cannot parse.
-- Advance them through the following second. Unrepresentable values fail
-- the writer's NOT NULL constraint instead of silently resetting its revision.
CREATE VIEW local_issue_next_revision AS
SELECT id, strftime('%Y-%m-%d %H:%M:%f', MAX(
    julianday('now'),
    COALESCE(julianday(updated_at), CASE WHEN instr(updated_at, ':60') > 0 THEN
        julianday(replace(updated_at, ':60', ':59'), '+1 second')
    END) + 0.001 / 86400.0
)) AS next_updated_at
FROM local_issues;
