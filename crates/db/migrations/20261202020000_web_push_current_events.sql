DROP TRIGGER web_push_question;
DROP TRIGGER web_push_terminal;

-- Move the child first. Its foreign key follows the old parent on rename,
-- so dropping the old tables cannot cascade into the copied outbox.
ALTER TABLE web_push_deliveries RENAME TO web_push_deliveries_old;
ALTER TABLE web_push_subscriptions RENAME TO web_push_subscriptions_old;

CREATE TABLE web_push_subscriptions (
    id BLOB PRIMARY KEY,
    owner BLOB NOT NULL,
    project_id BLOB NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    endpoint_hash TEXT NOT NULL,
    sealed BLOB NOT NULL,
    created_at INTEGER NOT NULL DEFAULT (unixepoch()),
    event_mask INTEGER NOT NULL DEFAULT 127 CHECK(event_mask BETWEEN 0 AND 127),
    UNIQUE(endpoint_hash, project_id)
);
CREATE TABLE web_push_deliveries (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    subscription_id BLOB NOT NULL REFERENCES web_push_subscriptions(id) ON DELETE CASCADE,
    event_key TEXT NOT NULL,
    agent_run_id BLOB NOT NULL REFERENCES agent_runs(id) ON DELETE CASCADE,
    attempt_id BLOB,
    reference_id TEXT,
    kind TEXT NOT NULL,
    tries INTEGER NOT NULL DEFAULT 0,
    next_at INTEGER NOT NULL DEFAULT (unixepoch()),
    created_at INTEGER NOT NULL DEFAULT (unixepoch()),
    finished INTEGER NOT NULL DEFAULT 0,
    UNIQUE(subscription_id, event_key)
);
INSERT INTO web_push_subscriptions(id,owner,project_id,endpoint_hash,sealed,created_at,event_mask)
SELECT id,owner,project_id,endpoint_hash,sealed,created_at,event_mask | 96
FROM web_push_subscriptions_old;
INSERT INTO web_push_deliveries(id,subscription_id,event_key,agent_run_id,attempt_id,reference_id,kind,tries,next_at,created_at,finished)
SELECT id,subscription_id,event_key,agent_run_id,attempt_id,reference_id,kind,tries,next_at,created_at,finished
FROM web_push_deliveries_old;
-- The old trigger used the blocking class for all native input requests.
-- Reclassify only pending deliveries using the original request that won
-- admission. Keep the dispatch receipt and deduplication key unchanged.
UPDATE web_push_deliveries AS delivery
SET kind='async_input_requested'
WHERE delivery.kind='input_requested' AND delivery.finished=0
  AND (
      SELECT json_type(event.event_envelope,'$.payload.data.provider_metadata.params.isBlocking')
      FROM agent_events AS event
      WHERE event.agent_run_id=delivery.agent_run_id
        AND event.run_attempt_id=delivery.attempt_id
        AND json_extract(event.event_envelope,'$.payload.type')='input_requested'
        AND json_extract(event.event_envelope,'$.payload.data.input_id')=delivery.reference_id
      ORDER BY event.sequence
      LIMIT 1
  )='false';
-- Delivery IDs are browser notification tags. Preserve the high-water mark
-- even when the highest numbered job was pruned or the old outbox is empty.
INSERT INTO sqlite_sequence(name,seq)
SELECT 'web_push_deliveries',seq FROM sqlite_sequence
WHERE name='web_push_deliveries_old'
  AND NOT EXISTS(SELECT 1 FROM sqlite_sequence WHERE name='web_push_deliveries');
UPDATE sqlite_sequence SET seq=max(seq,coalesce(
    (SELECT seq FROM sqlite_sequence WHERE name='web_push_deliveries_old'),0))
WHERE name='web_push_deliveries';
DROP TABLE web_push_deliveries_old;
DROP TABLE web_push_subscriptions_old;
CREATE INDEX web_push_due ON web_push_deliveries(finished, next_at);

-- Keep a public-key marker even after the last device unsubscribes.
CREATE TABLE web_push_managed_key (
    singleton INTEGER PRIMARY KEY CHECK(singleton=1),
    public_key TEXT NOT NULL
);

CREATE TRIGGER web_push_question AFTER INSERT ON agent_events
WHEN json_extract(NEW.event_envelope,'$.payload.type') IN ('input_requested','approval_requested')
BEGIN
    INSERT OR IGNORE INTO web_push_deliveries(subscription_id,event_key,agent_run_id,attempt_id,reference_id,kind)
    SELECT s.id, 'control:' || hex(NEW.run_attempt_id) || ':' || json_extract(NEW.event_envelope,'$.payload.type') || ':' || COALESCE(json_extract(NEW.event_envelope,'$.payload.data.input_id'),json_extract(NEW.event_envelope,'$.payload.data.approval_id')), r.id, NEW.run_attempt_id,
        COALESCE(json_extract(NEW.event_envelope,'$.payload.data.input_id'),json_extract(NEW.event_envelope,'$.payload.data.approval_id')),
        CASE
            WHEN json_extract(NEW.event_envelope,'$.payload.type')='input_requested'
             AND json_type(NEW.event_envelope,'$.payload.data.provider_metadata.params.isBlocking')='false'
            THEN 'async_input_requested'
            ELSE json_extract(NEW.event_envelope,'$.payload.type')
        END
    FROM agent_runs r JOIN local_workspace_links l ON l.workspace_id=r.workspace_id
    JOIN web_push_subscriptions s ON s.project_id=l.project_id
    WHERE r.id=NEW.agent_run_id
      AND (s.event_mask & CASE
          WHEN json_extract(NEW.event_envelope,'$.payload.type')='approval_requested' THEN 2
          WHEN json_type(NEW.event_envelope,'$.payload.data.provider_metadata.params.isBlocking')='false' THEN 64
          ELSE 1 END) != 0;
END;

-- One notification per canonical question batch. Individual answers still
-- use the existing attempt:message:index identity in the question service.
CREATE TRIGGER web_push_async_questions AFTER INSERT ON agent_events
WHEN json_extract(NEW.event_envelope,'$.payload.type')='provider_extension'
 AND json_extract(NEW.event_envelope,'$.payload.data.provider_namespace')='codex'
 AND json_extract(NEW.event_envelope,'$.payload.data.provider_event')='async_questions'
 AND json_extract(NEW.event_envelope,'$.payload.data.payload.schema_version')=1
 AND json_type(NEW.event_envelope,'$.payload.data.payload.message_id')='text'
 AND json_type(NEW.event_envelope,'$.payload.data.payload.questions')='array'
 AND json_array_length(NEW.event_envelope,'$.payload.data.payload.questions')>0
BEGIN
    INSERT OR IGNORE INTO web_push_deliveries(subscription_id,event_key,agent_run_id,attempt_id,reference_id,kind)
    SELECT s.id, 'async:' || hex(NEW.run_attempt_id) || ':' || json_extract(NEW.event_envelope,'$.payload.data.payload.message_id'),
        r.id, NEW.run_attempt_id, json_extract(NEW.event_envelope,'$.payload.data.payload.message_id'), 'async_questions'
    FROM agent_runs r JOIN local_workspace_links l ON l.workspace_id=r.workspace_id
    JOIN web_push_subscriptions s ON s.project_id=l.project_id
    WHERE r.id=NEW.agent_run_id AND (s.event_mask & 64)!=0;
END;

-- The process registry records the actual provider start, including a run
-- which starts and finishes within one projection batch.
CREATE TRIGGER web_push_started AFTER UPDATE OF process_started_at ON agent_process_registry
WHEN OLD.process_started_at IS NULL AND NEW.process_started_at IS NOT NULL
BEGIN
    INSERT OR IGNORE INTO web_push_deliveries(subscription_id,event_key,agent_run_id,attempt_id,kind)
    SELECT s.id, 'started:' || hex(r.id), r.id, a.id, 'started'
    FROM agent_run_attempts a JOIN agent_runs r ON r.id=a.agent_run_id
    JOIN local_workspace_links l ON l.workspace_id=r.workspace_id
    JOIN web_push_subscriptions s ON s.project_id=l.project_id
    WHERE a.id=NEW.run_attempt_id AND (s.event_mask & 32)!=0
      AND NOT EXISTS (
          SELECT 1 FROM agent_run_attempts other
          JOIN agent_process_registry p ON p.run_attempt_id=other.id
          WHERE other.agent_run_id=r.id AND other.id<>a.id AND p.process_started_at IS NOT NULL
      );
END;

CREATE TRIGGER web_push_terminal AFTER UPDATE OF status ON agent_runs
WHEN NEW.status != OLD.status
 AND NEW.status IN ('succeeded','failed','cancelled','crashed','audit_failed')
BEGIN
    INSERT OR IGNORE INTO web_push_deliveries(subscription_id,event_key,agent_run_id,attempt_id,kind)
    SELECT s.id, 'terminal:' || hex(NEW.id) || ':' || COALESCE(hex((SELECT id FROM agent_run_attempts WHERE agent_run_id=NEW.id ORDER BY attempt_number DESC LIMIT 1)),''),
        NEW.id, (SELECT id FROM agent_run_attempts WHERE agent_run_id=NEW.id ORDER BY attempt_number DESC LIMIT 1), NEW.status
    FROM local_workspace_links l JOIN web_push_subscriptions s ON s.project_id=l.project_id
    WHERE l.workspace_id=NEW.workspace_id
      AND (s.event_mask & CASE NEW.status WHEN 'succeeded' THEN 4 WHEN 'cancelled' THEN 16 ELSE 8 END) != 0;
END;
