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
