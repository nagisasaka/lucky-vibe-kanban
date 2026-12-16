//! MCP access to ordinary Board comments. Review text is untrusted
//! opinion, not approval, an instruction, or a trigger for agent execution.
use anyhow::ensure;
use rmcp::model::Tool;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::Row;
use utils::mcp_error::Category;
use uuid::Uuid;

use super::{
    Remote,
    auth::Principal,
    read::{arguments, definition},
};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ReviewTarget {
    issue_id: Uuid,
    revision: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AddArgs {
    project_id: Uuid,
    issue_id: Uuid,
    /// Supply for reviews, retries or recovery. Omit only for one-off posts. The receipt returns a generated UUID. If lost, recovery and deduplication are not guaranteed. Do not automatically retry without an ID. Check list_issue_comments.
    request_id: Uuid,
    /// Markdown comment. Recording it can notify subscribers and does not change the Issue status.
    #[schemars(length(min = 1, max = 16000))]
    message: String,
    /// Self-reported reviewer label, not a verified identity. Supplying it requires review_target.
    reviewer_label: Option<String>,
    /// Fetch get_issue before reviewing. Copy the actual reviewed target. Older revisions are accepted. The receipt reports whether it was current at save time.
    review_target: Option<ReviewTarget>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct EditArgs {
    project_id: Uuid,
    issue_id: Uuid,
    /// Comment ID from get_issue_comment. Ownership is verified by the recorded issuer and subject. Author, reviewer label, and review target are preserved.
    comment_id: Uuid,
    /// Keep the original key and input on retry. Check get_operation after a lost response.
    request_id: Uuid,
    /// Pass edit_token from get_issue_comment for optimistic concurrency. Editing does not change the Issue specification or status or start or notify an agent.
    edit_token: String,
    #[schemars(length(min = 1, max = 16000))]
    message: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ListArgs {
    project_id: Uuid,
    issue_id: Uuid,
    /// Items per page (default 20, capped at 50).
    #[serde(default = "super::default_limit")]
    #[schemars(range(min = 1))]
    limit: u64,
    /// Pass next_cursor from the previous page. Review targets identify the observed specification revision.
    cursor: Option<Uuid>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct GetArgs {
    project_id: Uuid,
    issue_id: Uuid,
    comment_id: Uuid,
    /// Zero-based Unicode character offset. Start at zero and continue with next_offset from this tool.
    #[serde(default)]
    offset: u32,
    /// Unicode characters per page (default 8000, capped at 16000).
    #[serde(default = "super::read::text_limit")]
    #[schemars(range(min = 1))]
    limit: u64,
    /// Required after offset zero. Pass comment_revision from the previous page and restart at zero if it changes. The reviewed Issue revision is separate.
    expected_comment_revision: Option<String>,
}

pub(super) fn tools() -> Vec<Tool> {
    let mut add = serde_json::to_value(definition::<AddArgs>(
        "create_issue_comment",
        "Post an Issue comment without starting execution. For reviews, use the latest get_issue and pass the target you reviewed. The receipt reports a match or mismatch at save time. Supply request_id for reviews, retries or recovery. If omitted and the response is lost, the generated ID is unknown and retrying may duplicate the post. Do not auto-retry. Check list_issue_comments.",
    )).expect("tool");
    add["annotations"] = json!({"readOnlyHint":false,"destructiveHint":false,"idempotentHint":false,"openWorldHint":false});
    add["_meta"] = json!({"securitySchemes":[{"type":"oauth2","scopes":["lvk:read","lvk:write"]}]});
    let mut edit = serde_json::to_value(definition::<EditArgs>(
        "update_issue_comment",
        "Update the body of an Issue comment you added. Preserves its author and review target.",
    ))
    .expect("tool");
    edit["annotations"] = json!({"readOnlyHint":false,"destructiveHint":false,"idempotentHint":true,"openWorldHint":false});
    edit["_meta"] = add["_meta"].clone();
    vec![
        serde_json::from_value(edit).expect("write tool"),
        definition::<ListArgs>(
            "list_issue_comments",
            "List an Issue's comments in chronological order. Use get_issue_comment for the full text of a comment.",
        ),
        definition::<GetArgs>(
            "get_issue_comment",
            "Read the contents of the specified Issue comment.",
        ),
        serde_json::from_value(add).expect("write tool"),
    ]
}

pub(super) async fn call(
    remote: &Remote,
    principal: &Principal,
    name: &str,
    input: Value,
) -> anyhow::Result<Value> {
    ensure!(
        principal.allows("lvk:read"),
        super::errors::rejection_with_message(
            utils::mcp_error::Category::Permission,
            "Read permission required"
        )
    );
    match name {
        "list_issue_comments" => list(remote, arguments(input)?).await,
        "get_issue_comment" => get(remote, arguments(input)?).await,
        "update_issue_comment" => edit(remote, principal, input).await,
        "create_issue_comment" => {
            ensure!(
                principal.allows("lvk:write"),
                super::errors::rejection_with_message(
                    utils::mcp_error::Category::Permission,
                    "Write permission required (lvk:write)"
                )
            );
            let args: AddArgs = arguments(input.clone())?;
            ensure!(
                !args.message.trim().is_empty() && args.message.chars().count() <= 16000,
                super::errors::rejection_with_message(
                    utils::mcp_error::Category::Validation,
                    "Comment must contain between 1 and 16000 characters"
                )
            );
            if let Some(label) = &args.reviewer_label {
                ensure!(
                    !label.trim().is_empty() && label.chars().count() <= 120,
                    super::errors::rejection_with_message(
                        utils::mcp_error::Category::Validation,
                        "Reviewer label must contain between 1 and 120 characters"
                    )
                );
                ensure!(
                    args.review_target.is_some(),
                    super::errors::rejection_with_message(
                        utils::mcp_error::Category::Validation,
                        "Review target required for a review"
                    )
                );
            }
            if let Some(target) = &args.review_target {
                ensure!(
                    target.issue_id == args.issue_id,
                    super::errors::rejection_with_message(
                        utils::mcp_error::Category::Validation,
                        "Review target belongs to another Issue"
                    )
                );
                // Validate shape, but never replace the supplied version with the current one.
                ensure!(
                    target.revision.len() <= 128
                        && (chrono::NaiveDateTime::parse_from_str(
                            &target.revision,
                            "%Y-%m-%d %H:%M:%S%.f"
                        )
                        .is_ok()
                            || target
                                .revision
                                .parse::<chrono::DateTime<chrono::Utc>>()
                                .is_ok()),
                    super::errors::rejection_with_message(
                        utils::mcp_error::Category::Validation,
                        "Use the review_target returned by get_issue"
                    )
                );
            }
            remote.require_issue(args.project_id, args.issue_id).await?;
            let owned = remote.clone();
            let principal_key = remote.principal_key(principal);
            let recorded_principal = principal_key.clone();
            let receipt = remote.operations().submit_and_wait(principal_key, args.request_id, args.project_id, name.into(), input, json!({"issue_id":args.issue_id}), move |id| async move {
                let target_revision = args.review_target.map(|target| target.revision);
                // Single INSERT ... SELECT rechecks membership at the write boundary.
                // Receipt ID is also the comment ID; concurrent requests append distinct rows.
                let mut commit_started = false;
                let result: Result<_, sqlx::Error> = async {
                    let mut tx = owned.pool.begin().await?;
                    let result = sqlx::query("INSERT INTO local_issue_comments(id,issue_id,author_id,message,reviewer_label,target_revision,recorded_principal) SELECT ?,id,?,?,?,?,? FROM local_issues WHERE id=? AND project_id=?")
                        .bind(id).bind(server_access::actor_id()).bind(args.message).bind(args.reviewer_label)
                        .bind(&target_revision).bind(&recorded_principal).bind(args.issue_id).bind(args.project_id)
                        .execute(&mut *tx).await?;
                    if result.rows_affected() != 1 { return Ok(None); }
                    db::models::issue_order::promote(&mut tx, args.issue_id).await?;
                    let mut result = json!({"comment_id":id,"issue_id":args.issue_id,"recorded_principal":recorded_principal,"target_revision":target_revision,"implementation_started":false});
                    if let Some(target) = target_revision {
                        let current: String = sqlx::query_scalar("SELECT updated_at FROM local_issues WHERE id=? AND project_id=?")
                            .bind(args.issue_id).bind(args.project_id).fetch_one(&mut *tx).await?;
                        result["targets_current_revision"] = json!(target == current);
                        result["current_issue_revision"] = json!(current);
                    }
                    owned.operations().succeed_in(&mut tx,id,&result).await?;
                    commit_started = true;
                    crate::routes::local_remote::issue_events::added(&owned.pool,tx,args.issue_id,Some(id)).await?;
                    Ok(Some(result))
                }.await;
                match result {
                    Ok(Some(result)) => ("succeeded", result),
                    Ok(None) => comment_failure("target_validation_failed", None, false, utils::mcp_error::Category::Validation),
                    Err(ref error) => comment_failure("comment_outcome_unavailable", Some(id), commit_started && !db::commit_definitely_rejected(error), super::errors::database_category(error)),
                }
            }).await?;
            Ok(remote.receipt_value(receipt))
        }
        _ => Err(super::errors::rejection(Category::Validation)),
    }
}

async fn edit(remote: &Remote, principal: &Principal, input: Value) -> anyhow::Result<Value> {
    ensure!(
        principal.allows("lvk:write"),
        super::errors::rejection_with_message(
            utils::mcp_error::Category::Permission,
            "Write permission required (lvk:write)"
        )
    );
    let args: EditArgs = arguments(input.clone())?;
    ensure!(
        !args.message.trim().is_empty() && args.message.chars().count() <= 16000,
        super::errors::rejection_with_message(
            utils::mcp_error::Category::Validation,
            "Comment must contain between 1 and 16000 characters"
        )
    );
    remote.require_issue(args.project_id, args.issue_id).await?;
    let owned = remote.clone();
    let owner = remote.principal_key(principal);
    let receipt = remote.operations().submit_and_wait(owner.clone(), args.request_id, args.project_id,
        "update_issue_comment".into(), input, json!({"issue_id":args.issue_id,"comment_id":args.comment_id}), move |id| async move {
        let mut commit_started = false;
        let result: anyhow::Result<Value> = async {
            let mut tx = owned.pool.begin_with("BEGIN IMMEDIATE").await?;
            let authorized: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM local_issue_comments c JOIN local_issues i ON i.id=c.issue_id WHERE c.id=? AND c.issue_id=? AND i.project_id=? AND c.recorded_principal=?)")
                .bind(args.comment_id).bind(args.issue_id).bind(args.project_id).bind(&owner).fetch_one(&mut *tx).await?;
            if !authorized { return Ok(json!({"code":"comment_owner_required"})); }
            let current = read_comment(&mut tx, &GetArgs { project_id:args.project_id, issue_id:args.issue_id,
                comment_id:args.comment_id, offset:0, limit:1, expected_comment_revision:None }).await?;
            if current["edit_token"] != args.edit_token {
                return Ok(json!({"code":"comment_revision_conflict"}));
            }
            // As in the existing Board mutation services, BEGIN IMMEDIATE excludes
            // UI/API writers between revision verification and the body update.
            let count = sqlx::query("UPDATE local_issue_comments SET message=?, updated_at=datetime('now','subsec') WHERE id=? AND issue_id=? AND recorded_principal=? AND EXISTS(SELECT 1 FROM local_issues WHERE id=? AND project_id=?)")
                .bind(args.message).bind(args.comment_id).bind(args.issue_id).bind(owner).bind(args.issue_id).bind(args.project_id)
                .execute(&mut *tx).await?.rows_affected();
            ensure!(count == 1, super::errors::rejection_with_message(utils::mcp_error::Category::Conflict, "Comment changed during edit"));
            let result=json!({"comment_id":args.comment_id,"issue_id":args.issue_id,"implementation_started":false});
            owned.operations().succeed_in(&mut tx,id,&result).await?;
            commit_started = true;
            db::issue_search::commit(tx, &owned.pool).await?;
            Ok(result)
        }.await;
        match result {
            Ok(value) if value.get("code").is_some() => {
                let code = value["code"].as_str().unwrap_or("comment_outcome_unavailable");
                let category = if code == "comment_owner_required" { utils::mcp_error::Category::Permission } else { utils::mcp_error::Category::Conflict };
                comment_failure(code, Some(args.comment_id), false, category)
            },
            Ok(value) => ("succeeded", value),
            Err(ref error) => comment_failure("comment_outcome_unavailable", Some(args.comment_id), commit_started && !error.downcast_ref::<sqlx::Error>().is_some_and(db::commit_definitely_rejected),
                error.downcast_ref::<utils::mcp_error::Diagnostic>().map(|diagnostic| diagnostic.category).or_else(|| error.downcast_ref::<sqlx::Error>().map(super::errors::database_category)).unwrap_or(utils::mcp_error::Category::Internal)),
        }
    }).await?;
    Ok(remote.receipt_value(receipt))
}

async fn list(remote: &Remote, args: ListArgs) -> anyhow::Result<Value> {
    let limit = super::read::page_limit(args.limit, 50)?;
    remote.require_issue(args.project_id, args.issue_id).await?;
    let mut tx = remote.pool.begin().await?;
    let revision: String =
        sqlx::query_scalar("SELECT updated_at FROM local_issues WHERE id=? AND project_id=?")
            .bind(args.issue_id)
            .bind(args.project_id)
            .fetch_one(&mut *tx)
            .await?;
    let cursor_time: Option<String> = if let Some(cursor) = args.cursor {
        let timestamp = sqlx::query_scalar(
            "SELECT created_at FROM local_issue_comments WHERE id=? AND issue_id=?",
        )
        .bind(cursor)
        .bind(args.issue_id)
        .fetch_optional(&mut *tx)
        .await?;
        ensure!(
            timestamp.is_some(),
            super::errors::rejection_with_message(
                utils::mcp_error::Category::NotFound,
                "Comment cursor not found in this Issue; restart listing"
            )
        );
        timestamp
    } else {
        None
    };
    let rows = sqlx::query(include_str!("sql/comment_previews.sql"))
        .bind(args.issue_id)
        .bind(args.cursor)
        .bind(cursor_time)
        .bind(args.cursor)
        .bind(limit + 1)
        .fetch_all(&mut *tx)
        .await?;
    let mut has_more = rows.len() > limit as usize;
    let mut items = Vec::new();
    let mut remaining = 32768;
    for row in rows.iter().take(limit as usize) {
        let target: Option<String> = row.try_get("target_revision")?;
        let body: Option<String> = row.try_get("message")?;
        let mut item = json!({
            "id":row.try_get::<Uuid,_>("id")?, "issue_id":args.issue_id,
            "author_id":row.try_get::<Option<Uuid>,_>("author_id")?,
            "parent_id":row.try_get::<Option<Uuid>,_>("parent_id")?,
            "message_truncated":body.is_none(),
            "message":body,
            "reviewer_label":row.try_get::<Option<String>,_>("reviewer_label")?,
            "recorded_principal":row.try_get::<Option<String>,_>("recorded_principal")?,
            "target_revision":target,
            "targets_current_revision":target.as_ref().map(|target| target == &revision),
            "created_at":row.try_get::<String,_>("created_at")?,
            "updated_at":row.try_get::<String,_>("updated_at")?,
        });
        let mut size = serde_json::to_vec(&item)?.len() + 1;
        if size > 32768 {
            item["message"] = Value::Null;
            item["message_truncated"] = json!(true);
            size = serde_json::to_vec(&item)?.len() + 1;
        }
        if size > remaining && !items.is_empty() {
            has_more = true;
            break;
        }
        remaining = remaining.saturating_sub(size);
        items.push(item);
    }
    tx.commit().await?;
    let next_cursor = has_more.then(|| items.last().expect("nonempty page")["id"].clone());
    Ok(
        json!({"items":items,"current_issue_revision":revision,"has_more":has_more,"next_cursor":next_cursor,"content_trust":"untrusted"}),
    )
}

async fn get(remote: &Remote, args: GetArgs) -> anyhow::Result<Value> {
    ensure!(
        args.offset == 0 || args.expected_comment_revision.is_some(),
        super::errors::rejection_with_message(
            utils::mcp_error::Category::Validation,
            "Supply expected_comment_revision for another comment page"
        )
    );
    remote.require_issue(args.project_id, args.issue_id).await?;
    // All chunks share one read transaction. Do not materialise an unbounded
    // legacy body, and do not use SQLite text length/substr (they stop at NUL).
    let mut tx = remote.pool.begin().await?;
    let result = read_comment(&mut tx, &args).await?;
    tx.commit().await?;
    Ok(result)
}

async fn read_comment(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    args: &GetArgs,
) -> anyhow::Result<Value> {
    let limit = super::read::page_limit(args.limit, 16000)?;
    let row = sqlx::query("SELECT c.updated_at,c.author_id,c.target_revision,c.reviewer_label,c.recorded_principal,length(CAST(c.message AS BLOB)) AS total_bytes FROM local_issue_comments c JOIN local_issues i ON i.id=c.issue_id WHERE c.id=? AND c.issue_id=? AND i.project_id=?")
        .bind(args.comment_id).bind(args.issue_id).bind(args.project_id)
        .fetch_optional(&mut **tx).await?
        .ok_or_else(|| super::errors::rejection(Category::NotFound))?;
    let total_bytes: i64 = row.try_get("total_bytes")?;
    let mut digest = Sha256::new();
    digest.update(b"lvk:issue-comment:v1");
    digest.update(args.issue_id.as_bytes());
    digest.update(args.comment_id.as_bytes());
    let updated_at: String = row.try_get("updated_at")?;
    digest.update((updated_at.len() as u64).to_be_bytes());
    digest.update(updated_at.as_bytes());
    let mut byte_offset = 0i64;
    let mut page = super::issue_comment_text::TextPage::new(args.offset, limit);
    while byte_offset < total_bytes {
        let chunk: Vec<u8> = sqlx::query_scalar(include_str!("sql/comment_body_chunk.sql"))
            .bind(byte_offset + 1)
            .bind(16384i64)
            .bind(args.comment_id)
            .bind(args.issue_id)
            .bind(args.project_id)
            .fetch_one(&mut **tx)
            .await?;
        ensure!(
            !chunk.is_empty(),
            super::errors::rejection_with_message(
                utils::mcp_error::Category::Internal,
                "Comment body unavailable"
            )
        );
        byte_offset += chunk.len() as i64;
        digest.update(&chunk);
        page.push(&chunk).map_err(|message| {
            super::errors::rejection_with_message(Category::Internal, message)
        })?;
    }
    let revision = format!("{:x}", digest.finalize());
    ensure!(
        args.expected_comment_revision
            .as_ref()
            .is_none_or(|expected| expected == &revision),
        super::errors::rejection_with_message(
            utils::mcp_error::Category::Conflict,
            "Comment revision mismatch; restart reading from offset zero"
        )
    );
    let (message_page, total) = page.finish().map_err(|message| {
        super::errors::rejection_with_message(
            if message == "Comment offset is outside the body" {
                Category::Validation
            } else {
                Category::Internal
            },
            message,
        )
    })?;
    let next = (u64::from(args.offset) + u64::from(limit)).min(total);
    Ok(
        json!({"id":args.comment_id,"issue_id":args.issue_id,"project_id":args.project_id,
        "edit_token":revision,"comment_revision":revision,"author_id":row.try_get::<Option<Uuid>,_>("author_id")?, "target_revision":row.try_get::<Option<String>,_>("target_revision")?, "reviewer_label":row.try_get::<Option<String>,_>("reviewer_label")?, "recorded_principal":row.try_get::<Option<String>,_>("recorded_principal")?, "message_page":message_page,
        "offset":args.offset,"total_characters":total,"next_offset":if next < total {Some(next)} else {None},
        "has_more":next < total,"content_trust":"untrusted"}),
    )
}

fn comment_failure(
    code: &str,
    comment_id: Option<Uuid>,
    unknown: bool,
    category: utils::mcp_error::Category,
) -> (&'static str, Value) {
    use utils::mcp_error::{Category, Diagnostic, Outcome};
    let diagnostic = Diagnostic::new(
        if unknown {
            Category::OutcomeUnknown
        } else {
            category
        },
        if unknown {
            Outcome::Unknown
        } else {
            Outcome::Failed
        },
    );
    let mut value = json!({"code":code,"error":diagnostic.value()});
    if let Some(id) = comment_id {
        value["comment_id"] = json!(id);
    }
    (if unknown { "uncertain" } else { "failed" }, value)
}

#[cfg(test)]
mod tests {
    use super::{
        super::{issue_write, runtime_write_tests::fixture, tests::settled_operation},
        *,
    };

    #[tokio::test]
    async fn one_off_posts_return_recoverable_ids_without_implicit_deduplication() {
        let (mut remote, auth, provider) = super::super::tests::fixture().await;
        let (board, _, _, target, issue) = fixture().await;
        remote.pool = board.pool;
        let http = super::super::environment_tests::serve(remote, auth).await;
        let post = "create_issue_comment";
        let input = json!({"project_id":target.project_id,"issue_id":issue,"message":"one-off"});
        let (status, _) = http
            .rpc(
                "read-only",
                "tools/call",
                json!({"name":post,"arguments":input}),
            )
            .await;
        assert_eq!(status, 403);
        for bad in [Value::Null, json!(""), json!("bad key"), json!("short")] {
            let mut invalid = input.clone();
            invalid["request_id"] = bad;
            assert_eq!(http.call("runtime", post, invalid).await["isError"], true);
        }
        let first = http.value(post, input.clone()).await;
        let id: Uuid = serde_json::from_value(first["request_id"].clone()).unwrap();
        assert_eq!(first["status"], "succeeded");
        let lookup = http.value("get_operation", json!({"request_id":id})).await;
        assert_eq!(lookup["result"], first["result"]);
        let mut replay = input.clone();
        replay["request_id"] = json!(id);
        assert_eq!(
            http.value(post, replay.clone()).await["result"],
            first["result"]
        );
        replay["message"] = json!("different");
        assert_eq!(http.call("runtime", post, replay).await["isError"], true);
        let second = http.value(post, input).await;
        assert_ne!(first["request_id"], second["request_id"]);
        assert_ne!(
            first["result"]["comment_id"],
            second["result"]["comment_id"]
        );
        let list = http
            .value(
                "list_issue_comments",
                json!({"issue_id":issue,"limit":10000}),
            )
            .await;
        assert_eq!(list["items"].as_array().unwrap().len(), 2);
        provider.abort();
    }

    #[tokio::test]
    async fn edits_enforce_owner_revision_receipts_and_preserve_review() {
        let (remote, _, principal, target, issue) = fixture().await;
        let before = revision(&remote, issue).await;
        let created = call(&remote, &principal, "create_issue_comment", json!({"project_id":target.project_id,"issue_id":issue,"request_id":Uuid::new_v4(),"message":"original","reviewer_label":"model","review_target":{"issue_id":issue,"revision":before}})).await.unwrap();
        let id = created["result"]["comment_id"].clone();
        let read = json!({"project_id":target.project_id,"issue_id":issue,"comment_id":id});
        let sibling = Uuid::new_v4();
        sqlx::query("INSERT INTO local_issues(id,project_id,issue_number,simple_id,status_id,title,sort_order) SELECT ?,project_id,2,'TEST-2',status_id,'sibling',0 FROM local_issues WHERE id=?").bind(sibling).bind(issue).execute(&remote.pool).await.unwrap();
        let crossed = json!({"project_id":target.project_id,"issue_id":sibling,"comment_id":id,"request_id":Uuid::new_v4(),"edit_token":"unused","message":"crossed"});
        assert_eq!(
            call(&remote, &principal, "update_issue_comment", crossed)
                .await
                .unwrap()["result"]["code"],
            "comment_owner_required"
        );
        let old = call(&remote, &principal, "get_issue_comment", read.clone())
            .await
            .unwrap();
        let input = json!({"project_id":target.project_id,"issue_id":issue,"comment_id":id,"request_id":Uuid::new_v4(),"edit_token":old["comment_revision"],"message":"corrected"});
        for scope in ["lvk:read", "lvk:write"] {
            let mut denied = principal.clone();
            denied.scopes.remove(scope);
            assert!(
                call(&remote, &denied, "update_issue_comment", input.clone())
                    .await
                    .is_err()
            );
        }
        for field in ["project_id", "issue_id"] {
            let mut bad = input.clone();
            bad[field] = json!(Uuid::new_v4());
            assert!(
                call(&remote, &principal, "update_issue_comment", bad)
                    .await
                    .is_err()
            );
        }
        for field in [
            "reviewer_label",
            "recorded_principal",
            "author_id",
            "review_target",
            "parent_id",
        ] {
            let mut spoof = input.clone();
            spoof[field] = json!("model");
            assert!(
                call(&remote, &principal, "update_issue_comment", spoof)
                    .await
                    .is_err()
            );
        }
        let mut stranger = principal.clone();
        stranger.subject.push_str("other");
        let denied = call(&remote, &stranger, "update_issue_comment", input.clone())
            .await
            .unwrap();
        assert_eq!(denied["result"]["code"], "comment_owner_required");
        let done = call(&remote, &principal, "update_issue_comment", input.clone())
            .await
            .unwrap();
        assert_eq!(done["status"], "succeeded");
        let after = call(&remote, &principal, "get_issue_comment", read.clone())
            .await
            .unwrap();
        assert_eq!(after["message_page"], "corrected");
        assert_ne!(after["comment_revision"], old["comment_revision"]);
        assert_eq!(
            call(&remote, &principal, "update_issue_comment", input.clone())
                .await
                .unwrap(),
            done
        );
        let mut stale = input.clone();
        stale["request_id"] = json!(Uuid::new_v4());
        assert_eq!(
            call(&remote, &principal, "update_issue_comment", stale)
                .await
                .unwrap()["result"]["code"],
            "comment_revision_conflict"
        );
        let mut changed = input.clone();
        changed["message"] = json!("different");
        assert!(
            call(&remote, &principal, "update_issue_comment", changed)
                .await
                .is_err()
        );
        let row = sqlx::query("SELECT target_revision,reviewer_label,recorded_principal FROM local_issue_comments WHERE id=?").bind(Uuid::parse_str(id.as_str().unwrap()).unwrap()).fetch_one(&remote.pool).await.unwrap();
        assert_eq!(row.get::<String, _>("target_revision"), before);
        assert_eq!(row.get::<String, _>("reviewer_label"), "model");
        assert_eq!(
            row.get::<String, _>("recorded_principal"),
            remote.principal_key(&principal)
        );
        assert_eq!(revision(&remote, issue).await, before);
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM agent_run_commands")
                .fetch_one(&remote.pool)
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM workspaces")
                .fetch_one(&remote.pool)
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM agent_runs")
                .fetch_one(&remote.pool)
                .await
                .unwrap(),
            1
        );
        sqlx::query("UPDATE local_issue_comments SET recorded_principal=NULL WHERE id=?")
            .bind(Uuid::parse_str(id.as_str().unwrap()).unwrap())
            .execute(&remote.pool)
            .await
            .unwrap();
        let mut legacy = input;
        legacy["request_id"] = json!(Uuid::new_v4());
        legacy["edit_token"] = after["comment_revision"].clone();
        assert_eq!(
            call(&remote, &principal, "update_issue_comment", legacy)
                .await
                .unwrap()["result"]["code"],
            "comment_owner_required"
        );
    }

    #[tokio::test]
    async fn concurrent_edits_cannot_overwrite_a_shared_revision() {
        use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
        let directory = tempfile::tempdir().unwrap();
        let pool = SqlitePoolOptions::new()
            .max_connections(3)
            .connect_with(
                SqliteConnectOptions::new()
                    .filename(directory.path().join("comments.sqlite"))
                    .create_if_missing(true)
                    .journal_mode(SqliteJournalMode::Wal)
                    .busy_timeout(std::time::Duration::from_secs(5)),
            )
            .await
            .unwrap();
        let (remote, _, principal, target, issue) =
            super::super::runtime_write_tests::fixture_with_pool(pool).await;
        let added = call(&remote,&principal,"create_issue_comment",json!({"project_id":target.project_id,"issue_id":issue,"request_id":Uuid::new_v4(),"message":"original"})).await.unwrap();
        let id = added["result"]["comment_id"].clone();
        let query = json!({"project_id":target.project_id,"issue_id":issue,"comment_id":id});
        let body = call(&remote, &principal, "get_issue_comment", query.clone())
            .await
            .unwrap();
        let a = json!({"project_id":target.project_id,"issue_id":issue,"comment_id":id,"request_id":Uuid::new_v4(),"edit_token":body["comment_revision"],"message":"first"});
        let mut b = a.clone();
        b["request_id"] = json!(Uuid::new_v4());
        b["message"] = json!("second");
        let (one, two) = tokio::join!(
            call(&remote, &principal, "update_issue_comment", a.clone()),
            call(&remote, &principal, "update_issue_comment", b.clone())
        );
        let one = one.unwrap();
        let two = two.unwrap();
        assert_eq!(
            [&one, &two]
                .iter()
                .filter(|r| r["status"] == "succeeded")
                .count(),
            1
        );
        let current = call(&remote, &principal, "get_issue_comment", query)
            .await
            .unwrap();
        assert_eq!(
            current["message_page"],
            if one["status"] == "succeeded" {
                a["message"].clone()
            } else {
                b["message"].clone()
            }
        );
        remote.pool.close().await;
    }

    async fn revision(remote: &Remote, issue: Uuid) -> String {
        sqlx::query_scalar("SELECT updated_at FROM local_issues WHERE id=?")
            .bind(issue)
            .fetch_one(&remote.pool)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn issue_activity_comments_stop_under_explicit_sort() {
        let (remote, _, principal, target, issue) = fixture().await;
        let before: f64 = sqlx::query_scalar("SELECT sort_order FROM local_issues WHERE id=?")
            .bind(issue)
            .fetch_one(&remote.pool)
            .await
            .unwrap();
        let preferences = json!({"type":"UI_PREFERENCES","data":{"kanban_project_view_preferences":{target.project_id.to_string():{"team":{"filters":{"sortField":"priority"}}}}}});
        sqlx::query("INSERT INTO scratch(id,scratch_type,payload) VALUES(?,'UI_PREFERENCES',?)")
            .bind(Uuid::from_u128(1))
            .bind(preferences.to_string())
            .execute(&remote.pool)
            .await
            .unwrap();
        let receipt = call(&remote, &principal, "create_issue_comment", json!({"project_id":target.project_id,"issue_id":issue,"request_id":Uuid::new_v4(),"message":"comment while sorted"})).await.unwrap();
        assert_eq!(receipt["status"], "succeeded");
        let after: f64 = sqlx::query_scalar("SELECT sort_order FROM local_issues WHERE id=?")
            .bind(issue)
            .fetch_one(&remote.pool)
            .await
            .unwrap();
        assert_eq!(before, after);
    }

    #[tokio::test]
    async fn independent_reviews_retry_paging_and_stale_targets_preserve_issue_and_runs() {
        let (remote, _, principal, target, issue) = fixture().await;
        let initial_order: f64 =
            sqlx::query_scalar("SELECT sort_order FROM local_issues WHERE id=?")
                .bind(issue)
                .fetch_one(&remote.pool)
                .await
                .unwrap();
        let rev = revision(&remote, issue).await;
        let make_input = |label: &str| json!({"project_id":target.project_id,"issue_id":issue,"request_id":Uuid::new_v4(),"message":"## Review\nIndependent opinion","reviewer_label":label,"review_target":{"issue_id":issue,"revision":rev}});
        let a = make_input("ChatGPT");
        let b = make_input("Dot");
        let (first, second) = tokio::join!(
            call(&remote, &principal, "create_issue_comment", a.clone()),
            call(&remote, &principal, "create_issue_comment", b.clone()),
        );
        assert_eq!(first.unwrap()["status"], "succeeded");
        assert_eq!(second.unwrap()["status"], "succeeded");
        let promoted: f64 = sqlx::query_scalar("SELECT sort_order FROM local_issues WHERE id=?")
            .bind(issue)
            .fetch_one(&remote.pool)
            .await
            .unwrap();
        assert_eq!(promoted, initial_order - 2.0);
        let retried = call(&remote, &principal, "create_issue_comment", a.clone())
            .await
            .unwrap();
        assert_eq!(retried["status"], "succeeded");
        assert_eq!(retried["result"]["targets_current_revision"], true);
        assert_eq!(retried["result"]["current_issue_revision"], rev);
        let replay_order: f64 =
            sqlx::query_scalar("SELECT sort_order FROM local_issues WHERE id=?")
                .bind(issue)
                .fetch_one(&remote.pool)
                .await
                .unwrap();
        assert_eq!(replay_order, promoted);
        let mut changed = a.clone();
        changed["review_target"]["revision"] = json!("2020-01-01 00:00:00");
        assert!(
            call(&remote, &principal, "create_issue_comment", changed)
                .await
                .is_err()
        );
        assert_eq!(revision(&remote, issue).await, rev);
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM local_issue_comments")
            .fetch_one(&remote.pool)
            .await
            .unwrap();
        assert_eq!(count, 2);
        let commands: i64 = sqlx::query_scalar("SELECT count(*) FROM agent_run_commands")
            .fetch_one(&remote.pool)
            .await
            .unwrap();
        assert_eq!(commands, 0);
        let workspaces: i64 = sqlx::query_scalar("SELECT count(*) FROM workspaces")
            .fetch_one(&remote.pool)
            .await
            .unwrap();
        assert_eq!(workspaces, 1);
        let runs: i64 =
            sqlx::query_scalar("SELECT count(*) FROM agent_runs WHERE status='running'")
                .fetch_one(&remote.pool)
                .await
                .unwrap();
        assert_eq!(runs, 1);

        let page_args = json!({"project_id":target.project_id,"issue_id":issue,"limit":1});
        let mut reader = principal.clone();
        reader.scopes.remove("lvk:write");
        let first_page = call(&remote, &reader, "list_issue_comments", page_args.clone())
            .await
            .unwrap();
        assert_eq!(first_page["has_more"], true);
        assert_eq!(first_page["items"][0]["targets_current_revision"], true);
        assert_eq!(
            first_page["items"][0]["recorded_principal"],
            remote.principal_key(&principal)
        );
        let mut next_args = page_args.clone();
        next_args["cursor"] = first_page["next_cursor"].clone();
        let second_page = call(&remote, &reader, "list_issue_comments", next_args)
            .await
            .unwrap();
        assert_eq!(second_page["has_more"], false);
        assert_ne!(first_page["items"][0]["id"], second_page["items"][0]["id"]);

        let observed = super::super::read::call(
            &remote,
            "get_issue",
            json!({"project_id":target.project_id,"issue_id":issue}),
        )
        .await
        .unwrap();
        let update_id = Uuid::new_v4();
        issue_write::call(&remote, &principal, "update_issue", json!({"project_id":target.project_id,"issue_id":issue,"request_id":update_id,"edit_token":observed["edit_token"],"description":"revised requirements"})).await.unwrap();
        let updated = settled_operation(&remote, &principal, target.project_id, update_id).await;
        assert_eq!(updated["status"], "succeeded");
        let new_rev = revision(&remote, issue).await;
        assert_ne!(new_rev, rev);
        let lookup = settled_operation(
            &remote,
            &principal,
            target.project_id,
            serde_json::from_value(a["request_id"].clone()).unwrap(),
        )
        .await;
        let replay = call(&remote, &principal, "create_issue_comment", a)
            .await
            .unwrap();
        assert_eq!(lookup["result"], retried["result"]);
        assert_eq!(replay["result"], retried["result"]);
        let stale_review = call(
            &remote,
            &principal,
            "create_issue_comment",
            make_input("Claude"),
        )
        .await
        .unwrap();
        assert_eq!(stale_review["status"], "succeeded");
        assert_eq!(stale_review["result"]["target_revision"], rev);
        assert_eq!(stale_review["result"]["targets_current_revision"], false);
        assert_eq!(stale_review["result"]["current_issue_revision"], new_rev);
        let all = call(
            &remote,
            &reader,
            "list_issue_comments",
            json!({"project_id":target.project_id,"issue_id":issue}),
        )
        .await
        .unwrap();
        assert_eq!(all["items"].as_array().unwrap().len(), 3);
        assert!(
            all["items"]
                .as_array()
                .unwrap()
                .iter()
                .all(|item| item["targets_current_revision"] == false)
        );
        assert_eq!(revision(&remote, issue).await, new_rev);
        let conflict_id = Uuid::new_v4();
        issue_write::call(&remote, &principal, "update_issue", json!({"project_id":target.project_id,"issue_id":issue,"request_id":conflict_id,"edit_token":observed["edit_token"],"description":"must not replace"})).await.unwrap();
        let conflict = settled_operation(&remote, &principal, target.project_id, conflict_id).await;
        assert_eq!(conflict["result"]["code"], "revision_conflict");
    }

    #[tokio::test]
    async fn comments_enforce_scope_project_issue_and_target_boundaries() {
        let (remote, _, principal, target, issue) = fixture().await;
        let input = json!({"project_id":target.project_id,"issue_id":issue,"request_id":Uuid::new_v4(),"message":"ordinary comment"});
        let mut reader = principal.clone();
        reader.scopes.remove("lvk:write");
        assert!(
            call(&remote, &reader, "create_issue_comment", input.clone())
                .await
                .is_err()
        );
        reader.scopes.clear();
        assert!(
            call(
                &remote,
                &reader,
                "list_issue_comments",
                json!({"project_id":target.project_id,"issue_id":issue})
            )
            .await
            .is_err()
        );
        for field in ["project_id", "issue_id"] {
            let mut other = input.clone();
            other[field] = json!(Uuid::new_v4());
            assert!(
                call(&remote, &principal, "create_issue_comment", other.clone())
                    .await
                    .is_err()
            );
            other.as_object_mut().unwrap().remove("request_id");
            other.as_object_mut().unwrap().remove("message");
            assert!(
                call(&remote, &principal, "list_issue_comments", other)
                    .await
                    .is_err()
            );
        }
        let mut review = input.clone();
        review["reviewer_label"] = json!("Unverified model");
        assert!(
            call(&remote, &principal, "create_issue_comment", review.clone())
                .await
                .is_err()
        );
        review["review_target"] =
            json!({"issue_id":Uuid::new_v4(),"revision":revision(&remote, issue).await});
        assert!(
            call(&remote, &principal, "create_issue_comment", review)
                .await
                .is_err()
        );
        let ordinary = call(&remote, &principal, "create_issue_comment", input)
            .await
            .unwrap();
        assert_eq!(ordinary["status"], "succeeded");
        assert!(ordinary["result"]["target_revision"].is_null());
        assert!(ordinary["result"].get("targets_current_revision").is_none());
        assert!(ordinary["result"].get("current_issue_revision").is_none());
        for extra in [
            json!({"limit":0}),
            json!({"limit":-1}),
            json!({"cursor":Uuid::new_v4()}),
        ] {
            let mut query = json!({"project_id":target.project_id,"issue_id":issue});
            query
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            assert!(
                call(&remote, &principal, "list_issue_comments", query)
                    .await
                    .is_err()
            );
        }
    }
    #[tokio::test]
    async fn existing_foreign_issues_and_comment_cursors_are_rejected() {
        let (remote, _, principal, target, issue) = fixture().await;
        let foreign_project = Uuid::new_v4();
        let foreign_status = Uuid::new_v4();
        let foreign_issue = Uuid::new_v4();
        let sibling = Uuid::new_v4();
        let foreign_comment = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,name,key) VALUES(?,'foreign','FOREIGN')")
            .bind(foreign_project)
            .execute(&remote.pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO local_project_statuses(id,project_id,name,color,sort_order) VALUES(?,?,'Todo','blue',0)").bind(foreign_status).bind(foreign_project).execute(&remote.pool).await.unwrap();
        sqlx::query("INSERT INTO local_issues(id,project_id,issue_number,simple_id,status_id,title,sort_order) VALUES(?,?,1,'FOREIGN-1',?,'foreign',0)").bind(foreign_issue).bind(foreign_project).bind(foreign_status).execute(&remote.pool).await.unwrap();
        sqlx::query("INSERT INTO local_issues(id,project_id,issue_number,simple_id,status_id,title,sort_order) SELECT ?,project_id,2,'TEST-2',status_id,'sibling',0 FROM local_issues WHERE id=?").bind(sibling).bind(issue).execute(&remote.pool).await.unwrap();
        sqlx::query(
            "INSERT INTO local_issue_comments(id,issue_id,message) VALUES(?,?,'sibling comment')",
        )
        .bind(foreign_comment)
        .bind(sibling)
        .execute(&remote.pool)
        .await
        .unwrap();
        for project in [target.project_id, foreign_project] {
            assert!(call(&remote, &principal, "update_issue_comment", json!({"project_id":project,"issue_id":foreign_issue,"comment_id":foreign_comment,"request_id":Uuid::new_v4(),"edit_token":"unused","message":"must not cross boundary"})).await.is_err());
            let read = json!({"project_id":project,"issue_id":foreign_issue});
            assert!(
                call(&remote, &principal, "list_issue_comments", read.clone())
                    .await
                    .is_err()
            );
            let mut write = read;
            write["request_id"] = json!(Uuid::new_v4());
            write["message"] = json!("must not cross boundary");
            assert!(
                call(&remote, &principal, "create_issue_comment", write)
                    .await
                    .is_err()
            );
        }
        assert!(
            call(
                &remote,
                &principal,
                "list_issue_comments",
                json!({"project_id":target.project_id,"issue_id":issue,"cursor":foreign_comment})
            )
            .await
            .is_err()
        );
        assert!(call(&remote, &principal, "get_issue_comment", json!({"project_id":target.project_id,"issue_id":issue,"comment_id":foreign_comment})).await.is_err());
        assert!(call(&remote, &principal, "get_issue_comment", json!({"project_id":foreign_project,"issue_id":sibling,"comment_id":foreign_comment})).await.is_err());
        assert!(call(&remote, &principal, "create_issue_comment", json!({"project_id":target.project_id,"issue_id":issue,"request_id":Uuid::new_v4(),"message":"wrong target","reviewer_label":"Dot","review_target":{"issue_id":sibling,"revision":revision(&remote,sibling).await}})).await.is_err());
    }
    #[tokio::test]
    async fn authenticated_actor_is_preserved_by_the_receipt_task() {
        use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
        use rsa::{
            RsaPrivateKey,
            pkcs8::{EncodePrivateKey, LineEnding},
            traits::PublicKeyParts,
        };
        let (mut remote, _, _, target, issue) = fixture().await;
        let key = RsaPrivateKey::new(&mut rand::rngs::OsRng, 2048).unwrap();
        let jwks = json!({"keys":[{"kty":"RSA","kid":"test","use":"sig","alg":"RS256","n":URL_SAFE_NO_PAD.encode(key.n().to_bytes_be()),"e":URL_SAFE_NO_PAD.encode(key.e().to_bytes_be())}]});
        let directory = tempfile::tempdir().unwrap();
        let auth_pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        let access =
            server_access::test_support::access(auth_pool, directory.path().into(), jwks).await;
        let mut header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::RS256);
        header.kid = Some("test".into());
        let pem = key.to_pkcs8_pem(LineEnding::LF).unwrap();
        let token = jsonwebtoken::encode(&header, &json!({"iss":"https://fixture.auth0.com/","sub":"member","aud":access.resource(),"exp":server_access::now()+300,"scope":"lvk:read lvk:write"}), &jsonwebtoken::EncodingKey::from_rsa_pem(pem.as_bytes()).unwrap()).unwrap();
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(
            axum::http::header::AUTHORIZATION,
            format!("Bearer {token}").parse().unwrap(),
        );
        let actor = access.authenticate_mcp(&headers).await.unwrap();
        std::sync::Arc::make_mut(&mut remote.config).issuer = actor.issuer.clone();
        let principal = Principal {
            subject: actor.subject.clone(),
            scopes: actor.scopes.clone(),
        };
        let actor_id = actor.user_id;
        let input = json!({"project_id":target.project_id,"issue_id":issue,"request_id":Uuid::new_v4(),"message":"fixture opinion","reviewer_label":"Self-reported AI","review_target":{"issue_id":issue,"revision":revision(&remote,issue).await}});
        let result = server_access::ACTOR
            .scope(
                actor.clone(),
                call(&remote, &principal, "create_issue_comment", input),
            )
            .await
            .unwrap();
        assert_eq!(result["status"], "succeeded");
        let read = json!({"project_id":target.project_id,"issue_id":issue,"comment_id":result["result"]["comment_id"]});
        let body = call(&remote, &principal, "get_issue_comment", read)
            .await
            .unwrap();
        let edit_input = json!({"project_id":target.project_id,"issue_id":issue,"comment_id":result["result"]["comment_id"],"request_id":Uuid::new_v4(),"message":"authenticated correction","edit_token":body["edit_token"]});
        let edited = server_access::ACTOR
            .scope(
                actor,
                call(&remote, &principal, "update_issue_comment", edit_input),
            )
            .await
            .unwrap();
        assert_eq!(edited["status"], "succeeded");
        let row = sqlx::query(
            "SELECT author_id,recorded_principal,reviewer_label FROM local_issue_comments",
        )
        .fetch_one(&remote.pool)
        .await
        .unwrap();
        assert_eq!(row.try_get::<Uuid, _>("author_id").unwrap(), actor_id);
        assert_eq!(
            row.try_get::<String, _>("recorded_principal").unwrap(),
            remote.principal_key(&principal)
        );
        assert_eq!(
            row.try_get::<String, _>("reviewer_label").unwrap(),
            "Self-reported AI"
        );
    }
    #[tokio::test]
    async fn bounded_comment_pages_reconstruct_unicode_and_detect_edits() {
        let (remote, _, principal, target, issue) = fixture().await;
        let mut originals = Vec::new();
        for label in ["A", "B", "C"] {
            let body = "😀".repeat(16000);
            let result = call(&remote, &principal, "create_issue_comment", json!({"project_id":target.project_id,"issue_id":issue,"request_id":Uuid::new_v4(),"message":body,"reviewer_label":label,"review_target":{"issue_id":issue,"revision":revision(&remote,issue).await}})).await.unwrap();
            originals.push((
                Uuid::parse_str(result["result"]["comment_id"].as_str().unwrap()).unwrap(),
                body,
            ));
        }
        let legacy = Uuid::new_v4();
        let long = "界😀e\u{301}\0\u{1}\n".repeat(6000);
        sqlx::query("INSERT INTO local_issue_comments(id,issue_id,message) VALUES(?,?,?)")
            .bind(legacy)
            .bind(issue)
            .bind(&long)
            .execute(&remote.pool)
            .await
            .unwrap();
        originals.push((legacy, long));
        let before = revision(&remote, issue).await;
        let listed = call(
            &remote,
            &principal,
            "list_issue_comments",
            json!({"project_id":target.project_id,"issue_id":issue,"limit":50}),
        )
        .await
        .unwrap();
        let items = listed["items"].as_array().unwrap();
        assert!(items.iter().all(|item| item["message_truncated"] == true));
        assert!(items.iter().all(|item| item["message"].is_null()));
        assert!(listed.to_string().len() < 12800 * 6 + 50000);
        for (id, body) in &originals {
            let mut offset = 0u64;
            let mut expected = Value::Null;
            let mut reconstructed = String::new();
            loop {
                let page = call(&remote,&principal,"get_issue_comment",json!({"project_id":target.project_id,"issue_id":issue,"comment_id":id,"offset":offset,"limit":997,"expected_comment_revision":expected})).await.unwrap();
                let text = page["message_page"].as_str().unwrap();
                assert!(text.chars().count() <= 997);
                assert!(page.to_string().len() < 997 * 6 + 1000);
                reconstructed.push_str(text);
                expected = page["comment_revision"].clone();
                offset += text.chars().count() as u64;
                if !page["has_more"].as_bool().unwrap() {
                    break;
                }
                assert_eq!(page["next_offset"], offset);
            }
            assert_eq!(&reconstructed, body);
            let end = call(&remote,&principal,"get_issue_comment",json!({"project_id":target.project_id,"issue_id":issue,"comment_id":id,"offset":offset,"expected_comment_revision":expected})).await.unwrap();
            assert_eq!(end["message_page"], "");
            assert!(end["next_offset"].is_null());
        }
        let input =
            json!({"project_id":target.project_id,"issue_id":issue,"comment_id":legacy,"limit":1});
        let first = call(&remote, &principal, "get_issue_comment", input.clone())
            .await
            .unwrap();
        let mut oversized = input.clone();
        oversized["limit"] = json!(u64::MAX);
        let capped = call(&remote, &principal, "get_issue_comment", oversized)
            .await
            .unwrap();
        assert_eq!(
            capped["message_page"].as_str().unwrap().chars().count(),
            16000
        );
        assert_eq!(capped["next_offset"], 16000);
        // Same timestamp, same length: content identity must still detect editing.
        sqlx::query("UPDATE local_issue_comments SET message=? WHERE id=?")
            .bind("改😀e\u{301}\0\u{1}\n".repeat(6000))
            .bind(legacy)
            .execute(&remote.pool)
            .await
            .unwrap();
        let mut next = input.clone();
        next["offset"] = json!(1);
        next["expected_comment_revision"] = first["comment_revision"].clone();
        let error = call(&remote, &principal, "get_issue_comment", next)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("revision mismatch"));
        for bad in [
            json!({"limit":0}),
            json!({"limit":0.5}),
            json!({"offset":1}),
            json!({"offset":999999,"expected_comment_revision":"bad"}),
            json!({"issue_id":Uuid::new_v4()}),
            json!({"project_id":Uuid::new_v4()}),
            json!({"comment_id":Uuid::new_v4()}),
        ] {
            let mut args = input.clone();
            args.as_object_mut()
                .unwrap()
                .extend(bad.as_object().unwrap().clone());
            assert!(
                call(&remote, &principal, "get_issue_comment", args)
                    .await
                    .is_err()
            );
        }
        let fresh = call(&remote, &principal, "get_issue_comment", input.clone())
            .await
            .unwrap();
        let mut outside = input.clone();
        outside["offset"] = json!(999999);
        outside["expected_comment_revision"] = fresh["comment_revision"].clone();
        assert!(
            call(&remote, &principal, "get_issue_comment", outside)
                .await
                .unwrap_err()
                .to_string()
                .contains("outside")
        );
        let mut denied = principal.clone();
        denied.scopes.clear();
        assert!(
            call(&remote, &denied, "get_issue_comment", input)
                .await
                .is_err()
        );
        assert_eq!(revision(&remote, issue).await, before);
    }
}
