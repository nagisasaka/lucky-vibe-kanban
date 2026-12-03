//! Manual Issue body versions. Viewing and editing never launch or steer runs.
use anyhow::ensure;
use api_types::issue_search_mcp::{McpDiffIssueVersionsArgs, McpGetIssueVersionArgs};
use rmcp::model::Tool;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use utils::mcp_error::Category;
use uuid::Uuid;

use super::{
    Remote,
    auth::Principal,
    operations::Operations,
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
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CreateArgs {
    project_id: Uuid,
    issue_id: Uuid,
    request_id: Uuid,
    name: String,
    source_version_id: Option<Uuid>,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct EditArgs {
    project_id: Uuid,
    issue_id: Uuid,
    request_id: Uuid,
    version_id: Uuid,
    expected_revision: i64,
    name: Option<String>,
    description: Option<String>,
    /// Expected conditions for accepting the implementation. Empty clears the field.
    #[schemars(length(max = 64000))]
    acceptance_criteria: Option<String>,
    /// Record verification evidence, limitations and the rationale for acceptance.
    #[schemars(length(max = 64000))]
    acceptance_result: Option<String>,
    /// Observed result timestamp. Supply null explicitly if the result has never been edited.
    #[serde(default, deserialize_with = "api_types::some_if_present")]
    expected_acceptance_result_updated_at: Option<Option<String>>,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SelectArgs {
    project_id: Uuid,
    issue_id: Uuid,
    request_id: Uuid,
    version_id: Uuid,
    expected_current_revision: i64,
    expected_version_revision: i64,
}

pub(super) fn tools() -> Vec<Tool> {
    let mut tools = vec![
        definition::<ReadArgs>(
            "list_issue_versions",
            "List version IDs, names, revisions and the current version. Use include_description=true for the previous body-inclusive list, or get_issue_version for one version.",
        ),
        definition::<McpGetIssueVersionArgs>(
            "get_issue_version",
            "Read a version's body and acceptance criteria by default, or section=acceptance_result for evidence. Continue with next_offset and page_revision as expected_revision.",
        ),
        definition::<McpDiffIssueVersionsArgs>(
            "diff_issue_versions",
            "Compare two saved specifications (body and acceptance criteria). Omit both IDs to compare the previous created version to the current version. Continue with the returned IDs and revisions. Review targets do not identify historical snapshots.",
        ),
        definition::<CreateArgs>(
            "create_issue_version",
            "Explicitly create a named empty body version, or copy source_version_id without changing its body. Does not select it or start execution. Reuse the same request_id after response loss. Receipt contains metadata only; use get_issue_version for a body.",
        ),
        definition::<EditArgs>(
            "update_issue_version",
            "Edit one version against expected_revision; omitted fields stay unchanged, empty description clears the body. Does not create versions or steer runs. Reuse the same request_id after response loss. Receipt contains metadata only; use get_issue_version for a body.",
        ),
        definition::<SelectArgs>(
            "set_current_issue_version",
            "Explicitly select the specification used by future execution, checking both observed current revision and target version revision. Preserves every version's ID, name and body; does not steer existing runs. Receipt contains metadata only; use get_issue_version for a body.",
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
    let request: Uuid =
        serde_json::from_value(input.get("request_id").cloned().unwrap_or(Value::Null))
            .map_err(|_| ApiError::BadRequest("Request ID required".into()))?;
    let operation = name.to_owned();
    let pool = store.pool.clone();
    let payload = input.clone();
    let receipt = store
        .submit_and_wait(
            principal,
            request,
            project,
            operation.clone(),
            input,
            json!({"project_id":project,"issue_id":issue}),
            move |_| async move {
                let result = async {
                    scoped(&pool, project, issue).await?;
                    match operation.as_str() {
                        "create_issue_version" => {
                            let a: CreateArgs = serde_json::from_value(payload)
                                .map_err(|_| ApiError::BadRequest("Invalid parameters".into()))?;
                            let _ = (a.project_id, a.issue_id, a.request_id);
                            versions::create_outcome(
                                &pool,
                                issue,
                                versions::CreateVersion {
                                    name: a.name,
                                    source_version_id: a.source_version_id,
                                },
                                false,
                            )
                            .await
                        }
                        "update_issue_version" => {
                            let a: EditArgs = serde_json::from_value(payload)
                                .map_err(|_| ApiError::BadRequest("Invalid parameters".into()))?;
                            let _ = (a.project_id, a.issue_id, a.request_id);
                            versions::edit_outcome(
                                &pool,
                                issue,
                                a.version_id,
                                versions::EditVersion {
                                    expected_revision: a.expected_revision,
                                    name: a.name,
                                    description: a.description.map(Some),
                                    acceptance_criteria: a.acceptance_criteria,
                                    acceptance_result: a.acceptance_result,
                                    expected_acceptance_result_updated_at: a
                                        .expected_acceptance_result_updated_at,
                                },
                                false,
                            )
                            .await
                        }
                        "set_current_issue_version" => {
                            let a: SelectArgs = serde_json::from_value(payload)
                                .map_err(|_| ApiError::BadRequest("Invalid parameters".into()))?;
                            let _ = (a.project_id, a.issue_id, a.request_id);
                            versions::select_outcome(
                                &pool,
                                issue,
                                versions::SelectVersion {
                                    version_id: a.version_id,
                                    expected_current_revision: a.expected_current_revision,
                                    expected_version_revision: a.expected_version_revision,
                                },
                                false,
                            )
                            .await
                        }
                        _ => Err(ApiError::BadRequest("Unknown version operation".into()).into()),
                    }
                }
                .await;
                match result {
                    Ok(state) => {
                        let mut metadata = state.metadata();
                        // Preserve the existing receipt's explicit null for operations that do not create a version.
                        metadata["created_version_id"] = json!(state.created_version_id);
                        (
                            "succeeded",
                            json!({"state":metadata,"implementation_started":false}),
                        )
                    }
                    Err(error) => super::issue_mutations::domain_failure(error),
                }
            },
        )
        .await?;
    Ok(super::issue_mutations::receipt_value(receipt, |p| {
        format!("/projects/{p}")
    }))
}

async fn detail(pool: &sqlx::SqlitePool, args: McpGetIssueVersionArgs) -> anyhow::Result<Value> {
    let mut tx = pool.begin().await?;
    scoped(&mut *tx, args.project_id, args.issue_id).await?;
    let (current_version_id, current_revision) =
        versions::pointer_on(&mut tx, args.issue_id).await?;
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
    output["current_revision"] = json!(current_revision);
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
            let (current, _) = versions::pointer_on(&mut tx, args.issue_id).await?;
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
    let identity = |version: &versions::IssueVersion| json!({"id":version.id,"name":version.name,"revision":version.revision});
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
    async fn manual_versions_preserve_identity_scope_cas_and_receipt_replay() {
        let (remote, _, principal, target, _) = super::super::runtime_write_tests::fixture().await;
        let issue: Uuid =
            sqlx::query_scalar("SELECT issue_id FROM local_workspace_links WHERE workspace_id=?")
                .bind(target.workspace_id)
                .fetch_one(&remote.pool)
                .await
                .unwrap();
        let base = json!({"project_id":target.project_id,"issue_id":issue});
        let initial = call(&remote, &principal, "list_issue_versions", base.clone())
            .await
            .unwrap();
        assert_eq!(initial["versions"].as_array().unwrap().len(), 1);
        let initial_id = initial["current_version_id"].clone();
        let create = json!({"project_id":target.project_id,"issue_id":issue,"request_id":Uuid::new_v4(),"name":"draft2","source_version_id":initial_id});
        let copied = call(&remote, &principal, "create_issue_version", create.clone())
            .await
            .unwrap();
        assert_eq!(copied["status"], "succeeded");
        let replay = call(&remote, &principal, "create_issue_version", create.clone())
            .await
            .unwrap();
        assert_eq!(copied["operation_id"], replay["operation_id"]);
        let mut conflicting_input = create;
        conflicting_input["name"] = json!("different payload");
        let error = call(
            &remote,
            &principal,
            "create_issue_version",
            conflicting_input,
        )
        .await
        .unwrap_err();
        let diagnostic = super::super::errors::diagnostic(&error, true);
        assert_eq!(diagnostic.category, utils::mcp_error::Category::Conflict);
        assert_eq!(diagnostic.outcome, utils::mcp_error::Outcome::Unknown);
        let state = &copied["result"]["state"];
        assert_eq!(state["versions"].as_array().unwrap().len(), 2);
        assert_eq!(state["current_version_id"], initial_id);
        let draft = state["versions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["name"] == "draft2")
            .unwrap()["id"]
            .clone();
        let edited = call(&remote,&principal,"update_issue_version",json!({"project_id":target.project_id,"issue_id":issue,"request_id":Uuid::new_v4(),"version_id":draft,"expected_revision":0,"description":"Draft requirements","name":"proposal"})).await.unwrap();
        assert_eq!(edited["status"], "succeeded");
        assert!(!edited.to_string().contains("description"));
        assert!(!edited.to_string().contains("Draft requirements"));
        assert!(
            edited["result"]["state"]["versions"]
                .as_array()
                .unwrap()
                .iter()
                .all(|v| v.get("description").is_none())
        );
        let current: Option<String> =
            sqlx::query_scalar("SELECT description FROM local_issues WHERE id=?")
                .bind(issue)
                .fetch_one(&remote.pool)
                .await
                .unwrap();
        assert_eq!(current, None);
        let stale = call(&remote,&principal,"update_issue_version",json!({"project_id":target.project_id,"issue_id":issue,"request_id":Uuid::new_v4(),"version_id":draft,"expected_revision":0,"description":"lost"})).await.unwrap();
        assert_eq!(stale["status"], "failed");
        assert_eq!(stale["result"]["code"], "revision_conflict");
        let selected = call(&remote,&principal,"set_current_issue_version",json!({"project_id":target.project_id,"issue_id":issue,"request_id":Uuid::new_v4(),"version_id":draft,"expected_current_revision":0,"expected_version_revision":1})).await.unwrap();
        assert_eq!(selected["status"], "succeeded");
        let current: Option<String> =
            sqlx::query_scalar("SELECT description FROM local_issues WHERE id=?")
                .bind(issue)
                .fetch_one(&remote.pool)
                .await
                .unwrap();
        assert_eq!(current.as_deref(), Some("Draft requirements"));
        let current_issue = super::super::read::call(&remote, "get_issue", base.clone())
            .await
            .unwrap();
        assert_eq!(current_issue["description_page"], "Draft requirements");
        let saved = call(&remote, &principal, "update_issue_version", json!({"project_id":target.project_id,"issue_id":issue,"request_id":Uuid::new_v4(),"version_id":draft,"expected_revision":1,"description":"Saved current specification"})).await.unwrap();
        assert_eq!(saved["status"], "succeeded");
        assert!(!saved.to_string().contains("description"));
        assert!(!saved.to_string().contains("Saved current specification"));
        let current_issue = super::super::read::call(&remote, "get_issue", base.clone())
            .await
            .unwrap();
        assert_eq!(
            current_issue["description_page"],
            "Saved current specification"
        );
        let read = call(
            &remote,
            &principal,
            "get_issue_version",
            json!({"project_id":target.project_id,"issue_id":issue,"version_id":initial_id}),
        )
        .await
        .unwrap();
        assert!(read["version"].get("description").is_none());
        assert_eq!(read["description_page"], "");
        assert_eq!(read["acceptance_criteria_page"], Value::Null);
        assert_eq!(read["current_version_id"], draft);
        assert!(
            call(
                &remote,
                &principal,
                "list_issue_versions",
                json!({"project_id":Uuid::new_v4(),"issue_id":issue})
            )
            .await
            .is_err()
        );
        let other = Uuid::new_v4();
        let missing = call(
            &remote,
            &principal,
            "get_issue_version",
            json!({"project_id":target.project_id,"issue_id":issue,"version_id":other}),
        )
        .await;
        assert!(missing.is_err());
        let mut readonly = principal.clone();
        readonly.scopes.retain(|s| s != "lvk:write");
        assert!(call(&remote,&readonly,"create_issue_version",json!({"project_id":target.project_id,"issue_id":issue,"request_id":Uuid::new_v4(),"name":"denied"})).await.is_err());
    }

    #[tokio::test]
    async fn acceptance_result_and_specification_have_independent_cas_and_pages() {
        let (remote, _, principal, target, _) = super::super::runtime_write_tests::fixture().await;
        let issue: Uuid =
            sqlx::query_scalar("SELECT issue_id FROM local_workspace_links WHERE workspace_id=?")
                .bind(target.workspace_id)
                .fetch_one(&remote.pool)
                .await
                .unwrap();
        let base = json!({"project_id":target.project_id,"issue_id":issue});
        let before = super::super::read::call(&remote, "get_issue", base.clone())
            .await
            .unwrap();
        assert_eq!(before["section"], "specification");
        assert_eq!(before["description_page"], "");
        assert_eq!(before["acceptance_criteria_page"], Value::Null);
        assert_eq!(before["has_acceptance_result"], false);
        let initial_integration_revision: i64 =
            sqlx::query_scalar("SELECT integration_revision FROM local_issues WHERE id=?")
                .bind(issue)
                .fetch_one(&remote.pool)
                .await
                .unwrap();
        let version = before["current_version_id"].clone();
        let mutation = |revision: &Value, fields: Value| {
            let mut input = json!({"project_id":target.project_id,"issue_id":issue,"request_id":Uuid::new_v4(),"expected_revision":revision});
            input
                .as_object_mut()
                .unwrap()
                .extend(fields.as_object().unwrap().clone());
            input
        };
        let spec = super::super::issue_write::call(
            &remote,
            &principal,
            "update_issue",
            mutation(
                &before["revision"],
                json!({"description":"日本","acceptance_criteria":"あいうえお","expected_version_id":version,"expected_version_revision":before["version_revision"]}),
            ),
        )
        .await
        .unwrap();
        assert_eq!(spec["status"], "succeeded");
        let spec_args = json!({"project_id":target.project_id,"issue_id":issue,"limit":3});
        let spec_page = super::super::read::call(&remote, "get_issue", spec_args.clone())
            .await
            .unwrap();
        assert_eq!(spec_page["description_page"], "日本");
        assert_eq!(spec_page["acceptance_criteria_page"], "あ");
        assert_eq!(spec_page["total_characters"], 7);
        let revision = &spec_page["revision"];
        assert_ne!(revision, &before["revision"]);
        let after_spec_integration_revision: i64 =
            sqlx::query_scalar("SELECT integration_revision FROM local_issues WHERE id=?")
                .bind(issue)
                .fetch_one(&remote.pool)
                .await
                .unwrap();
        assert!(after_spec_integration_revision > initial_integration_revision);

        let update_result = mutation(
            revision,
            json!({"acceptance_result":"確認結果その一","expected_version_id":version,"expected_version_revision":spec_page["version_revision"],"expected_acceptance_result_updated_at":null}),
        );
        let written = super::super::issue_write::call(
            &remote,
            &principal,
            "update_issue",
            update_result.clone(),
        )
        .await
        .unwrap();
        assert_eq!(written["status"], "succeeded");
        let replay =
            super::super::issue_write::call(&remote, &principal, "update_issue", update_result)
                .await
                .unwrap();
        assert_eq!(replay["operation_id"], written["operation_id"]);
        let plain = super::super::read::call(&remote, "get_issue", base.clone())
            .await
            .unwrap();
        let mut version_args = base.clone();
        version_args["version_id"] = version.clone();
        let detail = call(
            &remote,
            &principal,
            "get_issue_version",
            version_args.clone(),
        )
        .await
        .unwrap();
        for page in [&plain, &detail] {
            assert_eq!(page["section"], "specification");
            assert_eq!(page["description_page"], "日本");
            assert_eq!(page["acceptance_criteria_page"], "あいうえお");
            assert_eq!(page["has_acceptance_result"], true);
            assert!(page.get("acceptance_result_page").is_none());
        }
        version_args["section"] = json!("acceptance_result");
        let version_result = call(&remote, &principal, "get_issue_version", version_args)
            .await
            .unwrap();
        assert_eq!(version_result["acceptance_result_page"], "確認結果その一");
        assert!(version_result["version"]["acceptance_result_updated_at"].is_string());
        assert!(version_result.get("description_page").is_none());
        let continued = super::super::read::call(&remote, "get_issue", json!({
            "project_id":target.project_id,"simple_id":spec_page["simple_id"].as_str().unwrap().to_ascii_lowercase(),
            "offset":3,"expected_revision":spec_page["page_revision"],
        })).await.unwrap();
        assert_eq!(continued["acceptance_criteria_page"], "いうえお");
        assert_eq!(continued["version_revision"], spec_page["version_revision"]);
        assert_eq!(continued["review_target"], spec_page["review_target"]);
        assert!(!continued["status_name"].is_null());

        let mut result_args = base.clone();
        result_args["section"] = json!("acceptance_result");
        result_args["limit"] = json!(2);
        let result = super::super::read::call(&remote, "get_issue", result_args.clone())
            .await
            .unwrap();
        assert_eq!(result["acceptance_result_page"], "確認");
        let token = &result["acceptance_result_updated_at"];
        assert!(token.is_string());
        result_args["offset"] = result["next_offset"].clone();
        result_args["expected_revision"] = result["page_revision"].clone();
        result_args["expected_acceptance_result_updated_at"] = token.clone();
        let joint_conflict = super::super::issue_write::call(&remote, &principal, "update_issue",
            mutation(revision, json!({"description":"lost","acceptance_result":"lost","expected_version_id":version,"expected_version_revision":spec_page["version_revision"],"expected_acceptance_result_updated_at":null})))
            .await.unwrap();
        assert_eq!(joint_conflict["status"], "failed");
        assert_eq!(
            super::super::read::call(&remote, "get_issue", spec_args)
                .await
                .unwrap()["description_page"],
            "日本"
        );

        let clear = super::super::issue_write::call(&remote, &principal, "update_issue",
            mutation(revision, json!({"acceptance_result":"","expected_version_id":version,"expected_version_revision":spec_page["version_revision"],"expected_acceptance_result_updated_at":token})))
            .await.unwrap();
        assert_eq!(clear["status"], "succeeded");
        assert!(
            super::super::read::call(&remote, "get_issue", result_args)
                .await
                .is_err()
        );
        let after = super::super::read::call(&remote, "get_issue", base)
            .await
            .unwrap();
        assert_ne!(&after["acceptance_result_updated_at"], token);
        assert_eq!(&after["revision"], revision);
        assert_eq!(after["version_revision"], spec_page["version_revision"]);
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT integration_revision FROM local_issues WHERE id=?"
            )
            .bind(issue)
            .fetch_one(&remote.pool)
            .await
            .unwrap(),
            after_spec_integration_revision
        );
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
        let fork = versions::create(
            &remote.pool,
            issue,
            versions::CreateVersion {
                name: "New selected version".into(),
                source_version_id: Some(state.current_version_id),
            },
        )
        .await
        .unwrap();
        let fork_id = fork.created_version_id.unwrap();
        versions::select(
            &remote.pool,
            issue,
            versions::SelectVersion {
                version_id: fork_id,
                expected_current_revision: state.current_revision,
                expected_version_revision: 0,
            },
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
        assert_ne!(current["version_revision"], reused["version_revision"]);
        let mut stale_page = key.clone();
        stale_page["offset"] = reused["next_offset"].clone();
        stale_page["expected_revision"] = reused["page_revision"].clone();
        assert!(read(stale_page).await.is_err());
        for stale in [edited, reused] {
            for fields in [
                json!({"description":"stale body"}),
                json!({"acceptance_criteria":"stale criteria"}),
                json!({"acceptance_result":"stale record","expected_acceptance_result_updated_at":null}),
            ] {
                let mut input = json!({
                    "request_id": Uuid::new_v4(), "project_id":project, "issue_id":issue,
                    "expected_revision":stale["revision"], "expected_version_id":stale["current_version_id"],
                    "expected_version_revision":stale["version_revision"],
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
        let unguarded = super::super::issue_write::call(&remote, &principal, "update_issue", json!({
            "request_id": Uuid::new_v4(), "project_id":project, "issue_id":issue,
            "expected_revision":current["revision"], "expected_version_id":current["current_version_id"],
            "description":"unobserved specification revision",
        })).await.unwrap();
        assert_eq!(unguarded["status"], "failed");
        assert_eq!(unguarded["error"]["category"], "validation");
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
        let create = |name: &str| {
            versions::create(
                &remote.pool,
                issue,
                versions::CreateVersion {
                    name: name.to_owned(),
                    source_version_id: None,
                },
            )
        };
        let filled = create("Filled").await.unwrap().created_version_id.unwrap();
        let same = create("Same").await.unwrap().created_version_id.unwrap();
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
    async fn default_version_diff_is_pinned_and_metadata_list_is_small() {
        let (remote, _, principal, target, _) = super::super::runtime_write_tests::fixture().await;
        let issue: Uuid =
            sqlx::query_scalar("SELECT issue_id FROM local_workspace_links WHERE workspace_id=?")
                .bind(target.workspace_id)
                .fetch_one(&remote.pool)
                .await
                .unwrap();
        let base = json!({"project_id":target.project_id,"issue_id":issue});
        let unchanged = call(&remote, &principal, "diff_issue_versions", base.clone())
            .await
            .unwrap();
        assert_eq!(unchanged["status"], "no_previous_version");
        let initial: Uuid = serde_json::from_value(unchanged["to"]["id"].clone()).unwrap();
        let mut ids = vec![initial];
        for (i, length) in [2400, 4488, 6235].into_iter().enumerate() {
            let version =
                if i == 0 {
                    initial
                } else {
                    let receipt = call(&remote, &principal, "create_issue_version", json!({
                    "project_id":target.project_id,"issue_id":issue,"request_id":Uuid::new_v4(),
                    "name":format!("第{}版",i+1),"source_version_id":initial,
                })).await.unwrap();
                    let id = serde_json::from_value(
                        receipt["result"]["state"]["created_version_id"].clone(),
                    )
                    .unwrap();
                    let mut conn = remote.pool.acquire().await.unwrap();
                    let copied = versions::detail_on(&mut conn, issue, id).await.unwrap();
                    assert_eq!(copied.acceptance_criteria.as_deref(), Some("受入条件0"));
                    assert!(copied.acceptance_result.is_none());
                    assert!(copied.version.acceptance_result_updated_at.is_none());
                    ids.push(id);
                    id
                };
            let receipt = call(&remote, &principal, "update_issue_version", json!({
                "project_id":target.project_id,"issue_id":issue,"request_id":Uuid::new_v4(),
                "version_id":version,"expected_revision":0,"description":"文".repeat(length),
                "acceptance_criteria":format!("受入条件{i}"),
                "acceptance_result":format!("過去の結果{i}"),"expected_acceptance_result_updated_at":null,
            })).await.unwrap();
            assert_eq!(receipt["status"], "succeeded", "{receipt}");
        }
        let light = call(&remote, &principal, "list_issue_versions", base.clone())
            .await
            .unwrap();
        let full = call(
            &remote,
            &principal,
            "list_issue_versions",
            json!({
                "project_id":target.project_id,"issue_id":issue,"include_description":true,
            }),
        )
        .await
        .unwrap();
        let mut old = full.clone();
        for version in old["versions"].as_array_mut().unwrap() {
            version
                .as_object_mut()
                .unwrap()
                .remove("acceptance_result_updated_at");
        }
        let lengths =
            [old, light.clone(), full].map(|value| serde_json::to_vec(&value).unwrap().len());
        eprintln!("version list JSON bytes (old projection / default / opt-in) = {lengths:?}");
        assert!(lengths[1] < lengths[0] / 10);
        assert!(light["versions"][0].get("description").is_none());

        let select = |version, revision| {
            json!({"project_id":target.project_id,"issue_id":issue,
            "request_id":Uuid::new_v4(),"version_id":version,"expected_current_revision":revision,"expected_version_revision":1})
        };
        let result = call(
            &remote,
            &principal,
            "set_current_issue_version",
            select(ids[1], 0),
        )
        .await
        .unwrap();
        assert_eq!(result["status"], "succeeded");
        let mut default = base.clone();
        default["limit"] = json!(4000);
        let first = call(&remote, &principal, "diff_issue_versions", default)
            .await
            .unwrap();
        assert_eq!(first["from"]["id"], json!(ids[0]));
        assert_eq!(first["to"]["id"], json!(ids[1]));
        assert_eq!(first["has_more"], true);
        let args = json!({"project_id":target.project_id,"issue_id":issue,
            "from_version_id":first["from"]["id"],"to_version_id":first["to"]["id"],
            "expected_from_revision":first["from"]["revision"],
            "expected_to_revision":first["to"]["revision"],"offset":first["next_offset"]});
        let expected_tail = call(&remote, &principal, "diff_issue_versions", args.clone())
            .await
            .unwrap();
        let created = call(
            &remote,
            &principal,
            "create_issue_version",
            json!({
                "project_id":target.project_id,"issue_id":issue,"request_id":Uuid::new_v4(),
                "name":"ページ間に追加した版","source_version_id":ids[2],
            }),
        )
        .await
        .unwrap();
        assert_eq!(created["status"], "succeeded");
        assert!(created["result"]["state"]["created_version_id"].is_string());
        assert_eq!(
            call(&remote, &principal, "diff_issue_versions", args.clone())
                .await
                .unwrap(),
            expected_tail,
        );
        let result = call(
            &remote,
            &principal,
            "set_current_issue_version",
            select(ids[2], 1),
        )
        .await
        .unwrap();
        assert_eq!(result["status"], "succeeded");
        let current = super::super::read::call(&remote, "get_issue", base)
            .await
            .unwrap();
        let wrong_target = super::super::issue_write::call(&remote, &principal, "update_issue", json!({
            "project_id":target.project_id,"issue_id":issue,"request_id":Uuid::new_v4(),
            "expected_revision":current["revision"],"expected_version_id":ids[1],
            "expected_version_revision":current["version_revision"],
            "acceptance_result":"wrong version","expected_acceptance_result_updated_at":light["versions"][2]["acceptance_result_updated_at"],
        })).await.unwrap();
        assert_eq!(wrong_target["status"], "failed");
        let last = call(&remote, &principal, "diff_issue_versions", args.clone())
            .await
            .unwrap();
        assert_eq!(last, expected_tail);
        let patch = format!(
            "{}{}",
            first["diff_page"].as_str().unwrap(),
            last["diff_page"].as_str().unwrap()
        );
        assert!(patch.contains("+受入条件1") && patch.contains("-受入条件0"));
        assert!(!patch.contains("過去の結果"));
        let result_only = call(&remote, &principal, "update_issue_version", json!({
            "project_id":target.project_id,"issue_id":issue,"request_id":Uuid::new_v4(),
            "version_id":ids[1],"expected_revision":1,"acceptance_result":"クリア前の別記録",
            "expected_acceptance_result_updated_at":light["versions"][1]["acceptance_result_updated_at"]
        })).await.unwrap();
        assert_eq!(result_only["status"], "succeeded");
        assert_eq!(
            call(&remote, &principal, "diff_issue_versions", args.clone())
                .await
                .unwrap(),
            last
        );
        let result = call(
            &remote,
            &principal,
            "update_issue_version",
            json!({
                "project_id":target.project_id,"issue_id":issue,"request_id":Uuid::new_v4(),
                "version_id":ids[1],"expected_revision":1,"acceptance_criteria":"再設定",
            }),
        )
        .await
        .unwrap();
        assert_eq!(result["status"], "succeeded");
        assert!(
            call(&remote, &principal, "diff_issue_versions", args)
                .await
                .is_err()
        );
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
