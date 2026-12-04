//! Manual Issue body versions. Viewing and editing never launch or steer runs.
use anyhow::ensure;
use api_types::issue_search_mcp::{McpDiffIssueVersionsArgs, McpGetIssueVersionArgs};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rmcp::model::Tool;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use utils::mcp_error::Category;
use uuid::Uuid;

use super::{
    Remote,
    auth::Principal,
    operations::{Operations, Receipt},
    read::{arguments, definition},
};
use crate::{error::ApiError, routes::local_remote::issue_versions as versions};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ReadArgs {
    project_id: Uuid,
    issue_id: Uuid,
    /// Include each version's description. Omit for a lightweight list of versions.
    #[serde(default)]
    include_description: bool,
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
    description: Option<String>,
    /// Expected conditions for accepting the implementation. Empty clears the field.
    #[schemars(length(max = 64000))]
    acceptance_criteria: Option<String>,
    /// Record verification evidence, limitations and the rationale for acceptance.
    #[schemars(length(max = 64000))]
    acceptance_result: Option<String>,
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

    pub(super) fn current_patch(
        token: &str,
        project: Uuid,
        issue: Uuid,
        changes: &mut Value,
    ) -> Result<String, ApiError> {
        let observation = Self::decode(token, project, issue)?;
        let issue_revision = observation.issue_revision.ok_or_else(|| {
            ApiError::BadRequest("Use the edit_token from get_issue for Issue updates".into())
        })?;
        super::issue_mutations::parse_revision(&issue_revision).map_err(|_| {
            ApiError::BadRequest("Invalid Issue edit token; re-read the Issue".into())
        })?;
        if changes.get("description").is_some()
            || changes.get("acceptance_criteria").is_some()
            || changes.get("acceptance_result").is_some()
        {
            changes["expected_version_id"] = json!(observation.version);
            changes["expected_version_revision"] = json!(observation.spec_revision);
        }
        if changes.get("acceptance_result").is_some() {
            changes["expected_acceptance_result_updated_at"] = json!(observation.result_time);
        }
        Ok(issue_revision)
    }
}

pub(super) fn tools() -> Vec<Tool> {
    let mut tools = vec![
        definition::<ReadArgs>(
            "list_issue_versions",
            "List IDs and numbers of saved versions and identify the latest version. Use include_description=true for the previous body-inclusive list, or get_issue_version for one version.",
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
            "Edit one version using edit_token from get_issue_version; omitted fields stay unchanged, empty description clears the body. Does not create versions or steer runs. Reuse the same request_id after response loss. Receipt contains metadata only; use get_issue_version for a body.",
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

pub(super) async fn execute(
    store: Operations,
    principal: String,
    name: &str,
    input: Value,
) -> anyhow::Result<Value> {
    let project: Uuid =
        serde_json::from_value(input.get("project_id").cloned().unwrap_or(Value::Null))
            .map_err(|_| ApiError::BadRequest("Project required".into()))?;
    let issue: Uuid = serde_json::from_value(input.get("issue_id").cloned().unwrap_or(Value::Null))
        .map_err(|_| ApiError::BadRequest("Issue required".into()))?;
    if is_read(name) {
        return match name {
            "list_issue_versions" => {
                let args: ReadArgs = arguments(input)?;
                let mut tx = store.pool.begin().await?;
                scoped(&mut *tx, args.project_id, args.issue_id).await?;
                let state =
                    versions::state_on(&mut tx, args.issue_id, args.include_description).await?;
                tx.commit().await?;
                Ok(if args.include_description {
                    json!(state)
                } else {
                    state.metadata()
                })
            }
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
        "update_issue_version" => {
            let args: EditArgs = arguments(input.clone())?;
            let observation =
                EditObservation::decode(&args.edit_token, args.project_id, args.issue_id)?;
            if observation.version != args.version_id || observation.issue_revision.is_some() {
                return Err(ApiError::Conflict(
                    "Read the specified version again and apply your changes with its edit_token"
                        .into(),
                )
                .into());
            }
            let pool = store.pool.clone();
            store
                .submit_and_wait(
                    principal,
                    args.request_id,
                    project,
                    name.into(),
                    input,
                    json!({"project_id":project,"issue_id":issue,"version_id":args.version_id}),
                    move |_| async move {
                        let result = async {
                            scoped(&pool, project, issue).await?;
                            versions::edit_outcome(
                                &pool,
                                issue,
                                args.version_id,
                                versions::EditVersion {
                                    expected_revision: observation.spec_revision,
                                    description: args.description.map(Some),
                                    acceptance_criteria: args.acceptance_criteria,
                                    acceptance_result: args.acceptance_result,
                                    expected_acceptance_result_updated_at: Some(
                                        observation.result_time,
                                    ),
                                },
                                false,
                            )
                            .await
                        }
                        .await;
                        version_result(result)
                    },
                )
                .await?
        }
        _ => return Err(ApiError::BadRequest("Unknown version operation".into()).into()),
    };
    Ok(super::issue_mutations::receipt_value(receipt, |p| {
        format!("/projects/{p}")
    }))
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

async fn clone_receipt(
    store: Operations,
    principal: String,
    args: CreateArgs,
    input: Value,
) -> anyhow::Result<Receipt> {
    let pool = store.pool.clone();
    let receipt = store.submit_and_wait(
        principal, args.request_id, args.project_id, "create_issue_version".into(), input,
        json!({"project_id": args.project_id, "issue_id": args.issue_id, "source_version_id": args.source_version_id}),
        move |id| async move {
            version_result(versions::clone_version(&pool, args.project_id, args.issue_id, args.source_version_id, id).await)
        },
    ).await?;
    reconcile_clone(&store.pool, receipt).await
}

pub(super) async fn reconcile_clone(
    pool: &sqlx::SqlitePool,
    mut receipt: Receipt,
) -> anyhow::Result<Receipt> {
    if receipt.status == "uncertain" && receipt.operation == "create_issue_version" {
        let issue: Uuid = serde_json::from_str::<Value>(&receipt.targets)
            .ok()
            .and_then(|targets| serde_json::from_value(targets["issue_id"].clone()).ok())
            .ok_or_else(|| super::errors::unknown())?;
        let mut tx = pool.begin().await?;
        // The receipt UUID was reserved before the clone, and is the inserted version UUID.
        let committed: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM issue_versions v JOIN local_issues i ON i.id=v.issue_id
                            WHERE i.project_id=? AND i.id=? AND v.id=?)",
        )
        .bind(receipt.project_id)
        .bind(issue)
        .bind(receipt.id)
        .fetch_one(&mut *tx)
        .await?;
        if committed {
            let mut state = versions::state_on(&mut tx, issue, false).await?;
            state.created_version_id = Some(receipt.id);
            let (status, result) = version_result(Ok(state));
            receipt.status = status.into();
            receipt.result = Some(result.to_string());
        }
        tx.commit().await?;
    }
    Ok(receipt)
}

pub(crate) async fn board_clone(
    pool: &sqlx::SqlitePool,
    actor: &server_access::Principal,
    issue: Uuid,
    request: versions::CreateVersion,
) -> Result<Value, ApiError> {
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
                ApiError::Conflict("This request ID was already used with different inputs".into())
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
        "succeeded" if result["state"].is_object() => Ok(result["state"].clone()),
        "failed" if result["code"] == "revision_conflict" => Err(ApiError::Conflict(
            "Issue cannot be cloned while reserved; retry after it is available".into(),
        )),
        "failed" => Err(ApiError::BadRequest(
            "Clone failed. Check the source and retry.".into(),
        )),
        _ => Err(ApiError::BadGateway(
            "Clone outcome unavailable; retry the same request".into(),
        )),
    }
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
    execute(
        remote.operations(),
        remote.principal_key(principal),
        name,
        input,
    )
    .await
}
#[derive(Deserialize)]
struct ReadProject {
    project_id: Uuid,
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let lost = sqlx::query(
            "UPDATE remote_mcp_operations SET status='uncertain',result=NULL WHERE id=?",
        )
        .bind(serde_json::from_value::<Uuid>(second.clone()).unwrap())
        .execute(&remote.pool)
        .await
        .unwrap();
        assert_eq!(lost.rows_affected(), 1);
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
        let initial = read(json!({})).await.unwrap();
        let specification = update(
            &initial,
            json!({"description":"日本語本文","acceptance_criteria":"期待値"}),
        )
        .await
        .unwrap();
        assert_eq!(specification["status"], "succeeded");
        let spec = read(json!({"limit":2})).await.unwrap();
        let result = update(&spec, json!({"acceptance_result":"確認結果その一"}))
            .await
            .unwrap();
        assert_eq!(result["status"], "succeeded");
        let next_spec = read(json!({"offset":spec["next_offset"],"expected_revision":spec["page_revision"],"limit":2})).await.unwrap();
        assert_eq!(next_spec["description_page"], "語本");
        let first_result = read(json!({"section":"acceptance_result","limit":2}))
            .await
            .unwrap();
        assert_eq!(first_result["revision"], spec["revision"]);
        let lost = update(
            &spec,
            json!({"acceptance_result":"競合","description":"同時失敗","title":"同時失敗"}),
        )
        .await
        .unwrap();
        assert_eq!(lost["error"]["category"], "conflict");
        assert_eq!(
            read(json!({})).await.unwrap()["description_page"],
            "日本語本文"
        );
        let next = update(&spec, json!({"description":"結果変更とは独立"}))
            .await
            .unwrap();
        assert_eq!(next["status"], "succeeded");
        assert_eq!(
            update(&first_result, json!({"acceptance_result":""}))
                .await
                .unwrap()["error"]["category"],
            "conflict"
        );
        let next_result = read(json!({"section":"acceptance_result","limit":2}))
            .await
            .unwrap();
        let cleared = update(&next_result, json!({"acceptance_result":""}))
            .await
            .unwrap();
        assert_eq!(cleared["status"], "succeeded");
        let stale_page = read(json!({"section":"acceptance_result","offset":next_result["next_offset"],"expected_revision":next_result["page_revision"],"expected_acceptance_result_updated_at":next_result["acceptance_result_updated_at"]})).await;
        assert!(stale_page.is_err());
        let end = read(json!({"section":"acceptance_result"})).await.unwrap();
        assert_eq!(end["revision"], next_result["revision"]);
        assert_eq!(end["has_acceptance_result"], false);
        assert!(end["acceptance_result_updated_at"].is_string());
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
        let key = json!({"project_id":project,"simple_id":"test-1","limit":4});
        let uuid = json!({"project_id":project,"issue_id":issue,"limit":4});
        for (input, category) in [
            (
                json!({"project_id":project,"simple_id":"TEST-999"}),
                Category::NotFound,
            ),
            (
                json!({"project_id":other_project,"simple_id":"TEST-1"}),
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
        crate::routes::local_remote::issue_archive::unarchive(&remote.pool, project, issue)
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
            crate::routes::local_remote::issue_archive::unarchive(&remote.pool, project, issue)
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
                let result =
                    super::super::issue_write::call(&remote, &principal, "update_issue", input)
                        .await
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
        assert_eq!(tools.len(), 5);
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
