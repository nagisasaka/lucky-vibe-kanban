//! Manual Issue body versions. Viewing and editing never launch or steer runs.
use anyhow::ensure;
use api_types::{
    issue::UpdateIssueRequest,
    issue_search_mcp::{McpDiffIssueVersionsArgs, McpGetIssueVersionArgs},
};
use axum::{Json, http::StatusCode};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, Utc};
use rmcp::model::Tool;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use utils::mcp_error::Category;
use uuid::Uuid;

use super::{
    Remote,
    auth::Principal,
    board_input, errors,
    operations::{Operations, Receipt},
    read::{arguments, definition},
};
use crate::{error::ApiError, routes::local_remote::issue_versions as versions};

pub(super) const SET_ACCEPTANCE_RESULT: &str = "set_issue_acceptance_result";

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ReadArgs {
    project_id: Uuid,
    issue_id: Uuid,
    /// Include each version's description. Omit for a lightweight list of versions.
    #[serde(default)]
    include_description: bool,
    cursor: Option<Uuid>,
    #[serde(default = "super::default_limit")]
    limit: u32,
}
#[derive(Clone, Copy, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CreateArgs {
    project_id: Uuid,
    issue_id: Uuid,
    request_id: Uuid,
    source_version_id: Uuid,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct EditArgs {
    project_id: Uuid,
    issue_id: Uuid,
    request_id: Uuid,
    version_id: Uuid,
    /// Pass through the edit_token returned by get_issue_version.
    edit_token: String,
    /// Omit to keep the saved description. An empty string clears it.
    description: Option<String>,
    /// Expected conditions for accepting the implementation. Empty clears the field.
    #[schemars(length(max = 64000))]
    acceptance_criteria: Option<String>,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SetAcceptanceResultArgs {
    project_id: Uuid,
    issue_id: Uuid,
    request_id: Uuid,
    /// Omit or use null for the observed current version. Supply a UUID to target that exact version.
    version_id: Option<Uuid>,
    /// Pass through edit_token from get_issue for the current version, or get_issue_version for an explicit UUID.
    edit_token: String,
    /// Verification evidence, limitations and rationale. An empty string clears the result.
    #[schemars(length(max = 64000))]
    acceptance_result: String,
}

#[derive(Deserialize, Serialize)]
pub(super) struct EditObservation {
    pub project: Uuid,
    pub issue: Uuid,
    pub version: Uuid,
    pub spec_revision: i64,
    pub result_time: Option<String>,
    pub issue_revision: Option<String>,
}

impl EditObservation {
    pub fn encode(self) -> String {
        URL_SAFE_NO_PAD.encode(serde_json::to_vec(&self).expect("Issue edit observation"))
    }

    fn decode(value: &str, project: Uuid, issue: Uuid) -> Result<Self, ApiError> {
        let invalid =
            || ApiError::BadRequest("Read this Issue again and pass its edit_token".into());
        if value.len() > 2048 {
            return Err(invalid());
        }
        let bytes = URL_SAFE_NO_PAD.decode(value).map_err(|_| invalid())?;
        let observation: Self = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
        if observation.project != project || observation.issue != issue {
            return Err(ApiError::Conflict(
                "Edit token targets another Issue; re-read before applying changes".into(),
            ));
        }
        Ok(observation)
    }

    fn for_version(
        token: &str,
        project: Uuid,
        issue: Uuid,
        version: Uuid,
    ) -> Result<Self, ApiError> {
        let observation = Self::decode(token, project, issue)?;
        if observation.version != version || observation.issue_revision.is_some() {
            return Err(ApiError::Conflict(
                "Read the specified version again and apply your changes with its edit_token"
                    .into(),
            ));
        }
        Ok(observation)
    }

    fn issue_revision(&self) -> Result<DateTime<Utc>, ApiError> {
        let issue_revision = self.issue_revision.as_deref().ok_or_else(|| {
            ApiError::BadRequest("Use the edit_token from get_issue for Issue updates".into())
        })?;
        super::issue_mutations::parse_revision(issue_revision)
            .map_err(|_| ApiError::BadRequest("Invalid Issue edit token; re-read the Issue".into()))
    }

    pub(super) fn current_patch(
        token: &str,
        project: Uuid,
        issue: Uuid,
        changes: &mut UpdateIssueRequest,
    ) -> Result<DateTime<Utc>, ApiError> {
        let observation = Self::decode(token, project, issue)?;
        let revision = observation.issue_revision()?;
        if changes.description.is_some() || changes.acceptance_criteria.is_some() {
            changes.expected_version_id = Some(observation.version);
            changes.expected_version_revision = Some(observation.spec_revision);
        }
        Ok(revision)
    }
}

pub(super) fn tools() -> Vec<Tool> {
    let mut tools = vec![
        definition::<ReadArgs>(
            "list_issue_versions",
            "List IDs and numbers of saved versions and identify the latest version. Follow next_cursor. Set include_description for bodies within the page budget; read get_issue_version when description_omitted is true.",
        ),
        definition::<McpGetIssueVersionArgs>(
            "get_issue_version",
            "Read a version's body and acceptance criteria by default, or section=acceptance_result for evidence. Continue with next_offset and page_revision as expected_revision.",
        ),
        definition::<McpDiffIssueVersionsArgs>(
            "diff_issue_versions",
            "Compare two saved specifications (body and acceptance criteria). Omit both IDs to compare the previous numbered version to the latest version. Continue with the returned IDs and revisions. Review targets do not identify historical snapshots.",
        ),
        definition::<CreateArgs>(
            "create_issue_version",
            "Copy the saved body and acceptance criteria of source_version_id into the next numbered version. It becomes the current specification. Does not start execution. Reuse the same request_id after response loss. Receipt contains metadata only; use get_issue_version for a body.",
        ),
        definition::<EditArgs>(
            "update_issue_version",
            "Edit the specification or acceptance criteria of a specific version using its edit_token. Use update_issue for routine edits to the current specification. Save acceptance results separately with set_issue_acceptance_result. Use get_issue_version to read the saved text. Editing does not create a version or steer a Run.",
        ),
        definition::<SetAcceptanceResultArgs>(
            SET_ACCEPTANCE_RESULT,
            "Set or clear the acceptance result for one Issue version. Omit version_id to target the current version observed by get_issue, or supply a version UUID from get_issue_version. Save status, specification, and other Issue changes in separate calls; these calls do not commit atomically together. Read the saved text with section=acceptance_result in get_issue for the current version or get_issue_version for a specific version. If the outcome of a pre-split update_issue or update_issue_version call with acceptance_result is unknown, use get_operation with the original request_id. The current argument validation rejects those old requests.",
        ),
    ];
    for tool in tools.iter_mut().filter(|tool| !is_read(&tool.name)) {
        let mut value = serde_json::to_value(&*tool).expect("tool");
        value["annotations"] = json!({"readOnlyHint":false,"destructiveHint":true,"idempotentHint":true,"openWorldHint":false});
        value["_meta"] =
            json!({"securitySchemes":[{"type":"oauth2","scopes":["lvk:read","lvk:write"]}]});
        *tool = serde_json::from_value(value).expect("tool");
    }
    tools
}

pub(super) fn is_read(name: &str) -> bool {
    matches!(
        name,
        "list_issue_versions" | "get_issue_version" | "diff_issue_versions"
    )
}

pub(super) async fn replay_inferred_issue(
    remote: &Remote,
    principal: &Principal,
    input: &Value,
) -> anyhow::Result<Option<Receipt>> {
    if !input["issue_id"].is_null()
        || input["version_id"]
            .as_str()
            .is_none_or(|id| id.parse::<Uuid>().is_err())
    {
        return Ok(None);
    }
    let Some(request_id) = input["request_id"].as_str().and_then(|id| id.parse().ok()) else {
        return Ok(None);
    };
    let receipt = remote
        .operations()
        .find_by_request(&remote.principal_key(principal), request_id)
        .await?;
    let Some(receipt) = receipt.filter(|receipt| receipt.operation == SET_ACCEPTANCE_RESULT) else {
        return Ok(None);
    };
    // Reconstruct the original canonical input even after the version has been deleted.
    // Only the authenticated owner's receipt can supply the inferred identities.
    let project = receipt.project_id.ok_or_else(errors::unknown)?;
    let targets: Value = serde_json::from_str(&receipt.targets).map_err(|_| errors::unknown())?;
    let issue: Uuid =
        serde_json::from_value(targets["issue_id"].clone()).map_err(|_| errors::unknown())?;
    let mut resolved = input.clone();
    resolved["issue_id"] = json!(issue);
    if resolved["project_id"].is_null() {
        resolved["project_id"] = json!(project);
    }
    board_input::resolve(
        remote,
        &mut *remote.pool.acquire().await?,
        SET_ACCEPTANCE_RESULT,
        &mut resolved,
        None,
    )
    .await?;
    let args: SetAcceptanceResultArgs = arguments(resolved.clone())?;
    receipt.check_replay(SET_ACCEPTANCE_RESULT, &resolved)?;
    ensure!(args.project_id == project, errors::unknown());
    Ok(Some(receipt))
}

async fn scoped<'e>(
    executor: impl sqlx::Executor<'e, Database = sqlx::Sqlite>,
    project: Uuid,
    issue: Uuid,
) -> Result<(), ApiError> {
    let exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM local_issues WHERE id=? AND project_id=?)")
            .bind(issue)
            .bind(project)
            .fetch_one(executor)
            .await?;
    if !exists {
        return Err(ApiError::BadRequest("Issue not found".into()));
    }
    Ok(())
}

async fn execute(
    remote: &Remote,
    principal: String,
    name: &str,
    input: Value,
) -> anyhow::Result<Value> {
    let store = remote.operations();
    let project: Uuid =
        serde_json::from_value(input.get("project_id").cloned().unwrap_or(Value::Null))
            .map_err(|_| ApiError::BadRequest("Project required".into()))?;
    let issue: Uuid = serde_json::from_value(input.get("issue_id").cloned().unwrap_or(Value::Null))
        .map_err(|_| ApiError::BadRequest("Issue required".into()))?;
    if is_read(name) {
        return match name {
            "list_issue_versions" => list(&store.pool, arguments(input)?).await,
            "get_issue_version" => detail(&store.pool, arguments(input)?).await,
            "diff_issue_versions" => diff(&store.pool, arguments(input)?).await,
            _ => unreachable!("read-only version tool"),
        };
    }
    let receipt = match name {
        "create_issue_version" => {
            let args: CreateArgs = arguments(input.clone())?;
            clone_receipt(store, principal, args, input).await?
        }
        "update_issue_version" | SET_ACCEPTANCE_RESULT => {
            let (request_id, version, require_current, patch) = if name == "update_issue_version" {
                let args: EditArgs = arguments(input.clone())?;
                ensure!(
                    args.description.is_some() || args.acceptance_criteria.is_some(),
                    super::errors::rejection_with_message(
                        Category::Validation,
                        "No version changes supplied"
                    )
                );
                let observation = EditObservation::for_version(
                    &args.edit_token,
                    args.project_id,
                    args.issue_id,
                    args.version_id,
                )?;
                (
                    args.request_id,
                    observation.version,
                    false,
                    versions::EditVersion {
                        expected_revision: observation.spec_revision,
                        description: args.description.map(Some),
                        acceptance_criteria: args.acceptance_criteria,
                        ..Default::default()
                    },
                )
            } else {
                let args: SetAcceptanceResultArgs = arguments(input.clone())?;
                let observation = match args.version_id {
                    Some(version) => EditObservation::for_version(
                        &args.edit_token,
                        args.project_id,
                        args.issue_id,
                        version,
                    )?,
                    None => {
                        let observation = EditObservation::decode(
                            &args.edit_token,
                            args.project_id,
                            args.issue_id,
                        )?;
                        observation.issue_revision()?;
                        observation
                    }
                };
                (
                    args.request_id,
                    observation.version,
                    args.version_id.is_none(),
                    versions::EditVersion {
                        expected_revision: observation.spec_revision,
                        acceptance_result: Some(args.acceptance_result),
                        expected_acceptance_result_updated_at: Some(observation.result_time),
                        ..Default::default()
                    },
                )
            };
            let owned = store.clone();
            store
                .submit_and_wait(
                    principal,
                    request_id,
                    project,
                    name.into(),
                    input,
                    json!({"project_id":project,"issue_id":issue,"version_id":version}),
                    move |id| async move {
                        let result = async {
                            let mut tx = owned.pool.begin_with("BEGIN IMMEDIATE").await?;
                            scoped(&mut *tx, project, issue).await?;
                            if require_current && versions::pointer_on(&mut tx, issue).await? != version {
                                return Err(ApiError::Conflict(
                                    "Current Issue version changed; re-read the Issue before saving the result".into(),
                                ).into());
                            }
                            let (state, search_changed) = versions::edit_on(
                                &mut tx, issue, version, patch, false,
                            )
                            .await?;
                            let value =
                                json!({"state":state.metadata(),"implementation_started":false});
                            owned.succeed_in(&mut tx, id, &value).await?;
                            if search_changed {
                                db::issue_search::commit(tx, &owned.pool).await
                            } else {
                                tx.commit().await
                            }
                            .map_err(crate::routes::local_remote::issue_commit_failure)?;
                            Ok(state)
                        }
                        .await;
                        version_result(result)
                    },
                )
                .await?
        }
        _ => return Err(ApiError::BadRequest("Unknown version operation".into()).into()),
    };
    Ok(remote.receipt_value(receipt))
}

fn version_result(
    result: Result<versions::VersionState, crate::routes::local_remote::IssueMutationError>,
) -> (&'static str, Value) {
    match result {
        Ok(state) => (
            "succeeded",
            json!({"state": state.metadata(), "implementation_started": false}),
        ),
        Err(error) => super::issue_mutations::domain_failure(error),
    }
}

const CLONE_NOT_CREATED: &str = "clone_not_created";

async fn commit_clone(
    pool: &sqlx::SqlitePool,
    process: Uuid,
    args: CreateArgs,
    id: Uuid,
) -> Result<versions::VersionState, crate::routes::local_remote::IssueMutationError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    // Recovery uses the same writer lock to close the receipt. A delayed worker
    // must pass this check in the very transaction that would create the version.
    let running: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM remote_mcp_operations
         WHERE id=? AND process_instance=? AND operation='create_issue_version' AND status='running')",
    )
    .bind(id)
    .bind(process)
    .fetch_one(&mut *tx)
    .await?;
    if !running {
        return Err(ApiError::Conflict("Clone receipt is closed".into()).into());
    }
    let state = versions::clone_on(
        &mut tx,
        args.project_id,
        args.issue_id,
        args.source_version_id,
        id,
    )
    .await?;
    let result = json!({"state": state.metadata(), "implementation_started": false});
    sqlx::query_scalar::<_, Uuid>(
        "UPDATE remote_mcp_operations SET status='succeeded',result=?,
         updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE id=? RETURNING id",
    )
    .bind(result.to_string())
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    db::issue_search::commit(tx, pool)
        .await
        .map_err(crate::routes::local_remote::issue_commit_failure)?;
    Ok(state)
}

async fn clone_receipt(
    store: Operations,
    principal: String,
    args: CreateArgs,
    input: Value,
) -> anyhow::Result<Receipt> {
    let pool = store.pool.clone();
    let process = store.process_instance;
    let receipt = store.submit_and_wait(
        principal, args.request_id, args.project_id, "create_issue_version".into(), input,
        json!({"project_id": args.project_id, "issue_id": args.issue_id, "source_version_id": args.source_version_id, "atomic_clone": true}),
        move |id| async move { version_result(commit_clone(&pool, process, args, id).await) },
    ).await?;
    reconcile_clone(&store.pool, receipt, true).await
}

pub(super) async fn reconcile_clone(
    pool: &sqlx::SqlitePool,
    mut receipt: Receipt,
    close_if_uncommitted: bool,
) -> anyhow::Result<Receipt> {
    if receipt.status != "uncertain" || receipt.operation != "create_issue_version" {
        return Ok(receipt);
    }
    let targets: Value = serde_json::from_str(&receipt.targets)?;
    if targets["atomic_clone"] != true {
        return Ok(receipt);
    }
    let mut tx = if close_if_uncommitted {
        pool.begin_with("BEGIN IMMEDIATE").await?
    } else {
        pool.begin().await?
    };
    let (status, result, updated_at): (String, Option<String>, String) =
        sqlx::query_as("SELECT status,result,updated_at FROM remote_mcp_operations WHERE id=?")
            .bind(receipt.id)
            .fetch_one(&mut *tx)
            .await?;
    if matches!(status.as_str(), "succeeded" | "failed") {
        // A worker may have committed while recovery was acquiring the lock.
        receipt.status = status;
        receipt.result = result;
        receipt.updated_at = updated_at;
    } else if close_if_uncommitted {
        // Success and the new version commit together. Closing the receipt
        // under the writer lock also prevents any delayed writer from committing.
        let result = json!({
            "code": CLONE_NOT_CREATED,
            "message": "No version was created. Submit a new request to duplicate the version."
        })
        .to_string();
        receipt.updated_at = sqlx::query_scalar(
            "UPDATE remote_mcp_operations SET status='failed',result=?,
             updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE id=? RETURNING updated_at",
        )
        .bind(&result)
        .bind(receipt.id)
        .fetch_one(&mut *tx)
        .await?;
        receipt.status = "failed".into();
        receipt.result = Some(result);
    }
    tx.commit().await?;
    Ok(receipt)
}

pub(crate) async fn board_clone(
    pool: &sqlx::SqlitePool,
    actor: &server_access::Principal,
    issue: Uuid,
    request: versions::CreateVersion,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let project: Uuid = sqlx::query_scalar("SELECT project_id FROM local_issues WHERE id=?")
        .bind(issue)
        .fetch_optional(pool)
        .await?
        .ok_or_else(|| ApiError::BadRequest("Issue not found".into()))?;
    let args = CreateArgs {
        project_id: project,
        issue_id: issue,
        request_id: request.request_id,
        source_version_id: request.source_version_id,
    };
    let input = json!({"project_id":project,"issue_id":issue,"request_id":request.request_id,"source_version_id":request.source_version_id});
    let store = Operations {
        pool: pool.clone(),
        process_instance: *super::PROCESS_INSTANCE.get_or_init(Uuid::new_v4),
    };
    let principal = json!(["board", actor.issuer, actor.user_id]).to_string();
    let receipt = clone_receipt(store, principal, args, input)
        .await
        .map_err(|error| {
            let diagnostic = super::errors::diagnostic(&error, true);
            if diagnostic.category == Category::Conflict {
                ApiError::Conflict("This request ID was already used with different inputs; inspect the original request.".into())
            } else {
                ApiError::BadGateway("Clone outcome unavailable; retry the same request".into())
            }
        })?;
    let result: Value = receipt
        .result
        .as_deref()
        .and_then(|raw| serde_json::from_str(raw).ok())
        .unwrap_or(Value::Null);
    match receipt.status.as_str() {
        "succeeded" if result["state"].is_object() => {
            Ok((StatusCode::OK, Json(result["state"].clone())))
        }
        "failed" if result.is_object() => {
            let (status, message) = if result["code"] == CLONE_NOT_CREATED {
                (
                    StatusCode::BAD_REQUEST,
                    "No version was created. Duplicate the version again to start a new request.",
                )
            } else if result["code"] == "revision_conflict" {
                (
                    StatusCode::CONFLICT,
                    "Issue cannot be cloned while reserved; retry after it is available.",
                )
            } else {
                (
                    StatusCode::BAD_REQUEST,
                    "Clone failed. Check the source and retry.",
                )
            };
            Ok((
                status,
                Json(json!({"message": message, "clone_not_created": true})),
            ))
        }
        _ => Err(ApiError::BadGateway(
            "Clone outcome unavailable; retry the same request".into(),
        )),
    }
}

async fn list(pool: &sqlx::SqlitePool, args: ReadArgs) -> anyhow::Result<Value> {
    const BUDGET: usize = 32768;
    ensure!(
        (1..=50).contains(&args.limit),
        super::errors::rejection(Category::Validation)
    );
    let mut tx = pool.begin().await?;
    scoped(&mut *tx, args.project_id, args.issue_id).await?;
    let current = versions::pointer_on(&mut tx, args.issue_id).await?;
    let after: i64 = match args.cursor {
        None => 0,
        Some(id) => sqlx::query_scalar(
            "SELECT version_number FROM issue_versions WHERE id=? AND issue_id=?",
        )
        .bind(id)
        .bind(args.issue_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| super::errors::rejection(Category::Conflict))?,
    };
    let rows = sqlx::query_as::<_,(Uuid,i64,i64,Option<String>,Option<String>,bool)>(
        "SELECT id,version_number,revision,acceptance_result_updated_at,
         CASE WHEN ?1 AND length(CAST(description AS BLOB)) <= ?2 THEN description END,
         coalesce(length(CAST(description AS BLOB)) > ?2,0)
         FROM issue_versions WHERE issue_id=?3 AND version_number>?4 ORDER BY version_number LIMIT ?5")
         .bind(args.include_description).bind(BUDGET as i64).bind(args.issue_id).bind(after)
         .bind(args.limit+1).fetch_all(&mut *tx).await?;
    tx.commit().await?;
    let mut more = rows.len() > args.limit as usize;
    let mut remaining = BUDGET;
    let mut items = Vec::new();
    for (id, version_number, revision, acceptance_result_updated_at, description, oversize) in
        rows.into_iter().take(args.limit as usize)
    {
        let version = versions::IssueVersion {
            id,
            issue_id: args.issue_id,
            version_number,
            revision,
            acceptance_result_updated_at,
            description,
        };
        let mut item = version.metadata();
        if args.include_description {
            item["description"] = json!(version.description);
            if oversize || serde_json::to_vec(&item)?.len() + 1 > BUDGET {
                item["description"] = Value::Null;
                item["description_omitted"] = json!(true);
            }
        }
        let size = serde_json::to_vec(&item)?.len() + 1;
        if size > remaining && !items.is_empty() {
            more = true;
            break;
        }
        remaining = remaining.saturating_sub(size);
        items.push(item);
    }
    let next = more.then(|| items.last().expect("nonempty page")["id"].clone());
    Ok(json!({"versions":items,"current_version_id":current,"next_cursor":next,"has_more":more}))
}

async fn detail(pool: &sqlx::SqlitePool, args: McpGetIssueVersionArgs) -> anyhow::Result<Value> {
    let mut tx = pool.begin().await?;
    scoped(&mut *tx, args.project_id, args.issue_id).await?;
    let current_version_id = versions::pointer_on(&mut tx, args.issue_id).await?;
    let detail = versions::detail_on(&mut tx, args.issue_id, args.version_id).await?;
    tx.commit().await?;

    let mut output = super::read::text_page(
        &args.text,
        &detail.version.revision,
        &detail.version.acceptance_result_updated_at,
        detail.version.description.as_deref(),
        detail.acceptance_criteria.as_deref(),
        detail.acceptance_result.as_deref(),
    )?;
    output["has_acceptance_result"] = json!(
        detail
            .acceptance_result
            .as_deref()
            .is_some_and(|text| !text.is_empty())
    );
    output["version"] = detail.version.metadata();
    output["current_version_id"] = json!(current_version_id);
    output["edit_token"] = json!(
        EditObservation {
            project: args.project_id,
            issue: args.issue_id,
            version: args.version_id,
            spec_revision: detail.version.revision,
            result_time: detail.version.acceptance_result_updated_at,
            issue_revision: None,
        }
        .encode()
    );
    Ok(output)
}

async fn diff(pool: &sqlx::SqlitePool, args: McpDiffIssueVersionsArgs) -> anyhow::Result<Value> {
    let invalid = |message| super::errors::rejection_with_message(Category::Validation, message);
    ensure!(
        args.from_version_id.is_some() == args.to_version_id.is_some(),
        invalid("Specify both version IDs or omit both")
    );
    ensure!(
        args.offset == 0
            || (args.from_version_id.is_some()
                && args.expected_from_revision.is_some()
                && args.expected_to_revision.is_some()),
        invalid("Continue with both resolved version IDs and both expected revisions")
    );
    ensure!(
        args.limit.is_none_or(|limit| (1..=16000).contains(&limit)),
        invalid("limit must be between 1 and 16000 characters")
    );
    let mut tx = pool.begin().await?;
    scoped(&mut *tx, args.project_id, args.issue_id).await?;
    let (from, to) = match (args.from_version_id, args.to_version_id) {
        (Some(from), Some(to)) => (Some(from), to),
        _ => {
            let current = versions::pointer_on(&mut tx, args.issue_id).await?;
            (
                versions::previous_on(&mut tx, args.issue_id, current).await?,
                current,
            )
        }
    };
    let to = versions::detail_on(&mut tx, args.issue_id, to).await?;
    let from = match from {
        Some(id) => Some(versions::detail_on(&mut tx, args.issue_id, id).await?),
        None => None,
    };
    tx.commit().await?;
    ensure!(
        args.expected_to_revision
            .is_none_or(|revision| to.version.revision == revision)
            && args.expected_from_revision.is_none_or(|revision| from
                .as_ref()
                .is_some_and(|from| from.version.revision == revision)),
        super::errors::rejection_with_message(
            Category::Conflict,
            "Compared specification changed; restart the diff"
        )
    );
    let identity = |version: &versions::IssueVersion| json!({"id":version.id,"version_number":version.version_number,"revision":version.revision});
    let to_metadata = identity(&to.version);
    let Some(from) = from else {
        return Ok(
            json!({"status":"no_previous_version","from":null,"to":to_metadata,"next_offset":null,"has_more":false}),
        );
    };
    let from_metadata = identity(&from.version);
    let patch = tokio::task::spawn_blocking(move || {
        let mut patch = utils::diff::unified_text_diff(
            "description.md",
            from.version.description.as_deref().unwrap_or_default(),
            to.version.description.as_deref().unwrap_or_default(),
        );
        patch.push_str(&utils::diff::unified_text_diff(
            "acceptance_criteria.md",
            from.acceptance_criteria.as_deref().unwrap_or_default(),
            to.acceptance_criteria.as_deref().unwrap_or_default(),
        ));
        patch
    })
    .await?;
    let mut output = super::read::page_metadata(args.offset, args.limit, patch.chars().count())?;
    output["diff_page"] = json!(
        patch
            .chars()
            .skip(args.offset as usize)
            .take(args.limit.unwrap_or_else(super::read::text_limit) as usize)
            .collect::<String>()
    );
    output["status"] = json!("compared");
    output["from"] = from_metadata;
    output["to"] = to_metadata;
    Ok(output)
}

pub(super) async fn call(
    remote: &Remote,
    principal: &Principal,
    name: &str,
    input: Value,
) -> anyhow::Result<Value> {
    ensure!(
        principal.allows("lvk:read"),
        super::errors::rejection(utils::mcp_error::Category::Permission)
    );
    if !is_read(name) {
        ensure!(
            principal.allows("lvk:write"),
            super::errors::rejection(utils::mcp_error::Category::Permission)
        );
    }
    let project: Uuid =
        arguments::<ReadProject>(json!({"project_id":input.get("project_id")}))?.project_id;
    remote.require_project(project).await?;
    execute(remote, remote.principal_key(principal), name, input).await
}
#[derive(Deserialize)]
struct ReadProject {
    project_id: Uuid,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn clone_recovery_fences_delayed_writer_and_preserves_committed_result() {
        let (remote, _, _, target, issue) = super::super::runtime_write_tests::fixture().await;
        let owner = remote.operations();
        let recovering = Operations {
            pool: owner.pool.clone(),
            process_instance: Uuid::new_v4(),
        };
        let current = versions::list(&owner.pool, issue)
            .await
            .unwrap()
            .current_version_id;
        let args = CreateArgs {
            project_id: target.project_id,
            issue_id: issue,
            source_version_id: current,
            request_id: Uuid::new_v4(),
        };
        let input = |args: CreateArgs| {
            json!({
                "project_id": args.project_id, "issue_id": args.issue_id,
                "source_version_id": args.source_version_id, "request_id": args.request_id
            })
        };
        let admit = |args: CreateArgs, atomic| {
            let owner = owner.clone();
            async move {
                let (receipt, owned) = owner
                    .admit(
                        "clone-fixture",
                        args.request_id,
                        args.project_id,
                        "create_issue_version",
                        &input(args),
                        &json!({"issue_id": args.issue_id, "atomic_clone": atomic}),
                    )
                    .await
                    .unwrap();
                assert!(owned);
                assert!(owner.start(receipt.id).await.unwrap());
                receipt.id
            }
        };
        let delayed_id = admit(args, true).await;
        let pending = clone_receipt(owner.clone(), "clone-fixture".into(), args, input(args))
            .await
            .unwrap();
        assert_eq!(pending.status, "running");
        let uncertain = recovering
            .by_request("clone-fixture", args.request_id)
            .await
            .unwrap();
        assert_eq!(
            reconcile_clone(&owner.pool, uncertain, false)
                .await
                .unwrap()
                .status,
            "uncertain"
        );
        let retry = || {
            clone_receipt(
                recovering.clone(),
                "clone-fixture".into(),
                args,
                input(args),
            )
        };
        let (recovered, parallel) = tokio::join!(retry(), retry());
        let (recovered, parallel) = (recovered.unwrap(), parallel.unwrap());
        assert_eq!(recovered.result, parallel.result);
        assert_eq!(parallel.status, "failed");
        assert_eq!(recovered.status, "failed");
        assert_eq!(
            serde_json::from_str::<Value>(&recovered.result.unwrap()).unwrap()["code"],
            CLONE_NOT_CREATED
        );
        assert!(
            commit_clone(&owner.pool, owner.process_instance, args, delayed_id)
                .await
                .is_err()
        );
        let current_state = versions::list(&owner.pool, issue).await.unwrap();
        assert_eq!(current_state.versions.len(), 1);
        assert_eq!(current_state.current_version_id, current);
        let replay = clone_receipt(owner.clone(), "clone-fixture".into(), args, input(args))
            .await
            .unwrap();
        assert_eq!(replay.status, "failed");
        let wrong = CreateArgs {
            source_version_id: Uuid::new_v4(),
            ..args
        };
        assert!(
            clone_receipt(owner.clone(), "clone-fixture".into(), wrong, input(wrong))
                .await
                .is_err()
        );

        // Recovery observed uncertainty before this writer committed. On obtaining
        // the writer lock it must return the durable success, including its UUID.
        let new_args = CreateArgs {
            request_id: Uuid::new_v4(),
            ..args
        };
        let committed_id = admit(new_args, true).await;
        let observed = recovering
            .by_request("clone-fixture", new_args.request_id)
            .await
            .unwrap();
        assert_eq!(observed.status, "uncertain");
        let state = commit_clone(&owner.pool, owner.process_instance, new_args, committed_id)
            .await
            .unwrap();
        let (_, result) = version_result(Ok(state));
        owner
            .finish(committed_id, "succeeded", &result)
            .await
            .unwrap();
        let recovered = reconcile_clone(&owner.pool, observed, false).await.unwrap();
        assert_eq!(recovered.status, "succeeded");
        assert_eq!(
            serde_json::from_str::<Value>(&recovered.result.unwrap()).unwrap(),
            result
        );
        assert_eq!(
            versions::list(&owner.pool, issue)
                .await
                .unwrap()
                .versions
                .len(),
            2
        );

        // Failing to save the success receipt must roll back the cloned
        // version and official pointer with it.
        sqlx::query(
            "CREATE TRIGGER reject_clone_success BEFORE UPDATE OF status
                     ON remote_mcp_operations WHEN NEW.status='succeeded'
                     BEGIN SELECT RAISE(ABORT, 'fixture rollback'); END",
        )
        .execute(&owner.pool)
        .await
        .unwrap();
        let rollback = CreateArgs {
            request_id: Uuid::new_v4(),
            ..args
        };
        let failed = clone_receipt(
            owner.clone(),
            "clone-fixture".into(),
            rollback,
            input(rollback),
        )
        .await
        .unwrap();
        assert_eq!(failed.status, "failed");
        let state = versions::list(&owner.pool, issue).await.unwrap();
        assert_eq!(state.current_version_id, committed_id);
        assert_eq!(state.versions.len(), 2);

        let legacy = CreateArgs {
            request_id: Uuid::new_v4(),
            ..args
        };
        admit(legacy, false).await;
        let legacy = clone_receipt(recovering, "clone-fixture".into(), legacy, input(legacy))
            .await
            .unwrap();
        assert_eq!(legacy.status, "uncertain");
    }

    #[tokio::test]
    async fn autosave_review_targets_remain_readable_and_marked_stale() {
        let (remote, _, principal, target, issue) =
            super::super::runtime_write_tests::fixture().await;
        let key = json!({"project_id": target.project_id, "issue_id": issue});
        let read = || super::super::read::call(&remote, "get_issue", key.clone());
        let before = read().await.unwrap();
        let id = serde_json::from_value(before["current_version_id"].clone()).unwrap();
        let review = super::super::issue_comments::call(
            &remote,
            &principal,
            "create_issue_comment",
            json!({
                "project_id": target.project_id, "issue_id": issue, "request_id": Uuid::new_v4(),
                "message": "Observed before autosaving", "reviewer_label": "Fixture reviewer",
                "review_target": before["review_target"]
            }),
        )
        .await
        .unwrap();
        assert_eq!(review["status"], "succeeded");
        let list = || {
            super::super::issue_comments::call(
                &remote,
                &principal,
                "list_issue_comments",
                key.clone(),
            )
        };
        assert_eq!(
            list().await.unwrap()["items"][0]["targets_current_revision"],
            true
        );
        versions::edit(
            &remote.pool,
            issue,
            id,
            versions::EditVersion {
                acceptance_result: Some("Evidence only".into()),
                expected_acceptance_result_updated_at: Some(None),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(
            list().await.unwrap()["items"][0]["targets_current_revision"],
            true
        );
        for (revision, body) in ["One blur", "Two blurs", "Three blurs"]
            .into_iter()
            .enumerate()
        {
            versions::edit(
                &remote.pool,
                issue,
                id,
                versions::EditVersion {
                    expected_revision: revision as i64,
                    description: Some(Some(body.into())),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            let comment = list().await.unwrap()["items"][0].clone();
            assert_eq!(comment["targets_current_revision"], false);
            assert_eq!(
                comment["target_revision"],
                before["review_target"]["revision"]
            );
        }
        let after = read().await.unwrap();
        assert_ne!(before["review_target"], after["review_target"]);
        eprintln!(
            "AC8: 1 review stays current after result-only save; 3 specification saves keep its original target and report it stale"
        );
    }

    #[tokio::test]
    async fn numbered_clone_and_bidirectional_edit_cas() {
        let (remote, _, principal, target, issue) =
            super::super::runtime_write_tests::fixture().await;
        let project = target.project_id;
        let base = json!({"project_id": project, "issue_id": issue});
        let read = || super::super::read::call(&remote, "get_issue", base.clone());
        let read_version = |id| {
            call(
                &remote,
                &principal,
                "get_issue_version",
                json!({"project_id":project,"issue_id":issue,"version_id":id}),
            )
        };
        let update = |token: Value, patch: Value| {
            let mut input = base.clone();
            input["request_id"] = json!(Uuid::new_v4());
            input["edit_token"] = token;
            input
                .as_object_mut()
                .unwrap()
                .extend(patch.as_object().unwrap().clone());
            super::super::issue_write::call(&remote, &principal, "update_issue", input)
        };
        let status = |receipt: Value| receipt["status"].as_str().unwrap().to_owned();
        let initial = read().await.unwrap();
        let first: Uuid = serde_json::from_value(initial["current_version_id"].clone()).unwrap();
        let token = |body: &Value| body["edit_token"].clone();
        let board = |revision, body: &str| versions::EditVersion {
            expected_revision: revision,
            description: Some(Some(body.into())),
            ..Default::default()
        };
        let changed = update(token(&initial), json!({"title":"Metadata change"}))
            .await
            .unwrap();
        assert_eq!(status(changed), "succeeded");
        let changed = update(
            token(&initial),
            json!({"description":"MCP edit after metadata"}),
        )
        .await
        .unwrap();
        assert_eq!(status(changed), "succeeded");
        assert!(
            versions::edit(&remote.pool, issue, first, board(0, "stale Board edit"))
                .await
                .is_err()
        );
        let observed = read().await.unwrap();
        versions::edit(&remote.pool, issue, first, board(1, "saved Board edit"))
            .await
            .unwrap();
        let rejected = update(
            token(&observed),
            json!({"description":"stale MCP edit","title":"must roll back"}),
        )
        .await
        .unwrap();
        assert_eq!(rejected["error"]["category"], "conflict");
        assert_eq!(read().await.unwrap()["title"], "Metadata change");
        let before_clone = read().await.unwrap();
        let mut request = base.clone();
        request["request_id"] = json!(Uuid::new_v4());
        request["source_version_id"] = json!(first);
        let run = |input| call(&remote, &principal, "create_issue_version", input);
        let clone = run(request.clone()).await.unwrap();
        assert_eq!(clone["status"], "succeeded");
        let second = clone["result"]["state"]["created_version_id"].clone();
        assert_eq!(clone["operation_id"], second);
        assert_eq!(
            run(request.clone()).await.unwrap()["result"],
            clone["result"]
        );
        let mut different = request.clone();
        different["source_version_id"] = second.clone();
        assert!(run(different).await.is_err());
        let operation = super::super::issue_write::call(
            &remote,
            &principal,
            "get_operation",
            json!({
                "project_id":project, "request_id":request["request_id"],
            }),
        )
        .await
        .unwrap();
        assert_eq!(operation["result"]["state"]["created_version_id"], second);
        assert_eq!(
            run(request).await.unwrap()["result"]["state"]["created_version_id"],
            second
        );
        assert_eq!(read().await.unwrap()["version_number"], 2);
        assert_eq!(
            update(token(&before_clone), json!({"description":"wrong target"}))
                .await
                .unwrap()["error"]["category"],
            "conflict"
        );
        let first_read = read_version(first).await.unwrap();
        let edited = call(&remote, &principal, "update_issue_version", json!({
            "project_id":project,"issue_id":issue,"request_id":Uuid::new_v4(),"version_id":first,
            "edit_token":first_read["edit_token"],"description":"old version only",
        })).await.unwrap();
        assert_eq!(edited["status"], "succeeded");
        assert_eq!(
            read().await.unwrap()["description_page"],
            "saved Board edit"
        );
        assert_eq!(
            read_version(first).await.unwrap()["description_page"],
            "old version only"
        );
        assert!(call(&remote, &principal, "update_issue_version", json!({
            "project_id":project,"issue_id":issue,"request_id":Uuid::new_v4(),"version_id":second,
            "edit_token":first_read["edit_token"],"description":"wrong version",
        })).await.is_err());
    }

    #[tokio::test]
    async fn acceptance_results_keep_independent_cas_and_page_freshness() {
        let (remote, _, principal, target, issue) =
            super::super::runtime_write_tests::fixture().await;
        let project = target.project_id;
        let read = |extra: Value| {
            let mut input = json!({"project_id":project,"issue_id":issue});
            input
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            super::super::read::call(&remote, "get_issue", input)
        };
        let update = |observed: &Value, patch: Value| {
            let mut input = json!({"project_id":project,"issue_id":issue,"request_id":Uuid::new_v4(),"edit_token":observed["edit_token"]});
            input
                .as_object_mut()
                .unwrap()
                .extend(patch.as_object().unwrap().clone());
            super::super::issue_write::call(&remote, &principal, "update_issue", input)
        };
        let set_result = |observed: &Value, result: &str| {
            call(
                &remote,
                &principal,
                "set_issue_acceptance_result",
                json!({"project_id":project,"issue_id":issue,"request_id":Uuid::new_v4(),"edit_token":observed["edit_token"],"acceptance_result":result}),
            )
        };
        let initial = read(json!({})).await.unwrap();
        let specification = update(
            &initial,
            json!({"description":"日本語本文","acceptance_criteria":"期待値"}),
        )
        .await
        .unwrap();
        assert_eq!(specification["status"], "succeeded");
        let spec = read(json!({"limit":2})).await.unwrap();
        let result = set_result(&spec, "確認結果その一").await.unwrap();
        assert_eq!(result["status"], "succeeded");
        let next_spec = read(json!({"offset":spec["next_offset"],"expected_revision":spec["page_revision"],"limit":2})).await.unwrap();
        assert_eq!(next_spec["description_page"], "語本");
        let first_result = read(json!({"section":"acceptance_result","limit":2}))
            .await
            .unwrap();
        assert_eq!(first_result["revision"], spec["revision"]);
        let lost = set_result(&spec, "競合").await.unwrap();
        assert_eq!(lost["error"]["category"], "conflict");
        assert!(
            update(
                &first_result,
                json!({"acceptance_result":"旧入口","description":"同時失敗","title":"同時失敗"}),
            )
            .await
            .is_err()
        );
        assert_eq!(
            read(json!({})).await.unwrap()["description_page"],
            "日本語本文"
        );
        let next = update(&spec, json!({"description":"結果変更とは独立"}))
            .await
            .unwrap();
        assert_eq!(next["status"], "succeeded");
        assert_eq!(
            set_result(&first_result, "").await.unwrap()["error"]["category"],
            "conflict"
        );
        let next_result = read(json!({"section":"acceptance_result","limit":2}))
            .await
            .unwrap();
        let cleared = set_result(&next_result, "").await.unwrap();
        assert_eq!(cleared["status"], "succeeded");
        let stale_page = read(json!({"section":"acceptance_result","offset":next_result["next_offset"],"expected_revision":next_result["page_revision"],"expected_acceptance_result_updated_at":next_result["acceptance_result_updated_at"]})).await;
        assert!(stale_page.is_err());
        let end = read(json!({"section":"acceptance_result"})).await.unwrap();
        assert_eq!(end["revision"], next_result["revision"]);
        assert_eq!(end["has_acceptance_result"], false);
        assert!(end["acceptance_result_updated_at"].is_string());
    }

    #[tokio::test]
    async fn acceptance_result_pins_target_and_only_indexes_the_current_version() {
        let (remote, _, principal, target, issue) =
            super::super::runtime_write_tests::fixture().await;
        let project = target.project_id;
        let read = || {
            super::super::read::call(
                &remote,
                "get_issue",
                json!({"project_id":project,"issue_id":issue}),
            )
        };
        let read_version = |version: &Value| {
            call(
                &remote,
                &principal,
                "get_issue_version",
                json!({"project_id":project,"issue_id":issue,"version_id":version,"section":"acceptance_result"}),
            )
        };
        let set = |input| call(&remote, &principal, "set_issue_acceptance_result", input);
        let search = |term: &str| {
            super::super::read::call(
                &remote,
                "search_issues",
                json!({"project_id":project,"mode":"keyword","keywords":[term]}),
            )
        };
        let initial = read().await.unwrap();
        let old_id = &initial["current_version_id"];
        let old_observation = read_version(old_id).await.unwrap();
        let cloned = call(
            &remote, &principal, "create_issue_version",
            json!({"project_id":project,"issue_id":issue,"request_id":Uuid::new_v4(),"source_version_id":old_id}),
        ).await.unwrap();
        assert_eq!(cloned["status"], "succeeded", "{cloned}");
        let current = read().await.unwrap();
        let current_id = &current["current_version_id"];
        assert_ne!(old_id, current_id);
        let mut search_updates = db::issue_search::subscribe(&remote.pool);

        let stale_current = set(json!({
            "project_id":project,"issue_id":issue,"request_id":Uuid::new_v4(),
            "edit_token":initial["edit_token"],"acceptance_result":"must not retarget"
        }))
        .await
        .unwrap();
        assert_eq!(stale_current["error"]["category"], "conflict");
        assert_eq!(stale_current["targets"]["version_id"], *old_id);

        let past_request = json!({
            "project_id":project,"issue_id":issue,"request_id":Uuid::new_v4(),
            "version_id":old_id,"edit_token":old_observation["edit_token"],
            "acceptance_result":"historicalproof"
        });
        for (version, token) in [
            (old_id.clone(), initial["edit_token"].clone()),
            (current_id.clone(), old_observation["edit_token"].clone()),
            (Value::Null, old_observation["edit_token"].clone()),
        ] {
            let mut wrong = past_request.clone();
            wrong["request_id"] = json!(Uuid::new_v4());
            wrong["version_id"] = version;
            wrong["edit_token"] = token;
            assert!(set(wrong).await.is_err());
        }
        let saved_past = set(past_request).await.unwrap();
        assert_eq!(saved_past["status"], "succeeded", "{saved_past}");
        assert_eq!(saved_past["targets"]["version_id"], *old_id);
        assert_eq!(
            read_version(old_id).await.unwrap()["acceptance_result_page"],
            "historicalproof"
        );
        assert_eq!(read().await.unwrap(), current);
        assert!(!search_updates.has_changed().unwrap());
        assert_eq!(search("historicalproof").await.unwrap()["total_count"], 0);

        let live_request = json!({
            "project_id":project,"issue_id":issue,"request_id":Uuid::new_v4(),
            "edit_token":current["edit_token"],"acceptance_result":"currentproof"
        });
        let saved = set(live_request.clone()).await.unwrap();
        assert_eq!(saved["status"], "succeeded", "{saved}");
        assert_eq!(saved["targets"]["version_id"], *current_id);
        assert!(search_updates.has_changed().unwrap());
        search_updates.borrow_and_update();
        assert_eq!(search("currentproof").await.unwrap()["total_count"], 1);

        let replay = set(live_request.clone()).await.unwrap();
        assert_eq!(replay, saved);
        let mut different = live_request.clone();
        different["acceptance_result"] = json!("different");
        assert!(set(different).await.is_err());
        assert!(!search_updates.has_changed().unwrap());

        let after = read().await.unwrap();
        assert_eq!(after["revision"], current["revision"]);
        assert_eq!(after["page_revision"], current["page_revision"]);
        let mut same_value = live_request;
        same_value["request_id"] = json!(Uuid::new_v4());
        same_value["edit_token"] = after["edit_token"].clone();
        assert_eq!(
            set(same_value.clone()).await.unwrap()["status"],
            "succeeded"
        );
        assert!(!search_updates.has_changed().unwrap());
        assert_eq!(read().await.unwrap(), after);

        same_value["request_id"] = json!(Uuid::new_v4());
        same_value["acceptance_result"] = json!("");
        assert_eq!(set(same_value).await.unwrap()["status"], "succeeded");
        assert!(search_updates.has_changed().unwrap());
        assert_eq!(search("currentproof").await.unwrap()["total_count"], 0);
        assert_eq!(
            read_version(old_id).await.unwrap()["acceptance_result_page"],
            "historicalproof"
        );
    }

    #[tokio::test]
    async fn acceptance_result_replays_by_version_after_issue_deletion() {
        use axum::{
            Extension, Router,
            body::{Body, to_bytes},
        };
        use tower::ServiceExt;

        use super::super::native_issue;

        let (mut remote, _, principal, target, issue) =
            super::super::runtime_write_tests::fixture().await;
        let project = target.project_id;
        let other_project = allow_other_project(&mut remote).await;
        let router = |remote: &Remote, principal: &Principal, path: &'static str| {
            super::super::transport_at(remote.clone(), path).layer(Extension(principal.clone()))
        };
        let invoke = async |app: Router, path: &str, name: &str, input: Value| {
            let host = if path == native_issue::PATH {
                "127.0.0.1"
            } else {
                "lvk.example"
            };
            let request = axum::http::Request::post(path)
                .header("host", host)
                .header("accept", "application/json, text/event-stream")
                .header("content-type", "application/json")
                .header("mcp-protocol-version", "2025-03-26")
                .body(Body::from(
                    json!({
                        "jsonrpc":"2.0","id":1,"method":"tools/call",
                        "params":{"name":name,"arguments":input}
                    })
                    .to_string(),
                ))
                .unwrap();
            let response = app.oneshot(request).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK, "{path} {name}");
            let reply: Value =
                serde_json::from_slice(&to_bytes(response.into_body(), 65536).await.unwrap())
                    .unwrap();
            reply["result"]["structuredContent"].clone()
        };
        let app = router(&remote, &principal, "/mcp");
        let version: Uuid = {
            let mut conn = remote.pool.acquire().await.unwrap();
            versions::pointer_on(&mut conn, issue).await.unwrap()
        };
        let observed = invoke(
            app.clone(),
            "/mcp",
            "get_issue_version",
            json!({"version_id":version}),
        )
        .await;
        let input = json!({
            "version_id":version,"request_id":Uuid::new_v4(),
            "edit_token":observed["edit_token"],"acceptance_result":"verified"
        });
        let saved = invoke(app.clone(), "/mcp", SET_ACCEPTANCE_RESULT, input.clone()).await;
        assert_eq!(saved["status"], "succeeded", "{saved}");
        assert_eq!(saved["targets"]["issue_id"], json!(issue));
        crate::routes::local_remote::delete_local_issue_outcome(&remote.pool, issue, Some(project))
            .await
            .unwrap();
        let gone = invoke(
            app.clone(),
            "/mcp",
            "get_issue_version",
            json!({"version_id":version}),
        )
        .await;
        assert_eq!(gone["error"]["category"], "not_found", "{gone}");

        assert_eq!(
            invoke(app.clone(), "/mcp", SET_ACCEPTANCE_RESULT, input.clone()).await,
            saved
        );
        let native = router(&remote, &principal, native_issue::PATH)
            .layer(Extension(native_issue::Native(None)));
        assert_eq!(
            invoke(
                native,
                native_issue::PATH,
                SET_ACCEPTANCE_RESULT,
                input.clone()
            )
            .await,
            saved
        );

        for (field, value) in [
            ("acceptance_result", json!("changed")),
            ("project_id", json!("OTHER")),
        ] {
            let mut changed = input.clone();
            changed[field] = value;
            let rejected = invoke(app.clone(), "/mcp", SET_ACCEPTANCE_RESULT, changed).await;
            assert_eq!(rejected["error"]["category"], "conflict", "{rejected}");
        }
        let mut other = principal.clone();
        other.subject.push_str("-other");
        let rejected = invoke(
            router(&remote, &other, "/mcp"),
            "/mcp",
            SET_ACCEPTANCE_RESULT,
            input.clone(),
        )
        .await;
        assert_eq!(rejected["error"]["category"], "not_found", "{rejected}");

        std::sync::Arc::make_mut(&mut remote.config).project_ids = [other_project].into();
        let rejected = invoke(
            router(&remote, &principal, "/mcp"),
            "/mcp",
            SET_ACCEPTANCE_RESULT,
            input,
        )
        .await;
        assert_eq!(rejected["error"]["category"], "permission", "{rejected}");
    }

    async fn allow_other_project(remote: &mut Remote) -> Uuid {
        let project = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,name,key) VALUES(?,'Other project','OTHER')")
            .bind(project)
            .execute(&remote.pool)
            .await
            .unwrap();
        std::sync::Arc::make_mut(&mut remote.config)
            .project_ids
            .insert(project);
        project
    }

    #[tokio::test]
    async fn simple_id_lookup_enforces_scope_archive_parity_and_paged_revision() {
        let (mut remote, _, principal, target, issue) =
            super::super::runtime_write_tests::fixture().await;
        let project = target.project_id;
        let other_project = allow_other_project(&mut remote).await;
        let read = |args| super::super::read::call(&remote, "get_issue", args);
        let key = json!({"project_id":project,"issue_id":"test-1","limit":4});
        let uuid = json!({"project_id":project,"issue_id":issue,"limit":4});
        for (input, category) in [
            (
                json!({"project_id":project,"issue_id":"TEST-999"}),
                Category::NotFound,
            ),
            (
                json!({"project_id":other_project,"issue_id":"TEST-1"}),
                Category::NotFound,
            ),
            (
                json!({"project_id":project,"simple_id":"TEST-1","issue_id":issue}),
                Category::Validation,
            ),
        ] {
            let error = read(input).await.unwrap_err();
            assert_eq!(
                super::super::errors::diagnostic(&error, false).category,
                category,
                "{error:#}"
            );
        }

        sqlx::query(
            "UPDATE local_issues SET archived=1,updated_at='2100-01-01 00:00:00.000' WHERE id=?",
        )
        .bind(issue)
        .execute(&remote.pool)
        .await
        .unwrap();
        let state = versions::list(&remote.pool, issue).await.unwrap();
        let edit = |expected_revision, body: &str| versions::EditVersion {
            expected_revision,
            description: Some(Some(body.into())),
            ..Default::default()
        };
        versions::edit(
            &remote.pool,
            issue,
            state.current_version_id,
            edit(0, "先頭の仕様と続き"),
        )
        .await
        .unwrap();
        let first = read(key.clone()).await.unwrap();
        assert_eq!(first, read(uuid).await.unwrap());
        assert_eq!(first["archived"], true);
        assert_eq!(first["next_offset"], 4);
        let mut next = key.clone();
        next["offset"] = first["next_offset"].clone();
        next["expected_revision"] = first["page_revision"].clone();
        assert_eq!(
            read(next.clone()).await.unwrap()["description_page"],
            "様と続き"
        );
        versions::edit(
            &remote.pool,
            issue,
            state.current_version_id,
            edit(1, "改版後の仕様"),
        )
        .await
        .unwrap();
        let error = read(next.clone()).await.unwrap_err();
        assert_eq!(
            super::super::errors::diagnostic(&error, false).category,
            Category::Conflict
        );
        assert_eq!(
            read(key.clone()).await.unwrap()["description_page"],
            "改版後の"
        );

        let edited = read(key.clone()).await.unwrap();
        next["offset"] = edited["next_offset"].clone();
        next["expected_revision"] = edited["page_revision"].clone();
        assert_eq!(
            read(next.clone()).await.unwrap()["description_page"],
            "仕様"
        );
        let fork_id = Uuid::new_v4();
        versions::clone_version(
            &remote.pool,
            project,
            issue,
            state.current_version_id,
            fork_id,
        )
        .await
        .unwrap();
        let switched = read(key.clone()).await.unwrap();
        assert_eq!(switched["current_version_id"], json!(fork_id));
        crate::routes::local_remote::issue_archive::unarchive(&remote.pool, project, issue, None)
            .await
            .unwrap();
        let restored = read(key.clone()).await.unwrap();
        assert!(restored["revision"].as_str().unwrap() > switched["revision"].as_str().unwrap());
        let error = read(next.clone()).await.unwrap_err();
        assert_eq!(
            super::super::errors::diagnostic(&error, false).category,
            Category::Conflict
        );

        // A pre-upgrade archive could persist a timestamp behind a revision
        // already issued to a client. The first fixed unarchive can repeat it.
        let reissue = || async {
            sqlx::query("UPDATE local_issues SET archived=1,updated_at=? WHERE id=?")
                .bind(first["revision"].as_str().unwrap())
                .bind(issue)
                .execute(&remote.pool)
                .await
                .unwrap();
            crate::routes::local_remote::issue_archive::unarchive(
                &remote.pool,
                project,
                issue,
                None,
            )
            .await
            .unwrap();
            read(key.clone()).await.unwrap()
        };
        let reused = reissue().await;
        assert_eq!(reused["revision"], edited["revision"]);
        assert!(read(next).await.is_err());

        versions::edit(&remote.pool, issue, fork_id, edit(0, "同じ版の新しい仕様"))
            .await
            .unwrap();
        let current = reissue().await;
        assert_eq!(current["revision"], reused["revision"]);
        assert_eq!(current["current_version_id"], reused["current_version_id"]);
        assert_ne!(current["edit_token"], reused["edit_token"]);
        let mut stale_page = key.clone();
        stale_page["offset"] = reused["next_offset"].clone();
        stale_page["expected_revision"] = reused["page_revision"].clone();
        assert!(read(stale_page).await.is_err());
        for stale in [edited, reused] {
            for fields in [
                json!({"description":"stale body"}),
                json!({"acceptance_criteria":"stale criteria"}),
                json!({"acceptance_result":"stale record"}),
            ] {
                let mut input = json!({
                    "request_id": Uuid::new_v4(), "project_id":project, "issue_id":issue,
                    "edit_token":stale["edit_token"],
                });
                input
                    .as_object_mut()
                    .unwrap()
                    .extend(fields.as_object().unwrap().clone());
                let result = if fields.get("acceptance_result").is_some() {
                    call(&remote, &principal, "set_issue_acceptance_result", input).await
                } else {
                    super::super::issue_write::call(&remote, &principal, "update_issue", input)
                        .await
                }
                .unwrap();
                assert_eq!(result["status"], "failed", "{result}");
                assert_eq!(result["error"]["category"], "conflict", "{result}");
            }
        }
        let unguarded = super::super::issue_write::call(
            &remote,
            &principal,
            "update_issue",
            json!({
                "request_id": Uuid::new_v4(), "project_id":project, "issue_id":issue,

                "description":"unobserved specification revision",
            }),
        )
        .await;
        assert!(unguarded.is_err());
        assert_eq!(read(key.clone()).await.unwrap(), current);

        // The migrated unique constraint uses BINARY equality; the read uses lower().
        // Insert the case variant with every production constraint still enabled.
        sqlx::query("INSERT INTO local_issues(id,project_id,issue_number,simple_id,status_id,title,sort_order) SELECT ?,project_id,2,'test-1',status_id,'Case variant',0 FROM local_issues WHERE id=?")
            .bind(Uuid::new_v4()).bind(issue).execute(&remote.pool).await.unwrap();
        let error = read(key).await.unwrap_err();
        let diagnostic = super::super::errors::diagnostic(&error, false);
        assert_eq!(diagnostic.category, Category::Conflict);
        assert_eq!(diagnostic.message, "Issue identifier is ambiguous");
    }

    #[tokio::test]
    async fn version_diff_handles_empty_specs_and_rejects_wrong_targets() {
        let (mut remote, _, principal, target, issue) =
            super::super::runtime_write_tests::fixture().await;
        let project = target.project_id;
        let other_project = allow_other_project(&mut remote).await;
        let missing_project = Uuid::new_v4();
        let other_issue = Uuid::new_v4();
        let missing_id = Uuid::new_v4();
        std::sync::Arc::make_mut(&mut remote.config)
            .project_ids
            .insert(missing_project);
        sqlx::query("INSERT INTO local_issues(id,project_id,issue_number,simple_id,status_id,title,sort_order) SELECT ?,project_id,2,'TEST-2',status_id,'Other Issue',0 FROM local_issues WHERE id=?")
            .bind(other_issue).bind(issue).execute(&remote.pool).await.unwrap();

        let empty = versions::list(&remote.pool, issue)
            .await
            .unwrap()
            .current_version_id;
        let foreign = versions::list(&remote.pool, other_issue)
            .await
            .unwrap()
            .current_version_id;
        let filled = Uuid::new_v4();
        let same = Uuid::new_v4();
        for id in [filled, same] {
            versions::clone_version(&remote.pool, project, issue, empty, id)
                .await
                .unwrap();
        }
        for id in [filled, same] {
            versions::edit(
                &remote.pool,
                issue,
                id,
                versions::EditVersion {
                    description: Some(Some("同じ本文\n".into())),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        }
        let compare = |project, issue, from: Option<Uuid>, to: Option<Uuid>| {
            let mut input = json!({"project_id":project,"issue_id":issue});
            if let Some(from) = from {
                input["from_version_id"] = json!(from);
            }
            if let Some(to) = to {
                input["to_version_id"] = json!(to);
            }
            call(&remote, &principal, "diff_issue_versions", input)
        };
        let equal = compare(project, issue, Some(filled), Some(same))
            .await
            .unwrap();
        assert_eq!(equal["status"], "compared");
        assert_eq!(equal["from"]["id"], json!(filled));
        assert_eq!(equal["to"]["id"], json!(same));
        assert_eq!(equal["diff_page"], "");
        assert_eq!(equal["total_characters"], 0);
        assert_eq!(equal["has_more"], false);
        for (from, to, line) in [(empty, filled, "+同じ本文"), (filled, empty, "-同じ本文")]
        {
            let response = compare(project, issue, Some(from), Some(to)).await.unwrap();
            assert_eq!(response["status"], "compared");
            assert!(
                response["diff_page"]
                    .as_str()
                    .unwrap()
                    .lines()
                    .any(|actual| actual == line)
            );
        }

        let error = compare(missing_project, issue, Some(empty), Some(filled))
            .await
            .unwrap_err();
        assert_eq!(
            super::super::errors::diagnostic(&error, false).category,
            Category::NotFound
        );
        for (project, issue) in [(other_project, issue), (project, missing_id)] {
            let error = compare(project, issue, Some(empty), Some(filled))
                .await
                .unwrap_err();
            assert!(
                matches!(error.downcast_ref::<ApiError>(), Some(ApiError::BadRequest(message)) if message == "Issue not found"),
                "{error:#}"
            );
        }
        for (issue, from, to) in [
            (other_issue, empty, filled),
            (issue, missing_id, filled),
            (issue, empty, missing_id),
            (issue, foreign, filled),
            (issue, empty, foreign),
        ] {
            let error = compare(project, issue, Some(from), Some(to))
                .await
                .unwrap_err();
            assert!(
                matches!(error.downcast_ref::<ApiError>(), Some(ApiError::BadRequest(message)) if message == "Version not found in this Issue"),
                "{error:#}"
            );
        }
        for (from, to) in [(Some(empty), None), (None, Some(filled))] {
            let error = compare(project, issue, from, to).await.unwrap_err();
            let diagnostic = super::super::errors::diagnostic(&error, false);
            assert_eq!(diagnostic.category, Category::Validation);
            assert_eq!(diagnostic.message, "Specify both version IDs or omit both");
        }
    }

    #[tokio::test]
    async fn default_version_diff_pins_numbers_and_rejects_stale_pages() {
        let (remote, _, principal, target, issue) =
            super::super::runtime_write_tests::fixture().await;
        let project = target.project_id;
        let base = json!({"project_id":project,"issue_id":issue});
        let list = |input| call(&remote, &principal, "list_issue_versions", input);
        let compare = |input| call(&remote, &principal, "diff_issue_versions", input);
        assert_eq!(
            compare(base.clone()).await.unwrap()["status"],
            "no_previous_version"
        );
        let first: Uuid =
            serde_json::from_value(list(base.clone()).await.unwrap()["current_version_id"].clone())
                .unwrap();
        let second = Uuid::new_v4();
        versions::clone_version(&remote.pool, project, issue, first, second)
            .await
            .unwrap();
        versions::edit(
            &remote.pool,
            issue,
            second,
            versions::EditVersion {
                description: Some(Some("新しい本文".repeat(300))),
                acceptance_criteria: Some("新しい条件".into()),
                acceptance_result: Some("evidence not in specification".into()),
                expected_acceptance_result_updated_at: Some(None),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let mut paged = base.clone();
        paged["limit"] = json!(5);
        let page = compare(paged.clone()).await.unwrap();
        assert_eq!(page["from"]["version_number"], 1);
        assert_eq!(page["to"]["version_number"], 2);
        assert_eq!(page["next_offset"], 5);
        paged["offset"] = page["next_offset"].clone();
        assert!(compare(paged.clone()).await.is_err());
        paged["from_version_id"] = page["from"]["id"].clone();
        paged["to_version_id"] = page["to"]["id"].clone();
        paged["expected_from_revision"] = page["from"]["revision"].clone();
        paged["expected_to_revision"] = page["to"]["revision"].clone();
        let third = Uuid::new_v4();
        versions::clone_version(&remote.pool, project, issue, second, third)
            .await
            .unwrap();
        assert_eq!(
            compare(paged.clone()).await.unwrap()["to"]["id"],
            json!(second)
        );
        let mut full = base.clone();
        full["include_description"] = json!(true);
        assert!(
            list(base.clone()).await.unwrap().to_string().len() * 2
                < list(full).await.unwrap().to_string().len()
        );
        versions::edit(
            &remote.pool,
            issue,
            second,
            versions::EditVersion {
                expected_revision: 1,
                acceptance_criteria: Some("changed".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert!(compare(paged).await.is_err());
    }

    #[test]
    fn version_tools_expose_required_concurrency_and_scope_contracts() {
        let tools = tools();
        assert_eq!(tools.len(), 6);
        let read = tools
            .iter()
            .find(|tool| tool.name == "get_issue_version")
            .unwrap();
        let read = serde_json::to_string(&read.input_schema).unwrap();
        assert!(read.contains("\"specification\"") && read.contains("\"acceptance_result\""));
        assert!(!read.contains("\"acceptance_criteria\",") && !read.contains("\"description\","));
        for tool in tools.iter().filter(|tool| !is_read(&tool.name)) {
            let value = serde_json::to_value(tool).unwrap();
            assert_eq!(value["annotations"]["idempotentHint"], true);
            assert!(
                value["inputSchema"]["required"]
                    .as_array()
                    .unwrap()
                    .contains(&json!("request_id"))
            );
        }
        assert!(serde_json::from_value::<EditArgs>(json!({"project_id":Uuid::new_v4(),"issue_id":Uuid::new_v4(),"request_id":Uuid::new_v4(),"version_id":Uuid::new_v4(),"description":"missing revision"})).is_err());
    }
}
