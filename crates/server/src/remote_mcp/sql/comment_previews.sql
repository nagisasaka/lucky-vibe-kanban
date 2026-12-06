SELECT id, author_id, parent_id, reviewer_label, recorded_principal,
       target_revision, created_at, updated_at,
       CASE WHEN length(CAST(message AS BLOB)) <= 32768 THEN message END AS message
FROM local_issue_comments
WHERE issue_id = ? AND (? IS NULL OR (created_at, id) > (?, ?))
ORDER BY created_at, id LIMIT ?
