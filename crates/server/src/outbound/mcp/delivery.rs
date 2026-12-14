use db::domain_events::Event;

use super::*;
use crate::{
    middleware::model_loaders::workspace_membership,
    outbound::{Job, Post, Target},
};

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

pub(crate) async fn gone(pool: &SqlitePool, target: &Target) -> anyhow::Result<()> {
    sqlx::query("DELETE FROM mcp_event_subscriptions WHERE id=? AND generation=?")
        .bind(target.id)
        .bind(target.generation)
        .execute(pool)
        .await?;
    Ok(())
}

// Live read scope follows the same project and workspace membership rules as
// /mcp. Check the association independently of the event-time snapshot.
async fn visible(
    conn: &mut SqliteConnection,
    event: &mut Event,
    issue: Option<Uuid>,
) -> sqlx::Result<bool> {
    let project = event.project_id;
    if let Some(workspace) = event.workspace_id() {
        let current = workspace_membership(conn, workspace, &BTreeSet::from([project])).await?;
        if current != Some((Some(project), event.issue.as_ref().map(|i| i.issue_id))) {
            return Ok(false);
        }
    }
    if let Some(item) = &event.issue {
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM local_issues WHERE id=? AND project_id=?)",
        )
        .bind(item.issue_id)
        .bind(project)
        .fetch_one(&mut *conn)
        .await?;
        if !exists || item.project_id != project {
            return Ok(false);
        }
    }
    if let Some(sources) = event.sources_mut() {
        let ids = sources
            .iter()
            .map(|i| i.issue_id.simple().to_string())
            .collect::<Vec<_>>();
        let current: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM local_issues WHERE project_id=?
             AND id IN (SELECT unhex(value) FROM json_each(?))",
        )
        .bind(project)
        .bind(json!(ids).to_string())
        .fetch_all(conn)
        .await?;
        let current = BTreeSet::from_iter(current);
        sources.retain(|item| item.project_id == project && current.contains(&item.issue_id));
    }
    Ok(issue.is_none_or(|id| event.matches_issue(id)))
}

#[derive(sqlx::FromRow)]
struct Active {
    encrypted: Vec<u8>,
    previous_key: Option<Vec<u8>>,
    rotate_until_ns: Option<i64>,
    expires_ns: i64,
    issue_id: Option<Uuid>,
}

// Recheck both before DNS and immediately before constructing the signed
// request. Expiry or revocation during a slow lookup cancels this delivery.
async fn authorized(
    pool: &SqlitePool,
    access: &Access,
    job: &Job,
) -> anyhow::Result<Option<(Active, Event, Value)>> {
    let (config, revision) = access
        .configuration()
        .await
        .map_err(|_| anyhow::anyhow!("access unavailable"))?;
    let Some(server_access::Config::Auth0 {
        issuer,
        mcp_enabled: true,
        ..
    }) = config
    else {
        return Ok(None);
    };
    let mut event = job.event.clone();
    let mut tx = pool.begin().await?;
    let Some(active): Option<Active> = sqlx::query_as(
        "SELECT s.encrypted,s.previous_key,s.rotate_until_ns,s.expires_ns,s.issue_id
         FROM mcp_event_subscriptions s JOIN access_members m ON m.id=s.member_id
         JOIN projects p ON p.id=s.project_id JOIN access_settings a ON a.id=1
         WHERE s.id=? AND s.generation=? AND s.expires_ns>? AND s.project_id=? AND s.event_name=?
         AND s.auth_revision=? AND a.revision=s.auth_revision AND m.issuer=? AND m.state='active'",
    )
    .bind(job.target.id)
    .bind(job.target.generation)
    .bind(now_ns())
    .bind(event.project_id)
    .bind(event.name())
    .bind(revision)
    .bind(issuer)
    .fetch_optional(&mut *tx)
    .await?
    else {
        return Ok(None);
    };
    if !visible(&mut tx, &mut event, active.issue_id).await? {
        return Ok(None);
    }
    tx.commit().await?;
    let Some(secret) = access
        .open_outbound("mcp", job.target.id, &active.encrypted)
        .await
    else {
        return Ok(None);
    };
    if secret["resource"] != json!(access.resource()) {
        return Ok(None);
    }
    Ok(Some((active, event, secret)))
}

pub(crate) async fn endpoint(
    pool: &SqlitePool,
    access: &Access,
    job: &Job,
) -> anyhow::Result<Option<String>> {
    Ok(authorized(pool, access, job)
        .await?
        .and_then(|(_, _, secret)| secret["url"].as_str().map(str::to_owned)))
}

pub(crate) async fn prepare(
    pool: &SqlitePool,
    access: &Access,
    job: &Job,
) -> anyhow::Result<Option<Post>> {
    let Some((active, event, secret)) = authorized(pool, access, job).await? else {
        return Ok(None);
    };
    let Some(url) = secret["url"].as_str() else {
        return Ok(None);
    };
    let decode = |value: &Value| {
        value["key"]
            .as_str()
            .and_then(|s| STANDARD.decode(s).ok())
            .filter(|k| (24..=64).contains(&k.len()))
    };
    let Some(key) = decode(&secret) else {
        return Ok(None);
    };
    let previous = if let Some(bytes) = active.previous_key
        && active.rotate_until_ns.is_some_and(|until| until > now_ns())
    {
        access
            .open_outbound("mcp", job.target.id, &bytes)
            .await
            .as_ref()
            .and_then(decode)
    } else {
        None
    };
    let body = serde_json::to_vec(&json!({
        "eventId":job.delivery_id,"name":event.name(),"timestamp":event.occurred_at,
        "cursor":null,"data":event.mcp_payload()
    }))?;
    if body.len() > 256 * 1024 || active.expires_ns <= now_ns() {
        return Ok(None);
    }
    let headers = callback::headers(
        job.target.id,
        job.delivery_id,
        &body,
        &key,
        previous.as_deref(),
    );
    Ok(Some(Post {
        url: url.into(),
        headers,
        body,
    }))
}
