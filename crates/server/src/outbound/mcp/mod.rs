//! External OAuth MCP Events. A subscription grants delivery only. It carries
//! no bearer token, refresh token, write permission, or internal agent identity.
mod callback;
mod delivery;

use std::collections::BTreeSet;

use base64::{Engine, engine::general_purpose::STANDARD};
pub(crate) use callback::Verifier;
use chrono::{DateTime, Utc};
use db::domain_events::EVENT_NAMES;
pub(crate) use delivery::{endpoint, prepare, targets};
use rmcp::model::{ErrorCode, ErrorData};
use serde_json::{Value, json};
use server_access::{Access, Principal};
use sha2::{Digest, Sha256};
use sqlx::{SqliteConnection, SqlitePool};
use uuid::Uuid;

use super::{http_client, payload_schema};

const DAY_MS: i64 = 86_400_000;
const ROTATE_NS: i64 = 300_000_000_000;

fn now_ns() -> i64 {
    Utc::now()
        .timestamp_nanos_opt()
        .expect("current time fits in nanoseconds")
}

fn grant_ns(request: Option<&Value>) -> Result<i64, ErrorData> {
    let ms = match request {
        None => DAY_MS as f64,
        Some(Value::Null) => (7 * DAY_MS) as f64,
        Some(value) => value
            .as_f64()
            .filter(|ms| ms.is_finite() && *ms > 0.0)
            .ok_or_else(|| ErrorData::invalid_params("ttlMs must be positive or null", None))?,
    };
    Ok(((ms.min((7 * DAY_MS) as f64) * 1_000_000.0) as i64).max(1))
}

fn description(name: &str) -> &'static str {
    match name {
        "issue.created" => "An Issue was created.",
        "issue.updated" => {
            "An Issue's title, priority, due date, current specification or acceptance criteria changed, or its parent was explicitly set, changed or removed."
        }
        "issue.status_changed" => {
            "An Issue changed status. Internal status changes on generated management Issues are excluded."
        }
        "issue.archived" => "An Issue was archived.",
        "issue.comment_added" => "A comment was added to an Issue.",
        "workspace.created" => "A Workspace was created in a Project.",
        "workspace.archived" => "A Workspace was archived.",
        "session.created" => "A Workspace Session was created.",
        "run.started" => "The first process of a Run started.",
        "run.succeeded" => "A Run completed successfully.",
        "run.failed" => "A Run ended in failure after any automatic retries.",
        "run.cancelled" => "A Run was cancelled.",
        "question.requested" => "A Run requested one or more answers.",
        "question.answered" => "An answer was delivered.",
        "question.expired" => {
            "The provider explicitly closed one unanswered question. Run completion alone does not expire questions."
        }
        "approval.requested" => "A Run requested approval.",
        "approval.resolved" => "An explicit approval or rejection was recorded.",
        "auto_merge.succeeded" => {
            "An automatic merge completed, including post-processing. Issue filters match source Issues."
        }
        "auto_merge.failed" => {
            "An automatic merge stopped or requires reconciliation. Issue filters match source Issues."
        }
        _ => unreachable!("unknown public event"),
    }
}

fn catalog() -> Value {
    let events = EVENT_NAMES.iter().map(|name| json!({
        "name":name,
        "description":description(name),
        "delivery":["webhook"],
        "inputSchema":{
            "type":"object",
            "properties":{
                "project_id":{"type":"string","format":"uuid","description":"Project to monitor."},
                "issue_id":{"type":"string","format":"uuid","description":"Limit this subscription to one Issue in the Project."}
            },
            "required":["project_id"],"additionalProperties":false
        },
        "payloadSchema":payload_schema(name)
    })).collect::<Vec<_>>();
    json!({"events":events})
}

fn signing_key(encoded: &str) -> Option<Vec<u8>> {
    if encoded.len() > 88 {
        return None;
    }
    STANDARD
        .decode(encoded)
        .ok()
        .filter(|key| (24..=64).contains(&key.len()))
}

fn invalid() -> ErrorData {
    ErrorData::invalid_params("Invalid event, filter, or webhook delivery", None)
}
fn unavailable<T>(_: T) -> ErrorData {
    ErrorData::internal_error("Event subscription unavailable", None)
}
fn denied() -> ErrorData {
    ErrorData::new(
        ErrorCode::RESOURCE_NOT_FOUND,
        "Subscription target unavailable",
        None,
    )
}

#[derive(sqlx::FromRow)]
struct PriorGrant {
    generation: i64,
    encrypted: Vec<u8>,
    previous_key: Option<Vec<u8>>,
    rotate_until_ns: Option<i64>,
}

struct Subscription<'a> {
    id: Uuid,
    actor: &'a Principal,
    project: Uuid,
    issue: Option<Uuid>,
    name: &'a str,
    url: &'a str,
    callback_id: [u8; 32],
}

impl<'a> Subscription<'a> {
    fn parse(actor: &'a Principal, params: &'a Value) -> Result<Self, ErrorData> {
        let name = params["name"]
            .as_str()
            .filter(|name| EVENT_NAMES.contains(name))
            .ok_or_else(invalid)?;
        let args = params["arguments"].as_object().ok_or_else(invalid)?;
        if args
            .keys()
            .any(|k| !matches!(k.as_str(), "project_id" | "issue_id"))
            || params["delivery"]["mode"] != "webhook"
        {
            return Err(invalid());
        }
        let uuid = |value: &Value| {
            value
                .as_str()
                .and_then(|id| Uuid::parse_str(id).ok())
                .ok_or_else(invalid)
        };
        let project = uuid(args.get("project_id").ok_or_else(invalid)?)?;
        let issue = args.get("issue_id").map(uuid).transpose()?;
        let url = params["delivery"]["url"].as_str().ok_or_else(invalid)?;
        // Hash a tuple of typed values, never raw JSON argument order or the
        // signing key. The OAuth client claim, when present, separates clients
        // sharing the same user. URL paths and query values can be secrets.
        let identity = json!([
            actor.user_id,
            actor.issuer,
            actor.subject,
            actor.oauth_client_id,
            url
        ]);
        let callback_id = Sha256::digest(identity.to_string()).into();
        let digest = Sha256::digest(json!([identity, name, project, issue]).to_string());
        let id = Uuid::from_slice(&digest[..16]).expect("16 byte digest prefix");
        Ok(Self {
            id,
            actor,
            project,
            issue,
            name,
            url,
            callback_id,
        })
    }

    async fn allowed(&self, conn: &mut SqliteConnection) -> Result<bool, sqlx::Error> {
        sqlx::query_scalar(
            "SELECT EXISTS(
            SELECT 1 FROM access_members m JOIN access_settings a ON a.id=1
            WHERE m.id=? AND m.issuer=? AND m.subject=? AND m.state='active' AND a.revision=?
            AND EXISTS(SELECT 1 FROM projects WHERE id=?)
            AND (? IS NULL OR EXISTS(SELECT 1 FROM local_issues WHERE id=? AND project_id=?)))",
        )
        .bind(self.actor.user_id.to_string())
        .bind(&self.actor.issuer)
        .bind(&self.actor.subject)
        .bind(self.actor.revision)
        .bind(self.project)
        .bind(self.issue)
        .bind(self.issue)
        .bind(self.project)
        .fetch_one(conn)
        .await
    }

    async fn save(&self, access: &Access, key: &[u8], duration: i64) -> Result<Value, ErrorData> {
        let encrypted = access
            .seal_outbound(
                "mcp",
                self.id,
                &json!({
                    "url":self.url,"key":STANDARD.encode(key),"resource":access.resource()
                }),
            )
            .await
            .ok_or_else(|| unavailable(()))?;
        // Serialize updates of the same subscription, including key rotation.
        // There is no network operation inside the transaction.
        let mut tx = access
            .pool()
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(unavailable)?;
        if !self.allowed(&mut tx).await.map_err(unavailable)?
            || self.actor.expires <= server_access::now()
        {
            return Err(denied());
        }
        let now = now_ns();
        let current: Option<PriorGrant> = sqlx::query_as(
            "SELECT generation,encrypted,previous_key,rotate_until_ns FROM mcp_event_subscriptions
             WHERE id=? AND member_id=? AND auth_revision=? AND expires_ns>?",
        )
        .bind(self.id)
        .bind(self.actor.user_id.to_string())
        .bind(self.actor.revision)
        .bind(now)
        .fetch_optional(&mut *tx)
        .await
        .map_err(unavailable)?;
        let (generation, previous, until) = if let Some(PriorGrant {
            generation,
            encrypted: old,
            previous_key: previous,
            rotate_until_ns: until,
        }) = current
        {
            let active = access
                .open_outbound("mcp", self.id, &old)
                .map_err(unavailable)?;
            if active["resource"] != json!(access.resource()) {
                (rand::random(), None, None)
            } else if active["key"] != STANDARD.encode(key) {
                (generation, Some(old), Some(now + ROTATE_NS))
            } else if until.is_some_and(|t| t > now) {
                (generation, previous, until)
            } else {
                (generation, None, None)
            }
        } else {
            (rand::random(), None, None)
        };
        let expires = now + duration;
        sqlx::query("INSERT INTO mcp_event_subscriptions
            (id,generation,member_id,auth_revision,project_id,issue_id,event_name,expires_ns,encrypted,previous_key,rotate_until_ns)
            VALUES (?,?,?,?,?,?,?,?,?,?,?)
            ON CONFLICT(id) DO UPDATE SET generation=excluded.generation,auth_revision=excluded.auth_revision,
            expires_ns=excluded.expires_ns,encrypted=excluded.encrypted,previous_key=excluded.previous_key,
            rotate_until_ns=excluded.rotate_until_ns WHERE member_id=excluded.member_id")
            .bind(self.id).bind(generation).bind(self.actor.user_id.to_string()).bind(self.actor.revision)
            .bind(self.project).bind(self.issue).bind(self.name).bind(expires).bind(encrypted)
            .bind(previous).bind(until).execute(&mut *tx).await.map_err(unavailable)?;
        tx.commit().await.map_err(unavailable)?;
        Ok(
            json!({"id":self.id,"refreshBefore":DateTime::from_timestamp_nanos(expires),"cursor":null,"truncated":false}),
        )
    }
}

pub(crate) async fn handle(
    access: &Access,
    verifier: &Verifier,
    actor: &Principal,
    projects: &BTreeSet<Uuid>,
    method: &str,
    params: &Value,
) -> Result<Value, ErrorData> {
    match method {
        "events/list" => return Ok(catalog()),
        "events/subscribe" | "events/unsubscribe" => {}
        _ => {
            return Err(ErrorData::new(
                ErrorCode::METHOD_NOT_FOUND,
                "Unknown method",
                None,
            ));
        }
    }
    let sub = Subscription::parse(actor, params)?;
    if method == "events/unsubscribe" {
        sqlx::query("DELETE FROM mcp_event_subscriptions WHERE id=? AND member_id=?")
            .bind(sub.id)
            .bind(actor.user_id.to_string())
            .execute(access.pool())
            .await
            .map_err(unavailable)?;
        return Ok(json!({}));
    }
    let duration = grant_ns(params.get("ttlMs"))?;
    let key = params["delivery"]["secret"]
        .as_str()
        .and_then(|s| s.strip_prefix("whsec_"))
        .and_then(signing_key)
        .ok_or_else(invalid)?;
    if !projects.contains(&sub.project)
        || !sub
            .allowed(&mut *access.pool().acquire().await.map_err(unavailable)?)
            .await
            .map_err(unavailable)?
    {
        return Err(denied());
    }
    verifier.verify(&sub, &key).await?;
    sub.save(access, &key, duration).await
}

pub(crate) async fn cleanup(pool: &SqlitePool) -> anyhow::Result<()> {
    let now = now_ns();
    sqlx::query("DELETE FROM mcp_event_subscriptions WHERE expires_ns<=?")
        .bind(now)
        .execute(pool)
        .await?;
    sqlx::query(
        "UPDATE mcp_event_subscriptions SET previous_key=NULL,rotate_until_ns=NULL
         WHERE rotate_until_ns<=?",
    )
    .bind(now)
    .execute(pool)
    .await?;
    Ok(())
}

#[cfg(test)]
pub(crate) async fn subscribe_fixture(
    access: &Access,
    name: &str,
    project_id: Uuid,
    issue_id: Option<Uuid>,
    url: &str,
    key: &[u8],
) -> Uuid {
    let mut args = json!({"project_id":project_id});
    if let Some(id) = issue_id {
        args["issue_id"] = json!(id)
    }
    let params = json!({"name":name,"arguments":args,"delivery":{"mode":"webhook","url":url}});
    let actor = server_access::test_support::mcp_member(access).await;
    let sub = Subscription::parse(&actor, &params).unwrap();
    sub.save(access, key, grant_ns(None).unwrap())
        .await
        .unwrap();
    sub.id
}
