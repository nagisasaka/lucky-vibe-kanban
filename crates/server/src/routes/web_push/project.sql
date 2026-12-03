-- Rebuild pending work from committed sources within the existing one-hour
-- outbox admission window. Receipts live for seven days, beyond this scan.
WITH bounds AS (
    SELECT enabled_after, unixepoch('subsec')-3600 AS since
    FROM web_push_projection WHERE singleton=1
),
recent_events AS MATERIALIZED (
    SELECT e.agent_run_id AS run_id, e.run_attempt_id AS attempt_id, e.rowid AS source_order,
        unixepoch(e.created_at,'subsec') AS observed_at,
        json_extract(e.event_envelope,'$.payload.type') AS event_type,
        CASE WHEN json_type(e.event_envelope,'$.payload.data')='object'
             THEN json_extract(e.event_envelope,'$.payload.data') ELSE '{}' END AS data
    FROM bounds b CROSS JOIN agent_events e
    WHERE unixepoch(e.created_at,'subsec')>b.since
      AND json_valid(e.event_envelope)
),
questions AS (
    SELECT run_id,attempt_id,observed_at,source_order,
        CASE event_type
            WHEN 'input_requested' THEN
                CASE WHEN json_type(data,'$.provider_metadata.params.isBlocking')='false'
                     THEN 'async_input_requested' ELSE 'input_requested' END
            WHEN 'approval_requested' THEN 'approval_requested'
            ELSE 'async_questions'
        END AS kind,
        CASE event_type
            WHEN 'input_requested' THEN json_extract(data,'$.input_id')
            WHEN 'approval_requested' THEN json_extract(data,'$.approval_id')
            ELSE json_extract(data,'$.payload.message_id')
        END AS reference_id,
        CASE WHEN event_type='provider_extension' THEN 'async:' || hex(attempt_id) || ':'
             ELSE 'control:' || hex(attempt_id) || ':' || event_type || ':' END AS key_prefix
    FROM recent_events
    WHERE event_type IN ('input_requested','approval_requested')
       OR (event_type='provider_extension'
           AND json_extract(data,'$.provider_namespace')='codex'
           AND json_extract(data,'$.provider_event')='async_questions'
           AND json_extract(data,'$.payload.schema_version')=1
           AND json_type(data,'$.payload.message_id')='text'
           AND json_type(data,'$.payload.questions')='array'
           AND json_array_length(data,'$.payload.questions')>0)
),
sources AS (
    SELECT run_id,attempt_id,kind,reference_id,key_prefix || reference_id AS event_key,
        min(observed_at) AS observed_at,min(source_order) AS source_order
    FROM questions
    WHERE reference_id IS NOT NULL
    GROUP BY run_id,attempt_id,kind,event_key
    UNION ALL
    SELECT a.agent_run_id,a.id,'started',NULL,'started:' || hex(a.agent_run_id),
        unixepoch(p.process_started_at,'subsec'),0
    FROM bounds b CROSS JOIN agent_process_registry p JOIN agent_run_attempts a ON a.id=p.run_attempt_id
    WHERE p.process_started_at IS NOT NULL AND unixepoch(p.process_started_at,'subsec')>b.since
      AND NOT EXISTS (
          SELECT 1 FROM agent_run_attempts earlier
          JOIN agent_process_registry observed ON observed.run_attempt_id=earlier.id
          WHERE earlier.agent_run_id=a.agent_run_id AND earlier.attempt_number<a.attempt_number
            AND observed.process_started_at IS NOT NULL
      )
    UNION ALL
    SELECT a.agent_run_id,a.id,r.status,NULL,'terminal:' || hex(r.id) || ':' || hex(a.id),
        unixepoch(a.finished_at,'subsec'),0
    FROM bounds b CROSS JOIN agent_run_attempts a CROSS JOIN agent_runs r ON r.id=a.agent_run_id
    WHERE a.finished_at IS NOT NULL AND unixepoch(a.finished_at,'subsec')>b.since
      AND r.status IN ('succeeded','failed','cancelled','crashed','audit_failed')
      AND a.id=(SELECT id FROM agent_run_attempts WHERE agent_run_id=r.id ORDER BY attempt_number DESC LIMIT 1)
),
classified AS (
    SELECT *, CASE kind
        WHEN 'input_requested' THEN 1 WHEN 'approval_requested' THEN 2 WHEN 'succeeded' THEN 4
        WHEN 'cancelled' THEN 16 WHEN 'started' THEN 32 WHEN 'async_questions' THEN 64
        WHEN 'async_input_requested' THEN 64 ELSE 8 END AS bit
    FROM sources
)
SELECT s.id AS subscription_id,e.event_key,e.run_id,e.attempt_id,e.reference_id,e.kind,
    CAST(e.observed_at AS INTEGER) AS created_at
FROM bounds b CROSS JOIN classified e JOIN agent_runs r ON r.id=e.run_id
JOIN local_workspace_links l ON l.workspace_id=r.workspace_id
JOIN web_push_subscriptions s ON s.project_id=l.project_id
WHERE e.observed_at>b.enabled_after
  AND s.event_mask & e.bit != 0
  AND e.observed_at > max(s.enabled_after,coalesce(json_extract(s.event_opt_in,'$."' || e.bit || '"'),0),
      unixepoch(l.updated_at,'subsec'))
  AND NOT EXISTS (
      SELECT 1 FROM web_push_deliveries d WHERE d.subscription_id=s.id AND d.event_key=e.event_key
  )
-- Preserve committed event order at the same millisecond, between start
-- and completion from that same batch.
ORDER BY e.observed_at,
    CASE WHEN e.kind='started' THEN 0 WHEN e.source_order!=0 THEN 1 ELSE 2 END,
    e.source_order,e.event_key,s.id
LIMIT 128;
