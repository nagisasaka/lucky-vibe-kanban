WITH candidates AS MATERIALIZED (
          SELECT e.rowid AS event_rowid, e.agent_run_id, e.run_attempt_id,
            e.event_envelope, r.workspace_id, r.session_id, r.provider_id, i.simple_id
          FROM agent_events e CROSS JOIN agent_runs r ON r.id=e.agent_run_id
          CROSS JOIN local_workspace_links l ON l.workspace_id=r.workspace_id
          CROSS JOIN local_issues i ON i.id=l.issue_id AND i.project_id=l.project_id
          WHERE l.project_id=? AND e.rowid>?
            AND EXISTS (
              SELECT 1 FROM agent_runs sr INDEXED BY idx_agent_runs_session_id JOIN agent_events se ON se.agent_run_id=sr.id
              WHERE sr.workspace_id=l.workspace_id AND sr.session_id=r.session_id
                AND json_extract(se.event_envelope,'$.payload.type')='lifecycle_changed'
                AND json_extract(se.event_envelope,'$.payload.data.status') IN
                  ('starting','succeeded','failed','cancelled','crashed','audit_failed')
            )
          ORDER BY e.rowid LIMIT 256
        ), first_runs AS (
          SELECT r.workspace_id, r.session_id, MIN((
            SELECT e.rowid FROM agent_events e WHERE e.agent_run_id=r.id
              AND json_extract(e.event_envelope,'$.payload.type')='lifecycle_changed'
              AND json_extract(e.event_envelope,'$.payload.data.status') IN
                ('starting','succeeded','failed','cancelled','crashed','audit_failed')
            ORDER BY e.run_attempt_number, e.sequence LIMIT 1
          )) AS first_run
          FROM agent_runs r
          JOIN local_workspace_links l ON l.workspace_id=r.workspace_id
          WHERE l.project_id=?
            AND r.workspace_id IN (SELECT workspace_id FROM candidates)
          GROUP BY r.workspace_id, r.session_id
        ), numbered_sessions AS (
          SELECT workspace_id, session_id,
            ROW_NUMBER() OVER (PARTITION BY workspace_id ORDER BY first_run) AS number
          FROM first_runs WHERE first_run IS NOT NULL
        ), active_session_counts AS MATERIALIZED (
          SELECT relevant.workspace_id, relevant.session_id,
            (SELECT COUNT(DISTINCT other.session_id) FROM agent_runs other
              WHERE other.workspace_id=relevant.workspace_id
                AND other.session_id<>relevant.session_id
                AND other.status NOT IN ('succeeded','failed','cancelled','crashed','audit_failed'))
              AS other_active_sessions
          FROM (SELECT DISTINCT workspace_id, session_id FROM candidates) relevant
        )
        SELECT e.event_rowid, e.agent_run_id, e.simple_id, e.event_envelope,
        EXISTS(SELECT 1 FROM agent_events m WHERE m.run_attempt_id=e.run_attempt_id
          AND json_extract(m.event_envelope,'$.payload.type')='provider_extension'
          AND json_extract(m.event_envelope,'$.payload.data.payload.message_id')=json_extract(e.event_envelope,'$.payload.data.message.message_id')
          AND ((json_extract(m.event_envelope,'$.payload.data.provider_namespace')='codex'
                AND json_extract(m.event_envelope,'$.payload.data.provider_event') IN ('agent_message_metadata','async_questions')
                AND json_extract(m.event_envelope,'$.payload.data.payload.native.item.phase')='commentary')
            OR (json_extract(m.event_envelope,'$.payload.data.provider_namespace')='claude_code'
                AND json_extract(m.event_envelope,'$.payload.data.provider_event')='agent_message_metadata'
                AND json_extract(m.event_envelope,'$.payload.data.payload.kind')='commentary')))
        , EXISTS(SELECT 1 FROM agent_events c WHERE c.run_attempt_id=e.run_attempt_id
          AND json_extract(c.event_envelope,'$.payload.type')='provider_extension'
          AND json_extract(c.event_envelope,'$.payload.data.provider_namespace')='claude_code'
          AND json_extract(c.event_envelope,'$.payload.data.provider_event')='agent_message_metadata'
          AND json_extract(c.event_envelope,'$.payload.data.payload.kind')='commentary_candidate'
          AND json_extract(c.event_envelope,'$.payload.data.payload.message_id')=json_extract(e.event_envelope,'$.payload.data.message.message_id'))
        , e.provider_id, ns.number,
        ac.other_active_sessions
        FROM candidates e
        JOIN numbered_sessions ns ON ns.workspace_id=e.workspace_id AND ns.session_id=e.session_id
        JOIN active_session_counts ac ON ac.workspace_id=e.workspace_id AND ac.session_id=e.session_id
        ORDER BY e.event_rowid
