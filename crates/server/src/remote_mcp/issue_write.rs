//! Ordinary Issue mutations, separate from execution. Domain writes reuse the
//! local Board services; the remote boundary owns scope and request receipts.
use anyhow::ensure;
use api_types::{
    issue::{CreateIssueRequest, UpdateIssueRequest},
    issue_relationship::{CreateIssueRelationshipRequest, IssueRelationshipType},
};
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
    issue_versions::EditObservation,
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
    /// IDs of Issues to link as Related when creating the Issue. Candidates can be found using search_issues.
    #[serde(default)]
    related_issue_ids: Vec<Uuid>,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct TextEdit {
    /// Exact, unique text including whitespace and case. Include context for insertions.
    #[schemars(length(min = 1))]
    old_text: String,
    /// Replacement text. Use an empty string to delete.
    new_text: String,
}

fn apply_edits(mut text: String, edits: Vec<TextEdit>, field: &str) -> Result<String, Value> {
    for (index, TextEdit { old_text, new_text }) in edits.into_iter().enumerate() {
        let failure = |reason: &str| {
            json!({
                "code":"edit_match_failed", "field":field, "index":index, "reason":reason,
                "message":"Review the text and use a new request_id for corrected edits.",
                "error":{"category":"validation"}
            })
        };
        let start = text.find(&old_text).ok_or_else(|| failure("no_match"))?;
        // Resume one character after the start so overlapping matches count.
        let next = start + old_text.ceil_char_boundary(1);
        if text[next..].contains(&old_text) {
            return Err(failure("multiple_matches"));
        }
        text.replace_range(start..start + old_text.len(), &new_text);
    }
    Ok(text)
}

#[derive(Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct UpdateArgs {
    project_id: Uuid,
    request_id: Uuid,
    issue_id: Uuid,
    /// Pass edit_token from get_issue or the preceding update_issue or create_issue_version result.
    edit_token: String,
    #[schemars(length(min = 1, max = 500))]
    title: Option<String>,
    /// Full description. An empty string clears it. Omit when using description_edits.
    #[schemars(length(max = 64000))]
    description: Option<String>,
    /// Full acceptance criteria. An empty string clears them. Omit when using acceptance_criteria_edits.
    #[schemars(length(max = 64000))]
    acceptance_criteria: Option<String>,
    /// Ordered replacements in the saved description. Cannot combine with description.
    #[schemars(length(min = 1))]
    description_edits: Option<Vec<TextEdit>>,
    /// Ordered replacements in the saved criteria. Cannot combine with acceptance_criteria.
    #[schemars(length(min = 1))]
    acceptance_criteria_edits: Option<Vec<TextEdit>>,
    status_id: Option<Uuid>,
    /// Omitted/null preserves priority. Set medium explicitly to reset.
    priority: Option<api_types::IssuePriority>,
    /// Set or replace the parent. Omitted/null preserves the existing parent.
    parent_issue_id: Option<Uuid>,
    /// Explicitly detach only the parent relationship. Cannot combine with a parent ID.
    clear_parent: Option<bool>,
}

impl UpdateArgs {
    fn partial(&self) -> bool {
        self.description_edits.is_some() || self.acceptance_criteria_edits.is_some()
    }

    fn changes_specification(&self) -> bool {
        self.partial() || self.description.is_some() || self.acceptance_criteria.is_some()
    }

    fn changes_attributes(&self) -> bool {
        self.title.is_some()
            || self.status_id.is_some()
            || self.priority.is_some()
            || self.parent_issue_id.is_some()
            || self.clear_parent == Some(true)
    }

    fn validate(&self) -> anyhow::Result<()> {
        if let Some(title) = &self.title {
            validate_text(title, 500, true)?;
        }
        if let Some(description) = &self.description {
            validate_text(description, 64000, false)?;
        }
        for (full, edits) in [
            (&self.description, &self.description_edits),
            (&self.acceptance_criteria, &self.acceptance_criteria_edits),
        ] {
            if let Some(edits) = edits {
                ensure!(
                    full.is_none()
                        && !edits.is_empty()
                        && edits.iter().all(|edit| !edit.old_text.is_empty()),
                    super::errors::rejection_with_message(
                        Category::Validation,
                        "Use either full text or nonempty edits with nonempty old_text per field"
                    )
                );
            }
        }
        ensure!(
            self.changes_specification() || self.changes_attributes(),
            super::errors::rejection_with_message(
                utils::mcp_error::Category::Validation,
                "No Issue changes supplied"
            )
        );
        ensure!(
            !(self.parent_issue_id.is_some() && self.clear_parent == Some(true)),
            super::errors::rejection(Category::Validation)
        );
        Ok(())
    }

    async fn save(
        self,
        remote: &Remote,
        id: Uuid,
        return_token: bool,
    ) -> Result<(&'static str, Value), local_remote::IssueMutationError> {
        let partial = self.partial();
        let specification = self.changes_specification();
        let attributes = self.changes_attributes();
        let mut request = UpdateIssueRequest {
            title: self.title,
            description: self.description.map(Some),
            acceptance_criteria: self.acceptance_criteria,
            status_id: self.status_id,
            priority: self.priority.map(Some),
            parent_issue_id: if self.clear_parent == Some(true) {
                Some(None)
            } else {
                self.parent_issue_id.map(Some)
            },
            ..Default::default()
        };

        let (observed, expected) =
            EditObservation::decode(&self.edit_token, self.project_id, self.issue_id)?;
        let mut tx = remote.pool.begin_with("BEGIN IMMEDIATE").await?;
        let current = observed.current_on(&mut tx).await?;
        if specification {
            request.expected_version_id = Some(observed.version);
            request.expected_version_revision = Some(observed.spec_revision);
        }
        if partial {
            // Fail stale writes before revealing anything about matches.
            if current.version != observed.version
                || current.spec_revision != observed.spec_revision
                || (attributes && current.issue_revision != observed.issue_revision)
            {
                return Err(crate::error::ApiError::Conflict("Issue changed".into()).into());
            }
            let detail =
                local_remote::issue_versions::detail_on(&mut tx, self.issue_id, current.version)
                    .await?;
            if let Some(edits) = self.description_edits {
                let text = match apply_edits(
                    detail.version.description.unwrap_or_default(),
                    edits,
                    "description",
                ) {
                    Ok(text) => text,
                    Err(value) => return Ok(("failed", value)),
                };
                if let Err(error) = validate_text(&text, 64000, false) {
                    return Ok(validation_failure(error));
                }
                request.description = Some(Some(text));
            }
            if let Some(edits) = self.acceptance_criteria_edits {
                request.acceptance_criteria = Some(
                    match apply_edits(
                        detail.acceptance_criteria.unwrap_or_default(),
                        edits,
                        "acceptance_criteria",
                    ) {
                        Ok(text) => text,
                        Err(value) => return Ok(("failed", value)),
                    },
                );
            }
        }
        let edit =
            local_remote::issue_events::Edit::begin(&remote.pool, &mut tx, self.issue_id).await;
        let (issue, search_changed) =
            local_remote::update_issue_on(&mut tx, self.issue_id, request, Some(expected), None)
                .await?;
        let mut value = json!({"issue_id":issue.id,"url":remote.config.issue_url(self.project_id,issue.id),"implementation_started":false});
        if return_token && current == observed {
            value["edit_token"] = json!(observed.current_on(&mut tx).await?.encode());
        }
        remote.operations().succeed_in(&mut tx, id, &value).await?;
        edit.commit(&remote.pool, tx, search_changed)
            .await
            .map_err(local_remote::issue_commit_failure)?;
        Ok(("succeeded", value))
    }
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
            "Create an Issue with an explicit status_id from the Project and optionally link Related Issues with related_issue_ids. Choose TODO for candidates or investigation and Ready for agreed implementation. Creating an Issue alone does not start a Run. Optional parent_issue_id creates a subissue in the same Project. Read get_issue to verify its parent. Success includes the Issue UUID and simple_id. Use one stable request_id and inspect get_operation after a lost response.",
        ),
        definition::<UpdateArgs>(
            "update_issue",
            "Update an Issue's specification, acceptance criteria, and attributes. For each field send full text (including initial input or empty to clear) or nonempty description_edits / acceptance_criteria_edits. Each old_text must match exactly once after previous replacements, including overlaps. Use empty new_text to delete. Correct failures with a new request_id. Save status atomically with edits. Use result.edit_token for the next update_issue. If omitted, re-read get_issue and review intervening changes first. For a status-only change, use set_issue_status. Save acceptance results separately with set_issue_acceptance_result. This tool does not steer or start Runs.",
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
                let mut failed_related_issue_id = None;
                let result:Result<_,local_remote::IssueMutationError>=async {
                    let mut tx=owned.pool.begin_with("BEGIN IMMEDIATE").await?;
                    let issue=local_remote::create_issue_on(&mut tx,request,&args.tag_ids).await?;
                    for related_issue_id in args.related_issue_ids {
                        local_remote::issue_relations::create_on(
                            &mut tx,
                            &CreateIssueRelationshipRequest {
                                id: None,
                                issue_id: issue.id,
                                related_issue_id,
                                relationship_type: IssueRelationshipType::Related,
                            },
                            None, // The source was created in this Project under the same writer lock.
                        )
                        .await
                        .inspect_err(|_| failed_related_issue_id = Some(related_issue_id))?;
                    }
                    let value=json!({"issue_id":issue.id,"simple_id":issue.simple_id,"url":owned.config.issue_url(args.project_id,id),"implementation_started":false});
                    owned.operations().succeed_in(&mut tx,id,&value).await?;
                    local_remote::issue_events::added(&owned.pool,tx,issue.id,None).await.map_err(local_remote::issue_commit_failure)?;
                    Ok(value)
                }.await;
                match result {
                    Ok(value) => ("succeeded", value),
                    Err(error) => {
                        let (status, mut value) = domain_failure(error);
                        if let Some(related_issue_id) = failed_related_issue_id {
                            value["error"]["related_issue_id"] = json!(related_issue_id);
                        }
                        (status, value)
                    }
                }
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
            args.validate()?;
            let return_token = name == "update_issue";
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
                        args.save(&owned, id, return_token)
                            .await
                            .unwrap_or_else(domain_failure)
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
    async fn create_issue_links_more_than_fifty_related_issues_and_preserves_receipt_input() {
        let (remote, _, principal, target, parent) =
            super::super::runtime_write_tests::fixture().await;
        let project = target.project_id;
        let status: Uuid = sqlx::query_scalar("SELECT status_id FROM local_issues WHERE id=?")
            .bind(parent)
            .fetch_one(&remote.pool)
            .await
            .unwrap();
        let done = Uuid::new_v4();
        sqlx::query("INSERT INTO local_project_statuses(id,project_id,name,color,sort_order) VALUES(?,?,'Done','green',1)")
            .bind(done).bind(project).execute(&remote.pool).await.unwrap();
        let tag = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO local_tags(id,project_id,name,color) VALUES(?,?,'fixture','blue')",
        )
        .bind(tag)
        .bind(project)
        .execute(&remote.pool)
        .await
        .unwrap();
        let mut related = Vec::new();
        for number in 100..151 {
            let id = Uuid::new_v4();
            sqlx::query("INSERT INTO local_issues(id,project_id,issue_number,simple_id,status_id,title,archived,completed_at,sort_order) VALUES(?,?,?,?,?,'Related fixture',1,datetime('now'),0)")
                .bind(id).bind(project).bind(number).bind(format!("TEST-{number}")).bind(done)
                .execute(&remote.pool).await.unwrap();
            related.push(id);
        }
        let first = related[0];
        related.push(first);
        let create = async |input| call(&remote, &principal, "create_issue", input).await;
        let input = json!({
            "project_id":project, "status_id":status, "request_id":Uuid::new_v4(),
            "title":"Related batch", "related_issue_ids":related, "parent_issue_id":parent,
            "tag_ids":[tag], "acceptance_criteria":"check all relations"
        });
        let receipt = create(input.clone()).await.unwrap();
        assert_eq!(receipt["status"], "succeeded", "{receipt}");
        assert_eq!(create(input.clone()).await.unwrap(), receipt);
        let issue: Uuid = serde_json::from_value(receipt["result"]["issue_id"].clone()).unwrap();
        assert!(!receipt["result"]["simple_id"].as_str().unwrap().is_empty());
        assert!(
            receipt["result"]["url"]
                .as_str()
                .unwrap()
                .contains(&issue.to_string())
        );
        assert_eq!(receipt["result"]["implementation_started"], false);
        let saved: (Uuid, Uuid, Option<String>, Option<String>) = sqlx::query_as(
            "SELECT i.parent_issue_id,i.status_id,v.description,v.acceptance_criteria FROM local_issues i JOIN issue_versions v ON v.id=i.current_version_id WHERE i.id=?"
        ).bind(issue).fetch_one(&remote.pool).await.unwrap();
        assert_eq!(
            saved,
            (parent, status, None, Some("check all relations".into()))
        );
        let saved_tag: Uuid =
            sqlx::query_scalar("SELECT tag_id FROM local_issue_tags WHERE issue_id=?")
                .bind(issue)
                .fetch_one(&remote.pool)
                .await
                .unwrap();
        assert_eq!(saved_tag, tag);

        let list = async |issue, cursor| {
            super::super::issue_relationships::call(
                &remote,
                &principal,
                "list_issue_relationships",
                json!({"project_id":project, "issue_id":issue, "limit":50, "cursor":cursor}),
            )
            .await
            .unwrap()
        };
        let page = list(issue, Value::Null).await;
        let next = list(issue, page["next_cursor"].clone()).await;
        let items: Vec<_> = page["items"]
            .as_array()
            .unwrap()
            .iter()
            .chain(next["items"].as_array().unwrap())
            .collect();
        assert_eq!(items.len(), 51);
        assert!(
            items
                .iter()
                .all(|item| item["relationship_type"] == "related")
        );
        let outgoing = items
            .iter()
            .find(|item| item["related_issue_id"] == json!(first))
            .unwrap();
        let back = list(first, Value::Null).await;
        assert_eq!(back["items"].as_array().unwrap().len(), 1);
        assert_eq!(back["items"][0]["id"], outgoing["id"]);
        assert_eq!(back["items"][0]["related_issue_id"], json!(issue));

        for ids in [&related[1..], &related[..51]] {
            let mut changed = input.clone();
            changed["related_issue_ids"] = json!(ids);
            assert!(create(changed).await.is_err());
        }
        let mut reordered = input.clone();
        reordered["related_issue_ids"]
            .as_array_mut()
            .unwrap()
            .swap(0, 1);
        assert!(create(reordered).await.is_err());

        let without = json!({
            "project_id":project, "status_id":status, "request_id":Uuid::new_v4(), "title":"Plain Issue"
        });
        let plain = create(without.clone()).await.unwrap();
        assert_eq!(plain["status"], "succeeded");
        let mut empty = without;
        empty["related_issue_ids"] = json!([]);
        assert!(create(empty.clone()).await.is_err());
        empty["request_id"] = json!(Uuid::new_v4());
        let empty = create(empty).await.unwrap();
        assert_eq!(empty["status"], "succeeded");
        for receipt in [plain, empty] {
            let issue = serde_json::from_value(receipt["result"]["issue_id"].clone()).unwrap();
            assert_eq!(list(issue, Value::Null).await["items"], json!([]));
        }
    }

    #[tokio::test]
    async fn create_issue_rolls_back_relations_and_identifies_the_failing_input() {
        let (remote, _, principal, target, good) =
            super::super::runtime_write_tests::fixture().await;
        let project = target.project_id;
        let status: Uuid = sqlx::query_scalar("SELECT status_id FROM local_issues WHERE id=?")
            .bind(good)
            .fetch_one(&remote.pool)
            .await
            .unwrap();
        let tag = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO local_tags(id,project_id,name,color) VALUES(?,?,'fixture','blue')",
        )
        .bind(tag)
        .bind(project)
        .execute(&remote.pool)
        .await
        .unwrap();
        let rejected = Uuid::new_v4();
        let foreign_project = Uuid::new_v4();
        let foreign = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO projects(id,name,key) VALUES(?,'private foreign project','FOREIGN')",
        )
        .bind(foreign_project)
        .execute(&remote.pool)
        .await
        .unwrap();
        for (id, project, number, title) in [
            (rejected, project, 100, "reject relation"),
            (foreign, foreign_project, 1, "private foreign Issue"),
        ] {
            sqlx::query("INSERT INTO local_issues(id,project_id,issue_number,simple_id,status_id,title,sort_order) VALUES(?,?,?,?,?,?,0)")
                .bind(id).bind(project).bind(number).bind(format!("FIXTURE-{number}")).bind(status)
                .bind(title).execute(&remote.pool).await.unwrap();
        }
        sqlx::query("CREATE TRIGGER reject_fixture_relation BEFORE INSERT ON local_issue_relationships WHEN (SELECT title FROM local_issues WHERE id=NEW.related_issue_id)='reject relation' BEGIN SELECT RAISE(ABORT,'private failure detail'); END")
            .execute(&remote.pool).await.unwrap();
        let counts = async || -> (i64, i64, i64, i64) {
            sqlx::query_as("SELECT (SELECT count(*) FROM local_issues),(SELECT count(*) FROM issue_versions),(SELECT count(*) FROM local_issue_tags),(SELECT count(*) FROM local_issue_relationships)")
                .fetch_one(&remote.pool).await.unwrap()
        };
        let baseline = counts().await;
        let input = |related| {
            json!({
                "project_id":project, "status_id":status, "request_id":Uuid::new_v4(),
                "title":"Must be atomic", "related_issue_ids":related, "tag_ids":[tag]
            })
        };
        let create = async |input| call(&remote, &principal, "create_issue", input).await;
        let malformed = input(json!([good, "not-a-uuid"]));
        let malformed_id: Uuid = serde_json::from_value(malformed["request_id"].clone()).unwrap();
        assert!(create(malformed).await.is_err());
        let readonly = Principal {
            scopes: ["lvk:read".into()].into_iter().collect(),
            ..principal.clone()
        };
        let denied = input(json!([good]));
        let denied_id: Uuid = serde_json::from_value(denied["request_id"].clone()).unwrap();
        assert!(
            call(&remote, &readonly, "create_issue", denied)
                .await
                .is_err()
        );
        for id in [malformed_id, denied_id] {
            let exists: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM remote_mcp_operations WHERE request_id=?)",
            )
            .bind(id)
            .fetch_one(&remote.pool)
            .await
            .unwrap();
            assert!(!exists);
        }
        for (bad, category) in [
            (Uuid::new_v4(), "not_found"),
            (foreign, "validation"),
            (rejected, "internal"),
        ] {
            let input = input(json!([good, good, bad]));
            let receipt = create(input.clone()).await.unwrap();
            assert_eq!(receipt["status"], "failed", "{receipt}");
            assert_eq!(receipt["error"]["category"], category, "{receipt}");
            assert_eq!(receipt["error"]["related_issue_id"], json!(bad));
            assert_eq!(create(input.clone()).await.unwrap(), receipt);
            let observed = call(
                &remote,
                &principal,
                "get_operation",
                json!({
                    "project_id":project,"request_id":input["request_id"],
                }),
            )
            .await
            .unwrap();
            assert_eq!(observed["error"], receipt["error"]);
            assert!(!receipt.to_string().contains("private"));
            assert_eq!(counts().await, baseline);
        }

        sqlx::query("CREATE TRIGGER reject_fixture_success BEFORE UPDATE ON remote_mcp_operations WHEN NEW.operation='create_issue' AND NEW.status='succeeded' BEGIN SELECT RAISE(ABORT,'reject success receipt'); END")
            .execute(&remote.pool).await.unwrap();
        let receipt = create(input(json!([good]))).await.unwrap();
        assert_eq!(receipt["status"], "failed", "{receipt}");
        assert!(receipt["error"].get("related_issue_id").is_none());
        assert_eq!(counts().await, baseline);
    }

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
        assert!(moved["result"].get("edit_token").is_none());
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

    #[tokio::test]
    async fn clone_and_chain_partial_edits_with_durable_tokens() {
        let (remote, _, principal, target, issue) =
            super::super::runtime_write_tests::fixture().await;
        let project = target.project_id;
        let read = || {
            super::super::read::call(
                &remote,
                "get_issue",
                json!({"project_id":project,"issue_id":issue,"limit":16000}),
            )
        };
        let update = |input| call(&remote, &principal, "update_issue", input);
        let initial = read().await.unwrap();
        let prefix = "長い本文\n".repeat(1800);
        let full = update(json!({
            "project_id":project,"issue_id":issue,"request_id":Uuid::new_v4(),
            "edit_token":initial["edit_token"],"description":format!("{prefix}末尾\n削除"),
            "acceptance_criteria":"旧条件", "description_edits":null
        }))
        .await
        .unwrap();
        let copy = json!({"project_id":project,"issue_id":issue,"request_id":Uuid::new_v4(),
            "source_version_id":initial["current_version_id"],"edit_token":full["result"]["edit_token"]});
        let clone = |input| {
            super::super::issue_versions::call(&remote, &principal, "create_issue_version", input)
        };
        let cloned = clone(copy.clone()).await.unwrap();
        let mut search = db::issue_search::subscribe(&remote.pool);
        let (send, events) = std::sync::mpsc::channel();
        let _guard = db::domain_events::register(
            &remote.pool,
            std::sync::Arc::new(move |batch| {
                for event in batch {
                    if let db::domain_events::Detail::IssueUpdated { changed_fields } = event.detail
                    {
                        send.send(changed_fields).unwrap();
                    }
                }
            }),
        );
        let patch = json!({
            "project_id":project,"issue_id":issue,"request_id":Uuid::new_v4(),
            "edit_token":cloned["result"]["edit_token"], "title":"変更後",
            "description_edits":[{"old_text":"末尾\n削除","new_text":"仮\n削除"},
              {"old_text":"仮","new_text":"仮追記"},{"old_text":"\n削除","new_text":""}],
            "acceptance_criteria":"条件\n確認"
        });
        let first = update(patch.clone()).await.unwrap();
        assert_eq!(first["status"], "succeeded", "{first}");
        assert!(search.has_changed().unwrap());
        search.borrow_and_update();
        let second = update(json!({
            "project_id":project,"issue_id":issue,"request_id":Uuid::new_v4(),
            "edit_token":first["result"]["edit_token"],
            "description_edits":[{"old_text":"仮追記","new_text":"確定"}],
            "acceptance_criteria_edits":[{"old_text":"条件","new_text":"必須条件"},{"old_text":"必須条件\n","new_text":""}]
        })).await.unwrap();
        let final_state = read().await.unwrap();
        assert_eq!(second["result"]["edit_token"], final_state["edit_token"]);
        assert_eq!(final_state["description_page"], format!("{prefix}確定"));
        assert_eq!(final_state["acceptance_criteria_page"], "確認");
        assert_eq!(final_state["title"], "変更後");
        assert!(search.has_changed().unwrap());
        assert_eq!(clone(copy).await.unwrap(), cloned);
        assert_eq!(update(patch).await.unwrap(), first);
        assert_eq!(
            events.try_recv().unwrap(),
            ["title", "description", "acceptance_criteria"]
        );
        assert_eq!(
            events.try_recv().unwrap(),
            ["description", "acceptance_criteria"]
        );
        assert!(events.try_recv().is_err());
        for receipt in [&cloned, &first] {
            let replay = call(
                &remote,
                &principal,
                "get_operation",
                json!({"request_id":receipt["request_id"]}),
            )
            .await
            .unwrap();
            assert_eq!(replay["result"], receipt["result"]);
        }
        for stale in [&full, &first] {
            let failed = update(json!({"project_id":project,"issue_id":issue,"request_id":Uuid::new_v4(),
                "edit_token":stale["result"]["edit_token"],"description_edits":[{"old_text":"absent","new_text":""}]})).await.unwrap();
            assert_eq!(failed["error"]["category"], "conflict");
        }
    }

    #[tokio::test]
    async fn partial_edit_failures_are_atomic_private_and_replayable() {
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
        let update = |input| call(&remote, &principal, "update_issue", input);
        let initial = read().await.unwrap();
        let base = json!({"project_id":project,"issue_id":issue});
        let input = |token: &Value, patch: Value| {
            let mut request = base.clone();
            request["request_id"] = json!(Uuid::new_v4());
            request["edit_token"] = token.clone();
            request
                .as_object_mut()
                .unwrap()
                .extend(patch.as_object().unwrap().clone());
            request
        };
        for patch in [
            json!({"description_edits":[]}),
            json!({"acceptance_criteria_edits":[{"old_text":"","new_text":"new"}]}),
            json!({"description":"","description_edits":[{"old_text":"x","new_text":""}]}),
            json!({"acceptance_criteria":"x","acceptance_criteria_edits":[{"old_text":"x","new_text":""}]}),
        ] {
            assert!(update(input(&initial["edit_token"], patch)).await.is_err());
        }
        update(input(
            &initial["edit_token"],
            json!({"description":"private body","acceptance_criteria":"aaaa\n秘密"}),
        ))
        .await
        .unwrap();
        let before = read().await.unwrap();
        let token = &before["edit_token"];
        for (old, reason) in [
            ("aaa", "multiple_matches"),
            ("AAAA", "no_match"),
            ("aaaa\r\n", "no_match"),
        ] {
            let request = input(
                token,
                json!({
                    "title":"rollback","description_edits":[{"old_text":"private","new_text":"sensitive"}],
                    "acceptance_criteria_edits":[{"old_text":"秘密","new_text":"private"},{"old_text":old,"new_text":"sensitive"}]
                }),
            );
            let failed = update(request.clone()).await.unwrap();
            assert_eq!(failed["status"], "failed");
            assert_eq!(failed["result"]["field"], "acceptance_criteria");
            assert_eq!(failed["result"]["index"], 1);
            assert_eq!(failed["result"]["reason"], reason);
            for secret in ["private", "sensitive", "秘密", "\"aaa\"", "count"] {
                assert!(!failed.to_string().contains(secret));
            }
            assert_eq!(update(request).await.unwrap(), failed);
            assert_eq!(
                call(
                    &remote,
                    &principal,
                    "get_operation",
                    json!({"request_id":failed["request_id"]})
                )
                .await
                .unwrap(),
                failed
            );
        }
        for (field, old) in [
            ("description_edits", "private"),
            ("acceptance_criteria_edits", "秘密"),
        ] {
            let failed = update(input(
                token,
                json!({(field):[{"old_text":old,"new_text":"字".repeat(64000)}]}),
            ))
            .await
            .unwrap();
            assert_eq!(failed["error"]["category"], "validation");
        }
        assert_eq!(read().await.unwrap(), before);
        let renamed = update(input(token, json!({"title":"preserve"})))
            .await
            .unwrap();
        assert_eq!(
            renamed["result"]["edit_token"],
            read().await.unwrap()["edit_token"]
        );
        let stale = update(input(
            token,
            json!({"title":"reject","description_edits":[{"old_text":"absent","new_text":""}]}),
        ))
        .await
        .unwrap();
        assert_eq!(stale["error"]["category"], "conflict");
        let request = input(
            token,
            json!({"description_edits":[{"old_text":"private body","new_text":""}]}),
        );
        let saved = update(request.clone()).await.unwrap();
        assert_eq!(saved["status"], "succeeded");
        assert!(saved["result"].get("edit_token").is_none());
        let after = read().await.unwrap();
        assert_eq!(after["title"], "preserve");
        let fresh = update(input(&after["edit_token"], json!({"description":"再入力"})))
            .await
            .unwrap();
        assert_eq!(
            fresh["result"]["edit_token"],
            read().await.unwrap()["edit_token"]
        );
        assert_eq!(update(request).await.unwrap(), saved);
        assert_eq!(
            call(
                &remote,
                &principal,
                "get_operation",
                json!({"request_id":saved["request_id"]})
            )
            .await
            .unwrap(),
            saved
        );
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
