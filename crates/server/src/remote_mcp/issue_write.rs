//! Ordinary Issue mutations, separate from execution. Domain writes reuse the
//! local Board services; the remote boundary owns scope and request receipts.
use anyhow::ensure;
use api_types::issue::{CreateIssueRequest, UpdateIssueRequest};
use rmcp::model::Tool;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use utils::mcp_error::Category;
use uuid::Uuid;

use super::{
    Remote,
    auth::Principal,
    issue_mutations::domain_failure,
    operations::{Operations, Receipt},
    read::{arguments, definition},
};
use crate::routes::local_remote;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CreateArgs {
    project_id: Uuid,
    request_id: Uuid,
    status_id: Uuid,
    #[schemars(length(min = 1, max = 500))]
    title: String,
    /// Self-contained agreed requirements and acceptance criteria. No execution starts.
    #[schemars(length(max = 64000))]
    description: Option<String>,
    /// Expected conditions for accepting the implementation.
    #[schemars(length(max = 64000))]
    acceptance_criteria: Option<String>,
    /// Defaults to medium, including legacy explicit null.
    priority: Option<api_types::IssuePriority>,
    #[serde(default)]
    #[schemars(length(max = 50))]
    tag_ids: Vec<Uuid>,
    /// Optional parent in the same Project; does not start implementation.
    parent_issue_id: Option<Uuid>,
}
#[derive(Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct UpdateArgs {
    project_id: Uuid,
    request_id: Uuid,
    issue_id: Uuid,
    /// Pass through edit_token from get_issue.
    edit_token: String,
    #[schemars(length(min = 1, max = 500))]
    title: Option<String>,
    /// Omit to preserve requirements; an empty string explicitly clears them.
    #[schemars(length(max = 64000))]
    description: Option<String>,
    /// Expected conditions for accepting the implementation. Omitted/null preserves them; an empty string clears them.
    #[schemars(length(max = 64000))]
    acceptance_criteria: Option<String>,
    status_id: Option<Uuid>,
    /// Omitted/null preserves priority. Set medium explicitly to reset.
    priority: Option<api_types::IssuePriority>,
    /// Set or replace the parent. Omitted/null preserves the existing parent.
    parent_issue_id: Option<Uuid>,
    /// Explicitly detach only the parent relationship. Cannot combine with a parent ID.
    clear_parent: Option<bool>,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SetStatusArgs {
    project_id: Uuid,
    request_id: Uuid,
    issue_id: Uuid,
    /// Pass through edit_token from get_issue.
    edit_token: String,
    /// Status UUID from the Issue's Project.
    status_id: Uuid,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct OperationArgs {
    project_id: Option<Uuid>,
    request_id: Uuid,
}

pub(super) fn tools() -> Vec<Tool> {
    let mut tools = vec![
        definition::<CreateArgs>(
            "create_issue",
            "Create an Issue with an explicit status_id from the Project. Choose TODO for candidates or investigation and Ready for agreed implementation. Creating an Issue alone does not start a Run. Optional parent_issue_id creates a subissue in the same Project. Read get_issue to verify its parent. Success includes the Issue UUID and simple_id. Use one stable request_id and inspect get_operation after a lost response.",
        ),
        definition::<UpdateArgs>(
            "update_issue",
            "Update an Issue's specification, acceptance criteria, and attributes. A specification edit and status change can be saved atomically. For a status-only change, use set_issue_status. Save acceptance results separately with set_issue_acceptance_result. This tool does not steer or start Runs.",
        ),
        definition::<SetStatusArgs>(
            "set_issue_status",
            "Change an Issue's status. To change the specification and status atomically, use update_issue. Save acceptance results with a separate call to set_issue_acceptance_result. Changing status does not start a Run.",
        ),
    ];
    for tool in &mut tools {
        let mut value = serde_json::to_value(&*tool).expect("tool");
        value["annotations"] = json!({"readOnlyHint":false,"destructiveHint":true,"idempotentHint":true,"openWorldHint":false});
        value["_meta"] =
            json!({"securitySchemes":[{"type":"oauth2","scopes":["lvk:read","lvk:write"]}]});
        *tool = serde_json::from_value(value).expect("write tool");
    }
    tools.push(definition::<OperationArgs>("get_operation", "Read the state and result of an MCP operation by request_id. Use this when the outcome is unknown or to check whether an asynchronous operation has completed."));
    tools
}

impl Remote {
    pub(super) fn operations(&self) -> Operations {
        Operations {
            pool: self.pool.clone(),
            process_instance: self.process_instance,
        }
    }
    pub(super) fn principal_key(&self, principal: &Principal) -> String {
        // JSON framing prevents delimiter collisions; issuer changes never grant
        // access to receipts belonging to the old authorization authority.
        json!([self.config.issuer, principal.subject]).to_string()
    }
    async fn require_status(&self, project: Uuid, status: Uuid) -> anyhow::Result<()> {
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM local_project_statuses WHERE project_id=? AND id=?)",
        )
        .bind(project)
        .bind(status)
        .fetch_one(&self.pool)
        .await
        .map_err(|error| super::errors::rejection(super::errors::database_category(&error)))?;
        ensure!(
            exists,
            super::errors::rejection_with_message(
                utils::mcp_error::Category::NotFound,
                "Status is not in this Project"
            )
        );
        Ok(())
    }
    pub(super) fn receipt_value(&self, receipt: Receipt) -> Value {
        let project = receipt.project_id;
        let mut value = super::issue_mutations::receipt_value(receipt, |project| {
            self.config.project_url(project)
        });
        if let Some(read_back) = value["operation"]
            .as_str()
            .and_then(super::operations::state_tool)
        {
            value["read_back"] = json!(read_back);
        }
        let issue = value
            .pointer("/targets/issue_id")
            .or_else(|| value.pointer("/result/issue_id"))
            .and_then(Value::as_str)
            .and_then(|s| s.parse().ok());
        let workspace = value
            .pointer("/result/workspace_id")
            .or_else(|| value.pointer("/targets/workspace_id"))
            .and_then(Value::as_str)
            .and_then(|s| s.parse().ok());
        if let Some(workspace) = workspace {
            value["url"] = json!(self.workspace_link(project, issue, workspace));
        } else if let Some((project, issue)) = project.zip(issue) {
            value["url"] = json!(self.config.issue_url(project, issue));
        }
        value
    }
}

fn validate_text(text: &str, max: usize, required: bool) -> anyhow::Result<()> {
    ensure!(
        text.chars().count() <= max && (!required || !text.trim().is_empty()),
        super::errors::rejection_with_message(
            utils::mcp_error::Category::Validation,
            "Issue text is empty or exceeds the tool limit"
        )
    );
    Ok(())
}

fn validation_failure(error: anyhow::Error) -> (&'static str, Value) {
    let error = match error.downcast::<sqlx::Error>() {
        Ok(error) => return domain_failure(local_remote::IssueMutationError::Failed(error.into())),
        Err(error) => error,
    };
    let message = super::errors::message(&error);
    let diagnostic = super::errors::diagnostic(&error, false);
    (
        "failed",
        json!({"code":"target_validation_failed","message":message,"error":diagnostic.value()}),
    )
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
    if name == "get_operation" {
        let args: OperationArgs = arguments(input)?;

        let store = remote.operations();
        let receipt = match store
            .by_request(&remote.principal_key(principal), args.request_id)
            .await
        {
            Ok(receipt) => receipt,
            Err(error)
                if error
                    .downcast_ref::<utils::mcp_error::Diagnostic>()
                    .is_some_and(|d| d.category == utils::mcp_error::Category::NotFound) =>
            {
                let actor = server_access::ACTOR
                    .try_with(Clone::clone)
                    .map_err(|_| super::errors::rejection(utils::mcp_error::Category::NotFound))?;
                let owner = format!("issue-archive-local:{}:{}", actor.issuer, actor.user_id);
                let old = store.by_request(&owner, args.request_id).await?;
                ensure!(
                    matches!(
                        old.operation.as_str(),
                        "confirm_issue_archive" | "unarchive_issue"
                    ),
                    super::errors::rejection(utils::mcp_error::Category::NotFound)
                );
                old
            }
            Err(error) => return Err(error),
        };
        ensure!(
            args.project_id
                .is_none_or(|id| Some(id) == receipt.project_id)
                && receipt
                    .project_id
                    .is_none_or(|id| remote.config.project_ids.contains(&id)),
            super::errors::rejection_with_message(
                utils::mcp_error::Category::NotFound,
                "Operation not found in this Project"
            )
        );
        // Saved runtime receipts retain their original read scope across tool renames.
        if matches!(
            receipt.operation.as_str(),
            "run_process"
                | "stop_process"
                | "change_filesystem"
                | "change_runtime_path"
                | "self_restart"
                | "start_dev_server"
                | "stop_dev_server"
                | "control_dev_server"
        ) {
            ensure!(
                principal.allows("lvk:runtime:read"),
                super::errors::rejection_with_message(
                    utils::mcp_error::Category::Permission,
                    "Runtime read permission required"
                )
            );
        }
        let receipt = super::issue_versions::reconcile_clone(&remote.pool, receipt, false).await?;
        return Ok(remote.receipt_value(receipt));
    }
    ensure!(
        principal.allows("lvk:write"),
        super::errors::rejection_with_message(
            utils::mcp_error::Category::Permission,
            "Write permission required (lvk:write)"
        )
    );
    let owned = remote.clone();
    let key = remote.principal_key(principal);
    let receipt = match name {
        "create_issue" => {
            let args: CreateArgs = arguments(input.clone())?;
            ensure!(
                args.tag_ids.len() <= 50,
                super::errors::rejection_with_message(
                    utils::mcp_error::Category::Validation,
                    "At most 50 tags per Issue creation"
                )
            );
            validate_text(&args.title, 500, true)?;
            if let Some(text) = &args.description {
                validate_text(text, 64000, false)?;
            }
            remote.require_project(args.project_id).await?;
            remote.operations().submit_and_wait(key, args.request_id, args.project_id, name.into(), input, json!({"project_id":args.project_id,"status_id":args.status_id}), move |id| async move {
                if let Err(error) = owned.require_status(args.project_id, args.status_id).await { return validation_failure(error); }
                // The receipt ID is also the domain's client-generated Issue ID.
                let request: CreateIssueRequest = serde_json::from_value(json!({"id":id,"project_id":args.project_id,"status_id":args.status_id,"title":args.title,"description":args.description,"acceptance_criteria":args.acceptance_criteria,"priority":args.priority,"extension_metadata":null,"parent_issue_id":args.parent_issue_id})).expect("Issue request fields");
                let result:Result<_,local_remote::IssueMutationError>=async {
                    let mut tx=owned.pool.begin_with("BEGIN IMMEDIATE").await?;
                    let issue=local_remote::create_issue_on(&mut tx,request,&args.tag_ids).await?;
                    let value=json!({"issue_id":issue.id,"simple_id":issue.simple_id,"url":owned.config.issue_url(args.project_id,id),"implementation_started":false});
                    owned.operations().succeed_in(&mut tx,id,&value).await?;
                    db::issue_search::commit(tx,&owned.pool).await.map_err(local_remote::issue_commit_failure)?;
                    Ok(value)
                }.await;
                match result {Ok(value)=>("succeeded",value),Err(error)=>domain_failure(error)}
            }).await?
        }
        "update_issue" | "set_issue_status" => {
            let args = if name == "set_issue_status" {
                let status: SetStatusArgs = arguments(input.clone())?;
                UpdateArgs {
                    project_id: status.project_id,
                    request_id: status.request_id,
                    issue_id: status.issue_id,
                    edit_token: status.edit_token,
                    status_id: Some(status.status_id),
                    ..Default::default()
                }
            } else {
                arguments(input.clone())?
            };
            if let Some(title) = &args.title {
                validate_text(title, 500, true)?;
            }
            if let Some(description) = &args.description {
                validate_text(description, 64000, false)?;
            }
            ensure!(
                args.title.is_some()
                    || args.description.is_some()
                    || args.acceptance_criteria.is_some()
                    || args.status_id.is_some()
                    || args.priority.is_some()
                    || args.parent_issue_id.is_some()
                    || args.clear_parent == Some(true),
                super::errors::rejection_with_message(
                    utils::mcp_error::Category::Validation,
                    "No Issue changes supplied"
                )
            );
            ensure!(
                !(args.parent_issue_id.is_some() && args.clear_parent == Some(true)),
                super::errors::rejection(Category::Validation)
            );
            remote.require_project(args.project_id).await?;
            remote
                .operations()
                .submit_and_wait(
                    key,
                    args.request_id,
                    args.project_id,
                    name.into(),
                    input,
                    json!({"project_id":args.project_id,"issue_id":args.issue_id}),
                    move |id| async move {
                        if let Err(error) =
                            owned.require_issue(args.project_id, args.issue_id).await
                        {
                            return validation_failure(error);
                        }
                        if let Some(status) = args.status_id
                            && let Err(error) = owned.require_status(args.project_id, status).await
                        {
                            return validation_failure(error);
                        }
                        let mut request = UpdateIssueRequest {
                            title: args.title,
                            description: args.description.map(Some),
                            acceptance_criteria: args.acceptance_criteria,
                            status_id: args.status_id,
                            priority: args.priority.map(Some),
                            parent_issue_id: if args.clear_parent == Some(true) {
                                Some(None)
                            } else {
                                args.parent_issue_id.map(Some)
                            },
                            ..Default::default()
                        };
                        let result: Result<_, local_remote::IssueMutationError> = async {
                            let expected = super::issue_versions::EditObservation::current_patch(
                                &args.edit_token,
                                args.project_id,
                                args.issue_id,
                                &mut request,
                            )?;
                            let mut tx = owned.pool.begin_with("BEGIN IMMEDIATE").await?;
                            let (issue, search_changed) = local_remote::update_issue_on(
                                &mut tx, args.issue_id, request, Some(expected), None,
                            )
                            .await?;
                            let value = json!({"issue_id":issue.id,"url":owned.config.issue_url(args.project_id,issue.id),"implementation_started":false});
                            owned.operations().succeed_in(&mut tx, id, &value).await?;
                            if search_changed {
                                db::issue_search::commit(tx, &owned.pool).await
                            } else {
                                tx.commit().await
                            }
                            .map_err(local_remote::issue_commit_failure)?;
                            Ok(value)
                        }
                        .await;
                        match result {
                            Ok(value) => ("succeeded", value),
                            Err(error) => domain_failure(error),
                        }
                    },
                )
                .await?
        }
        _ => return Err(super::errors::rejection(Category::Validation)),
    };
    Ok(remote.receipt_value(receipt))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ApiError;

    #[tokio::test]
    async fn status_and_specification_share_the_guarded_issue_update() {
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
        let write = |name, input| call(&remote, &principal, name, input);
        let initial = read().await.unwrap();
        let initial_status = &initial["status_id"];
        let ready = Uuid::new_v4();
        sqlx::query("INSERT INTO local_project_statuses(id,project_id,name,color,sort_order) VALUES(?,?,'Ready','blue',1)")
            .bind(ready).bind(project).execute(&remote.pool).await.unwrap();
        let mut search_updates = db::issue_search::subscribe(&remote.pool);

        let mut combined = json!({
            "project_id":project,"issue_id":issue,"request_id":Uuid::new_v4(),
            "edit_token":initial["edit_token"],"status_id":ready,
            "description":"new specification","acceptance_criteria":"new verification",
            "parent_issue_id":issue
        });
        let failed = write("update_issue", combined.clone()).await.unwrap();
        assert_eq!(failed["status"], "failed", "{failed}");
        assert_eq!(read().await.unwrap(), initial);
        assert!(!search_updates.has_changed().unwrap());

        combined.as_object_mut().unwrap().remove("parent_issue_id");
        combined["request_id"] = json!(Uuid::new_v4());
        let saved = write("update_issue", combined.clone()).await.unwrap();
        assert_eq!(saved["status"], "succeeded", "{saved}");
        assert_eq!(write("update_issue", combined).await.unwrap(), saved);
        let ready_issue = read().await.unwrap();
        assert_eq!(ready_issue["description_page"], "new specification");
        assert_eq!(ready_issue["acceptance_criteria_page"], "new verification");
        assert_eq!(ready_issue["status_id"], json!(ready));
        assert!(search_updates.has_changed().unwrap());
        search_updates.borrow_and_update();

        let mut status = json!({
            "project_id":project,"issue_id":issue,"request_id":Uuid::new_v4(),
            "edit_token":initial["edit_token"],"status_id":initial_status
        });
        let stale = write("set_issue_status", status.clone()).await.unwrap();
        assert_eq!(stale["error"]["category"], "conflict");
        assert_eq!(read().await.unwrap(), ready_issue);

        status["request_id"] = json!(Uuid::new_v4());
        status["edit_token"] = ready_issue["edit_token"].clone();
        let moved = write("set_issue_status", status.clone()).await.unwrap();
        assert_eq!(moved["status"], "succeeded", "{moved}");
        assert_eq!(moved["operation"], "set_issue_status");
        assert_eq!(
            write("set_issue_status", status.clone()).await.unwrap(),
            moved
        );
        assert!(write("update_issue", status).await.is_err());
        assert_eq!(read().await.unwrap()["status_id"], *initial_status);
        assert!(!search_updates.has_changed().unwrap());

        let result = super::super::issue_versions::call(
            &remote, &principal, "set_issue_acceptance_result",
            json!({
                "project_id":project,"issue_id":issue,"request_id":Uuid::new_v4(),
                "edit_token":ready_issue["edit_token"],"acceptance_result":"verified after status change"
            }),
        ).await.unwrap();
        assert_eq!(result["status"], "succeeded", "{result}");
        assert_eq!(read().await.unwrap()["status_id"], *initial_status);
    }

    #[test]
    fn invalid_issue_text_is_a_proven_preflight_rejection() {
        let error = validate_text(" ", 500, true).unwrap_err();
        let diagnostic = super::super::errors::diagnostic(&error, true);
        assert_eq!(diagnostic.category, Category::Validation);
        assert_eq!(diagnostic.outcome, utils::mcp_error::Outcome::Failed);
        let (_, value) = validation_failure(super::super::errors::rejection(Category::NotFound));
        assert_eq!(value["error"]["category"], "not_found");
        assert_eq!(value["error"]["outcome"], "failed");
    }

    #[test]
    fn domain_failures_preserve_terminal_evidence_without_exposing_details() {
        use local_remote::IssueMutationError::{Failed, OutcomeUnknown};
        for (error, expected_status, expected_code) in [
            (
                Failed(ApiError::BadRequest(
                    "private-token /host/path SELECT secret".into(),
                )),
                "failed",
                "validation_failed",
            ),
            (
                Failed(ApiError::Conflict("private-token".into())),
                "failed",
                "revision_conflict",
            ),
            (
                Failed(ApiError::BadRequest("Issue not found".into())),
                "failed",
                "not_found",
            ),
            (
                Failed(ApiError::Forbidden("private-token".into())),
                "failed",
                "permission_denied",
            ),
            (
                Failed(ApiError::Database(sqlx::Error::PoolClosed)),
                "failed",
                "unavailable",
            ),
            (
                Failed(ApiError::Io(std::io::Error::other("private-token"))),
                "failed",
                "internal_error",
            ),
            (
                OutcomeUnknown(ApiError::BadRequest("private-token".into())),
                "uncertain",
                "domain_outcome_unavailable",
            ),
        ] {
            let (status, value) = domain_failure(error);
            assert_eq!(status, expected_status);
            assert_eq!(value["code"], expected_code);
            assert!(!value.to_string().contains("private-token"));
            assert!(!value.to_string().contains("/host/path"));
            assert!(!value.to_string().contains("SELECT"));
        }
    }

    #[tokio::test]
    async fn writer_contention_is_a_definite_failure_without_sql_details() {
        let dir = tempfile::tempdir().unwrap();
        let options = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(dir.path().join("private.sqlite"))
            .create_if_missing(true)
            .busy_timeout(std::time::Duration::from_millis(25));
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(2)
            .connect_with(options)
            .await
            .unwrap();
        sqlx::query("CREATE TABLE private_input(value TEXT)")
            .execute(&pool)
            .await
            .unwrap();
        let held = pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
        let error = sqlx::query("INSERT INTO private_input VALUES('SECRET')")
            .execute(&pool)
            .await
            .unwrap_err();
        let (status, value) =
            domain_failure(local_remote::IssueMutationError::Failed(error.into()));
        assert_eq!(status, "failed");
        assert_eq!(value["error"]["category"], "busy");
        assert_eq!(value["error"]["outcome"], "failed");
        for marker in ["INSERT", "private_input", "SECRET", "private.sqlite"] {
            assert!(!value.to_string().contains(marker));
        }
        held.rollback().await.unwrap();
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM private_input")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(count, 0);
        pool.close().await;
    }

    #[tokio::test]
    async fn unreadable_receipts_never_report_success_or_leak_the_damaged_payload() {
        let (remote, _, principal, target, _) = super::super::runtime_write_tests::fixture().await;
        let request = Uuid::new_v4();
        let targets = json!({"workspace_id":target.workspace_id});
        let receipt = remote
            .operations()
            .submit_and_wait(
                remote.principal_key(&principal),
                request,
                target.project_id,
                "fixture".into(),
                json!({}),
                targets.clone(),
                |_| async { ("succeeded", json!({"accepted":true})) },
            )
            .await
            .unwrap();
        let operation = receipt.id;
        let valid = remote.receipt_value(receipt);
        assert_eq!(valid["status"], "succeeded");
        assert_eq!(valid["targets"], targets);
        for (stored_targets, stored_result, status) in [
            (
                targets.to_string(),
                Some("{private-token-not-json"),
                "succeeded",
            ),
            (targets.to_string(), None, "succeeded"),
            (targets.to_string(), Some("null"), "failed"),
            ("private-token-not-json".into(), Some("{}"), "succeeded"),
        ] {
            sqlx::query("UPDATE remote_mcp_operations SET targets=?,result=?,status=? WHERE id=?")
                .bind(stored_targets)
                .bind(stored_result)
                .bind(status)
                .bind(operation)
                .execute(&remote.pool)
                .await
                .unwrap();
            let value = call(
                &remote,
                &principal,
                "get_operation",
                json!({"project_id":target.project_id,"request_id":request}),
            )
            .await
            .unwrap();
            assert_eq!(value["status"], "uncertain");
            assert_eq!(value["result"]["code"], "receipt_unreadable");
            assert_eq!(value["operation_id"], operation.to_string());
            assert!(!value.to_string().contains("private-token"));
        }
        sqlx::query("UPDATE remote_mcp_operations SET targets=?,result=?,status='failed' WHERE id=?")
            .bind(json!({"workspace_id":target.workspace_id,"purpose":"SECRET user text","target":{"path":"/private/SECRET"}}).to_string())
            .bind(json!({"code":"resource_busy","path":"/private/SECRET","partial_possible":true}).to_string()).bind(operation)
            .execute(&remote.pool).await.unwrap();
        let safe = remote.receipt_value(
            remote
                .operations()
                .by_request(&remote.principal_key(&principal), request)
                .await
                .unwrap(),
        );
        assert_eq!(
            safe["targets"]["workspace_id"],
            target.workspace_id.to_string()
        );
        assert_eq!(safe["result"]["partial_possible"], true);
        assert!(!safe.to_string().contains("SECRET"));
        assert!(!safe.to_string().contains("/private"));
        // Stored diagnostic fields are untrusted, even in a valid JSON object.
        for damaged in [
            json!("SELECT credential FROM /private/SECRET"),
            json!(["SECRET"]),
            json!({"category":"conflict","outcome":"failed","message":"SECRET","extra":"/private"}),
        ] {
            sqlx::query(
                "UPDATE remote_mcp_operations SET targets=?,result=?,status='uncertain' WHERE id=?",
            )
            .bind(targets.to_string())
            .bind(json!({"error":damaged}).to_string())
            .bind(operation)
            .execute(&remote.pool)
            .await
            .unwrap();
            let value = remote.receipt_value(
                remote
                    .operations()
                    .by_request(&remote.principal_key(&principal), request)
                    .await
                    .unwrap(),
            );
            assert_eq!(value["error"]["outcome"], "unknown");
            assert_eq!(value["result"]["error"]["outcome"], "unknown");
            assert!(!value.to_string().contains("SECRET"));
            assert!(!value.to_string().contains("/private"));
        }
        // A pending receipt has no final result yet; that absence is normal.
        sqlx::query(
            "UPDATE remote_mcp_operations SET targets=?,result=NULL,status='running' WHERE id=?",
        )
        .bind(targets.to_string())
        .bind(operation)
        .execute(&remote.pool)
        .await
        .unwrap();
        let value = call(
            &remote,
            &principal,
            "get_operation",
            json!({"project_id":target.project_id,"request_id":request}),
        )
        .await
        .unwrap();
        assert_eq!(value["status"], "running");
        assert!(value["result"].is_null());
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM remote_mcp_operations")
            .fetch_one(&remote.pool)
            .await
            .unwrap();
        assert_eq!(count, 1);
    }
}
