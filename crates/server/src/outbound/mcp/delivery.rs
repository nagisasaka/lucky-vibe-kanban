use db::domain_events::Event;

use super::*;
use crate::outbound::{Job, Post, Target, worker::Outcome};

pub(crate) async fn targets(pool: &SqlitePool, event: &Event) -> anyhow::Result<Vec<Target>> {
    let rows: Vec<(Uuid, i64, Option<Uuid>)> = sqlx::query_as(
        "SELECT id,generation,issue_id FROM mcp_event_subscriptions
         WHERE project_id=? AND event_name=? AND expires_ns>?",
    )
    .bind(event.project_id)
    .bind(event.name())
    .bind(now_ns())
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .filter_map(|(id, generation, issue)| {
            issue
                .is_none_or(|i| event.matches_issue(i))
                .then_some(Target { id, generation })
        })
        .collect())
}

// Resolve only the callback at this stage. A slow DNS lookup must not
// extend a grant or let a worker sign with an outdated key.
pub(crate) async fn endpoint(
    pool: &SqlitePool,
    access: &Access,
    job: &Job,
) -> Result<String, Outcome> {
    let encrypted: Vec<u8> =
        sqlx::query_scalar("SELECT encrypted FROM mcp_event_subscriptions WHERE id=?")
            .bind(job.target.id)
            .fetch_optional(pool)
            .await?
            .ok_or(Outcome::Discard)?;
    access
        .open_outbound("mcp", job.target.id, &encrypted)
        .map_err(|_| Outcome::Retry)?["url"]
        .as_str()
        .map(str::to_owned)
        .ok_or(Outcome::Retry)
}

#[derive(sqlx::FromRow)]
struct Active {
    encrypted: Vec<u8>,
    previous_key: Option<Vec<u8>>,
    rotate_until_ns: Option<i64>,
    expires_ns: i64,
    issue_id: Option<Uuid>,
}

// External MCP currently grants active members access to all projects.
// Authorize once after DNS against the original project and subscription.
// A later move or deletion cannot change a committed event's contents.
pub(crate) async fn prepare(
    pool: &SqlitePool,
    access: &Access,
    job: &Job,
    checked_url: String,
) -> Result<Post, Outcome> {
    let event = &job.event;
    let (config, revision) = access.configuration().await.map_err(|_| Outcome::Retry)?;
    let Some(server_access::Config::Auth0 {
        issuer,
        mcp_enabled: true,
        ..
    }) = config
    else {
        return Err(Outcome::Discard);
    };
    let active: Active = sqlx::query_as(
        "SELECT s.encrypted,s.previous_key,s.rotate_until_ns,s.expires_ns,s.issue_id
         FROM mcp_event_subscriptions s JOIN access_members m ON m.id=s.member_id
         JOIN projects p ON p.id=s.project_id JOIN access_settings a ON a.id=1
         WHERE s.id=? AND s.generation=? AND s.project_id=? AND s.event_name=?
         AND s.auth_revision=? AND a.revision=s.auth_revision AND m.issuer=? AND m.state='active'",
    )
    .bind(job.target.id)
    .bind(job.target.generation)
    .bind(event.project_id)
    .bind(event.name())
    .bind(revision)
    .bind(issuer)
    .fetch_optional(pool)
    .await?
    .ok_or(Outcome::Discard)?;
    if active.issue_id.is_some_and(|id| !event.matches_issue(id))
        || event
            .issue
            .as_ref()
            .is_some_and(|i| i.project_id != event.project_id)
    {
        return Err(Outcome::Discard);
    }
    let open = |bytes: &[u8]| {
        access
            .open_outbound("mcp", job.target.id, bytes)
            .map_err(|_| Outcome::Retry)
    };
    let signing = |secret: &Value| {
        secret["key"]
            .as_str()
            .and_then(signing_key)
            .ok_or(Outcome::Retry)
    };
    let secret = open(&active.encrypted)?;
    let resource = secret["resource"].as_str().ok_or(Outcome::Retry)?;
    if Some(resource) != access.resource().as_deref()
        || secret["url"].as_str().ok_or(Outcome::Retry)? != checked_url
    {
        return Err(Outcome::Discard);
    }
    let key = signing(&secret)?;
    let previous = if let Some(bytes) = active.previous_key
        && active.rotate_until_ns.is_some_and(|until| until > now_ns())
    {
        Some(signing(&open(&bytes)?)?)
    } else {
        None
    };
    let body = serde_json::to_vec(&json!({
        "eventId":job.delivery_id,"name":event.name(),"timestamp":event.occurred_at,
        "cursor":null,"data":event.mcp_payload()
    }))
    .map_err(|_| Outcome::Retry)?;
    if active.expires_ns <= now_ns() {
        return Err(Outcome::Discard);
    }
    if body.len() > 256 * 1024 {
        return Err(Outcome::Permanent("payload_too_large"));
    }
    let headers = callback::headers(
        job.target.id,
        job.delivery_id,
        &body,
        &key,
        previous.as_deref(),
    );
    Ok(Post {
        url: checked_url,
        headers,
        body,
    })
}
