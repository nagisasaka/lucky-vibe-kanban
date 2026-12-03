//! Internal stdio authentication/input adapter. Shares mutations and durable
//! Operations with HTTP MCP; the common internal principal is NOT Run isolation.
use api_types::{
    issue_attachments_mcp::{Get, List, STDIO_WORKSPACE_HEADER, StdioUpload, Upload},
    issue_search_mcp::{McpGetIssueArgs, McpIssueListArgs, StdioIssueReadReply},
};
use axum::{
    Extension, Json, Router,
    extract::{DefaultBodyLimit, Path, State},
    http::HeaderMap,
    routing::post,
};
use deployment::Deployment;
use rmcp::model::{CallToolResult, Content};
use serde::Deserialize;
use serde_json::{Value, json};
use services::services::container::ContainerService;
use sqlx::SqlitePool;
use utils::{mcp_error::Category, response::ApiResponse};
use uuid::Uuid;

use super::{
    attachments, errors,
    issue_mutations::{Mutation, receipt_value},
    issue_search::{self, Projection, Query},
    operations::Operations,
};
use crate::{DeploymentImpl, error::ApiError};

#[derive(Deserialize)]
struct IssueArgs {
    project_id: Option<Uuid>,
    issue_id: Option<Uuid>,
    request_id: Option<Uuid>,
    expected_revision: Option<String>,
    title: Option<String>,
    description: Option<String>,
    acceptance_criteria: Option<String>,
    acceptance_result: Option<String>,
    expected_version_id: Option<Uuid>,
    #[serde(default, deserialize_with = "api_types::some_if_present")]
    expected_acceptance_result_updated_at: Option<Option<String>>,
    status: Option<String>,
    status_id: Option<Uuid>,
    priority: Option<String>,
    parent_issue_id: Option<Uuid>,
    clear_parent: Option<bool>,
}
pub(super) fn router() -> Router<DeploymentImpl> {
    let router = Router::new()
        .route("/mcp-stdio/workflow", post(workflow))
        .route(
            "/mcp-stdio/attachments/{operation}",
            post(attachment).layer(DefaultBodyLimit::max(4 * 1024 * 1024)),
        )
        .route("/mcp-stdio/issues/{operation}", post(issue))
        .route("/mcp-stdio/operation", post(operation))
        .route("/mcp-stdio/start-workspace", post(start_workspace))
        .route("/mcp-stdio/create-session", post(create_session))
        .route("/mcp-stdio/continue", post(continue_session))
        .route("/mcp-stdio/model-capabilities", post(model_capabilities));
    #[cfg(all(target_os = "linux", feature = "developer-runtime"))]
    let router = router.route("/mcp-stdio/self-restart", post(self_restart));
    router
}

#[cfg(all(target_os = "linux", feature = "developer-runtime"))]
async fn self_restart(
    State(d): State<DeploymentImpl>,
    Extension(actor): Extension<server_access::Principal>,
    Json(args): Json<Restart>,
) -> Result<Json<ApiResponse<CallToolResult>>, ApiError> {
    owner(&actor, false)?;
    let pool = &d.db().pool;
    if !actor.scopes.contains("lvk:runtime:read")
        || !actor.scopes.contains("lvk:runtime:execute")
        || !super::environment_settings::load(pool)
            .await
            .map_err(|_| ApiError::BadRequest("Runtime settings unavailable".into()))?
            .2
            .execution_enabled
        || !sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT 1 FROM projects WHERE id=?)")
            .bind(args.project_id)
            .fetch_one(pool)
            .await?
    {
        return Err(ApiError::Forbidden(
            "Developer restart permission required".into(),
        ));
    }
    if let Some(workspace) = args.workspace_id
        && project_for_workspace(pool, workspace, None).await? != Some(args.project_id)
    {
        return Err(ApiError::Forbidden(
            "Workspace is outside stdio Project".into(),
        ));
    }
    let result = match super::self_restart::start(args.bundle) {
        Ok(value) => CallToolResult::success(vec![Content::text(value.to_string())]),
        Err(error) => {
            let mut result = CallToolResult::error(vec![Content::text(errors::message(&error))]);
            result.structured_content = Some(json!({"error":errors::diagnostic(&error, true)}));
            result
        }
    };
    Ok(Json(ApiResponse::success(result)))
}

#[cfg(all(target_os = "linux", feature = "developer-runtime"))]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Restart {
    project_id: Uuid,
    workspace_id: Option<Uuid>,
    bundle: std::path::PathBuf,
}
#[derive(Deserialize)]
struct ModelCapabilitiesInput {
    executor: Option<String>,
    variant: Option<String>,
    workspace_id: Option<Uuid>,
    repo_id: Option<Uuid>,
}

async fn model_capabilities(
    State(d): State<DeploymentImpl>,
    Extension(actor): Extension<server_access::Principal>,
    Json(args): Json<ModelCapabilitiesInput>,
) -> Result<Json<ApiResponse<Value>>, ApiError> {
    owner(&actor, false)?;
    let defaults: executors::profile::ExecutorConfig =
        d.config().read().await.executor_profile.clone().into();
    let mut config = match args.executor.as_deref() {
        None => defaults,
        Some(name) => {
            let executor: executors::executors::BaseCodingAgent =
                serde_json::from_value(json!(name))
                    .map_err(|_| ApiError::BadRequest("Unknown executor".into()))?;
            if executor == defaults.executor {
                defaults
            } else {
                executors::profile::ExecutorConfig::new(executor)
            }
        }
    };
    if args.variant.is_some() {
        config.variant = args.variant;
    }
    if args.workspace_id.is_some() && args.repo_id.is_some() {
        return Err(ApiError::BadRequest(
            "Select workspace_id or repo_id, not both".into(),
        ));
    }
    let path = if let Some(id) = args.workspace_id {
        let path: Option<String> =
            sqlx::query_scalar("SELECT container_ref FROM workspaces WHERE id=?")
                .bind(id)
                .fetch_optional(&d.db().pool)
                .await?
                .flatten();
        std::path::PathBuf::from(
            path.ok_or_else(|| ApiError::BadRequest("Workspace path unavailable".into()))?,
        )
    } else if let Some(id) = args.repo_id {
        db::models::repo::Repo::find_by_id(&d.db().pool, id)
            .await?
            .ok_or_else(|| ApiError::BadRequest("Repository not found".into()))?
            .path
    } else {
        std::env::current_dir()
            .map_err(|_| ApiError::BadRequest("Discovery working directory unavailable".into()))?
    };
    let capabilities =
        crate::routes::sessions::executor_config::initial_model_capabilities(&config, &path)
            .await?;
    Ok(Json(ApiResponse::success(
        serde_json::to_value(capabilities)
            .map_err(|_| ApiError::BadRequest("Discovery result unavailable".into()))?,
    )))
}

fn owner(actor: &server_access::Principal, write: bool) -> Result<String, ApiError> {
    if actor.channel != "internal"
        || !actor.scopes.contains("lvk:read")
        || (write && !actor.scopes.contains("lvk:write"))
    {
        return Err(ApiError::Forbidden(
            "Authenticated internal MCP actor required".into(),
        ));
    }
    Ok(json!([actor.issuer, actor.subject]).to_string())
}
fn store(deployment: &DeploymentImpl) -> Operations {
    Operations {
        pool: deployment.db().pool.clone(),
        process_instance: *super::PROCESS_INSTANCE.get_or_init(Uuid::new_v4),
    }
}
async fn attachment(
    State(d): State<DeploymentImpl>,
    Extension(actor): Extension<server_access::Principal>,
    Path(name): Path<String>,
    headers: HeaderMap,
    Json(input): Json<Value>,
) -> Result<Json<ApiResponse<CallToolResult>>, ApiError> {
    let write = name == attachments::UPLOAD;
    let principal = owner(&actor, write)?;
    let operations = store(&d);
    let workspace = headers
        .get(STDIO_WORKSPACE_HEADER)
        .and_then(|header| header.to_str().ok())
        .and_then(|id| id.parse::<Uuid>().ok());
    let result = serve_attachment(operations, principal, workspace, &name, input).await;
    let result = match result {
        Ok(result) => result,
        Err(error) => {
            let mut result = CallToolResult::error(vec![Content::text(errors::message(&error))]);
            result.structured_content = Some(json!({"error":errors::diagnostic(&error, write)}));
            result
        }
    };
    Ok(Json(ApiResponse::success(result)))
}

async fn attachment_project(
    pool: &SqlitePool,
    supplied: Option<Uuid>,
    issue: Uuid,
) -> anyhow::Result<Uuid> {
    if let Some(project) = supplied {
        return Ok(project);
    }
    sqlx::query_scalar("SELECT project_id FROM local_issues WHERE id=?")
        .bind(issue)
        .fetch_optional(pool)
        .await
        .map_err(|error| errors::rejection(errors::database_category(&error)))?
        .ok_or_else(|| errors::rejection_with_message(Category::NotFound, "Issue not found"))
}

async fn serve_attachment(
    operations: Operations,
    principal: String,
    workspace: Option<Uuid>,
    name: &str,
    input: Value,
) -> anyhow::Result<CallToolResult> {
    match name {
        attachments::UPLOAD => {
            let args: StdioUpload = super::read::arguments(input)?;
            let project_id =
                attachment_project(&operations.pool, args.project_id, args.issue_id).await?;
            let source = if let Some(path) = args.path {
                let workspace_id = workspace.ok_or_else(|| {
                    errors::rejection_with_message(
                        Category::Permission,
                        "path requires an active stdio Workspace context",
                    )
                })?;
                Some(attachments::WorkspacePath { workspace_id, path })
            } else {
                None
            };
            let basename = source
                .as_ref()
                .map(|source| attachments::workspace_filename(&source.path))
                .transpose()?;
            let original_name = args
                .original_name
                .or_else(|| basename.map(str::to_owned))
                .ok_or_else(|| {
                    errors::rejection_with_message(
                        Category::Validation,
                        "original_name is required for Host File or inline uploads",
                    )
                })?;
            let args = Upload {
                project_id,
                issue_id: args.issue_id,
                request_id: args.request_id,
                original_name,
                data_base64: args.data_base64,
                file: args.file,
                expected_sha256: args.expected_sha256,
            };
            attachments::upload(operations, principal, args, source, None, |_| String::new()).await
        }
        attachments::LIST => {
            let args: List<Option<Uuid>> = super::read::arguments(input)?;
            let project_id =
                attachment_project(&operations.pool, args.project_id, args.issue_id).await?;
            attachments::list(
                &operations.pool,
                List {
                    project_id,
                    issue_id: args.issue_id,
                    limit: args.limit,
                    cursor: args.cursor,
                },
            )
            .await
        }
        attachments::GET => {
            let args: Get<Option<Uuid>> = super::read::arguments(input)?;
            let project_id =
                attachment_project(&operations.pool, args.project_id, args.issue_id).await?;
            attachments::get(
                &operations.pool,
                Get {
                    project_id,
                    issue_id: args.issue_id,
                    attachment_id: args.attachment_id,
                },
            )
            .await
        }
        _ => Err(errors::rejection(Category::Validation)),
    }
}

#[derive(Deserialize)]
struct ReadOperation {
    project_id: Option<Uuid>,
    request_id: Uuid,
}
async fn operation(
    State(d): State<DeploymentImpl>,
    Extension(actor): Extension<server_access::Principal>,
    Json(args): Json<ReadOperation>,
) -> Result<Json<ApiResponse<Value>>, ApiError> {
    let receipt = store(&d)
        .by_request(&owner(&actor, false)?, args.request_id)
        .await
        .map_err(|_| ApiError::BadRequest("Operation unavailable to this principal".into()))?;
    if args.project_id.is_some_and(|id| id != receipt.project_id) {
        return Err(ApiError::BadRequest("Operation not in Project".into()));
    }
    Ok(Json(ApiResponse::success(receipt_value(receipt, |_| {
        String::new()
    }))))
}
async fn prepare(
    pool: &SqlitePool,
    name: &str,
    project: Uuid,
    a: IssueArgs,
) -> Result<Mutation, ApiError> {
    if a.parent_issue_id.is_some() && a.clear_parent == Some(true) {
        return Err(ApiError::BadRequest(
            "Specify a parent or clear_parent, not both".into(),
        ));
    }
    let priority = a
        .priority
        .map(|p| {
            serde_json::from_value::<api_types::IssuePriority>(json!(p.trim().to_ascii_lowercase()))
        })
        .transpose()
        .map_err(|_| ApiError::BadRequest("Invalid priority".into()))?;
    // Preserve the legacy prompt-tag expansion, but only after receipt admission.
    let description = if let Some(text) = a.description {
        let regex = regex::Regex::new(r"@([^\s@]+)").expect("static regex");
        let tags = db::models::tag::Tag::find_all(pool)
            .await
            .unwrap_or_default();
        Some(
            regex
                .replace_all(&text, |caps: &regex::Captures| {
                    tags.iter()
                        .find(|t| t.tag_name == caps[1])
                        .map(|t| t.content.clone())
                        .unwrap_or_else(|| caps[0].to_owned())
                })
                .into_owned(),
        )
    } else {
        None
    };
    if name == "create_issue" {
        let status = a.status_id.ok_or_else(|| {
            ApiError::BadRequest("status_id is required to create an Issue".into())
        })?;
        let valid: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM local_project_statuses WHERE id=? AND project_id=?)",
        )
        .bind(status)
        .bind(project)
        .fetch_one(pool)
        .await?;
        if !valid {
            return Err(ApiError::BadRequest(
                "status_id does not identify a column in this Project".into(),
            ));
        }
        let request = api_types::CreateIssueRequest {
            id: None,
            project_id: project,
            status_id: status,
            title: a
                .title
                .ok_or_else(|| ApiError::BadRequest("Title required".into()))?,
            description,
            acceptance_criteria: a.acceptance_criteria,
            priority,
            start_date: None,
            target_date: None,
            completed_at: None,
            sort_order: None,
            parent_issue_id: a.parent_issue_id,
            parent_issue_sort_order: None,
            extension_metadata: json!({}),
        };
        return Ok(Mutation::Create {
            request,
            tag_ids: vec![],
        });
    }
    let issue_id = a
        .issue_id
        .ok_or_else(|| ApiError::BadRequest("Issue required".into()))?;
    if name == "delete_issue" {
        return Ok(Mutation::Delete {
            issue_id,
            project_id: project,
            missing_is_success: true,
        });
    }
    let belongs: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM local_issues WHERE id=? AND project_id=?)")
            .bind(issue_id)
            .bind(project)
            .fetch_one(pool)
            .await?;
    if !belongs {
        return Err(ApiError::BadRequest("Issue not found".into()));
    }
    let mut changes = json!({});
    if let Some(title) = a.title {
        changes["title"] = json!(title);
    }
    if let Some(description) = description {
        changes["description"] = json!(description);
    }
    if let Some(criteria) = a.acceptance_criteria {
        changes["acceptance_criteria"] = json!(criteria);
    }
    if let Some(result) = a.acceptance_result {
        changes["acceptance_result"] = json!(result);
        changes["expected_version_id"] = json!(a.expected_version_id);
        if let Some(expected) = a.expected_acceptance_result_updated_at {
            changes["expected_acceptance_result_updated_at"] = json!(expected);
        }
    }
    if let Some(priority) = priority {
        changes["priority"] = json!(priority);
    }
    if let Some(parent) = a.parent_issue_id {
        changes["parent_issue_id"] = json!(parent);
    }
    if a.clear_parent == Some(true) {
        changes["parent_issue_id"] = Value::Null;
    }
    if let Some(status) = a.status {
        let id: Option<Uuid> = sqlx::query_scalar("SELECT id FROM local_project_statuses WHERE project_id=? AND (lower(name)=lower(?) OR id=?) LIMIT 1").bind(project).bind(&status).bind(status.parse::<Uuid>().ok()).fetch_optional(pool).await?;
        changes["status_id"] =
            json!(id.ok_or_else(|| ApiError::BadRequest("Status not found".into()))?);
    }
    Ok(Mutation::Update {
        issue_id,
        changes: serde_json::from_value(changes)
            .map_err(|_| ApiError::BadRequest("Invalid changes".into()))?,
        expected_revision: a.expected_revision,
    })
}
async fn issue(
    State(d): State<DeploymentImpl>,
    Extension(actor): Extension<server_access::Principal>,
    Path(name): Path<String>,
    Json(input): Json<Value>,
) -> Result<Json<ApiResponse<Value>>, ApiError> {
    if name == "get_issue" {
        owner(&actor, false)?;
        let args: McpGetIssueArgs<Option<Uuid>> = parse_issue_read_args(input)?;
        let result = async {
            let mut tx = d.db().pool.begin().await?;
            let legacy = args.simple_id.is_none() && args.text.is_legacy();
            let mut value = super::read::read_issue(
                &mut tx,
                args.project_id,
                args.issue_id,
                args.simple_id,
                &args.text,
            )
            .await?;
            if legacy {
                let id = serde_json::from_value(value["id"].clone())?;
                let issue = crate::routes::local_remote::get_local_issue_on(&mut *tx, id).await?;
                let output = value.as_object_mut().expect("Issue read projection");
                for key in [
                    "description_page",
                    "offset",
                    "total_characters",
                    "next_offset",
                    "has_more",
                ] {
                    output.remove(key);
                }
                value["issue"] = json!(issue);
            }
            tx.commit().await?;
            Ok(value)
        }
        .await;
        return Ok(Json(ApiResponse::success(issue_read_value(result))));
    }
    if matches!(name.as_str(), "list_issues" | "search_issues") {
        owner(&actor, false)?;
        let parsed = if name == "list_issues" {
            let args: McpIssueListArgs = parse_issue_read_args(input)?;
            Ok((args.project_id, args.page, args.filters, Query::List))
        } else {
            Query::from_args(parse_issue_read_args(input)?)
        };
        let result = match parsed {
            Ok((project, page, filters, query)) => {
                let base_url = std::env::var("LVK_PUBLIC_URL").unwrap_or_default();
                issue_search::read(
                    &d.db().pool,
                    project,
                    page,
                    filters,
                    query,
                    Projection::Stdio(&base_url),
                )
                .await
            }
            Err(error) => Err(error),
        };
        let reply = match result {
            Ok(page) => StdioIssueReadReply::Page(page),
            Err(error) => StdioIssueReadReply::Failure(error.code()),
        };
        return Ok(Json(ApiResponse::success(json!(reply))));
    }
    if super::issue_versions::tools()
        .iter()
        .any(|tool| tool.name == name)
    {
        let read = super::issue_versions::is_read(&name);
        let principal = owner(&actor, !read)?;
        let result = super::issue_versions::execute(store(&d), principal, &name, input).await;
        if read {
            return Ok(Json(ApiResponse::success(issue_read_value(result))));
        }
        return result
            .map(|value| Json(ApiResponse::success(value)))
            .map_err(|_| {
                ApiError::Conflict("Inspect original operation and state before any retry".into())
            });
    }
    let principal = owner(&actor, true)?;
    if !matches!(
        name.as_str(),
        "create_issue" | "update_issue" | "delete_issue"
    ) {
        return Err(ApiError::BadRequest("Unknown mutation".into()));
    }
    issue_write(store(&d), principal, name, input)
        .await
        .map(|value| Json(ApiResponse::success(value)))
}

fn issue_read_value(result: anyhow::Result<Value>) -> Value {
    match result {
        Ok(value) => value,
        Err(error) => json!({"error":errors::diagnostic(&error, false).value()}),
    }
}

fn parse_issue_read_args<T: serde::de::DeserializeOwned>(input: Value) -> Result<T, ApiError> {
    serde_json::from_value(input)
        .map_err(|_| ApiError::BadRequest("Invalid Issue discovery parameters".into()))
}

async fn issue_write(
    store: Operations,
    principal: String,
    name: String,
    input: Value,
) -> Result<Value, ApiError> {
    if name == "create_issue" && input.get("acceptance_result").is_some() {
        return Err(ApiError::BadRequest(
            "Acceptance result can only be added to an existing Issue".into(),
        ));
    }
    let a: IssueArgs = serde_json::from_value(input.clone())
        .map_err(|_| ApiError::BadRequest("Invalid Issue parameters".into()))?;
    if let Some(revision) = &a.expected_revision {
        super::issue_mutations::parse_revision(revision)
            .map_err(|_| ApiError::BadRequest("Invalid revision".into()))?;
    }
    if name == "delete_issue"
        && a.request_id.is_none()
        && a.project_id.is_none()
        && let Some(id) = a.issue_id
    {
        let exists: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM local_issues WHERE id=?)")
                .bind(id)
                .fetch_one(&store.pool)
                .await?;
        if !exists {
            return Ok(
                json!({"status":"succeeded","result":{"deleted_issue_id":id},"guarantees":{"request_deduplication":false,"observed_revision_check":false}}),
            );
        }
    }
    // Resolve a replay's Project from its owned receipt, even after deletion.
    let saved_project: Option<Uuid> = if let Some(id) = a.request_id {
        sqlx::query_scalar(
            "SELECT project_id FROM remote_mcp_operations WHERE principal=? AND request_id=?",
        )
        .bind(&principal)
        .bind(id)
        .fetch_optional(&store.pool)
        .await?
    } else {
        None
    };
    let project = match (saved_project, a.project_id, a.issue_id) {
        (Some(p), Some(explicit), _) if p != explicit => {
            return Err(ApiError::Conflict("Operation Project mismatch".into()));
        }
        (Some(p), _, _) | (None, Some(p), _) => p,
        (None, None, Some(id)) => {
            sqlx::query_scalar("SELECT project_id FROM local_issues WHERE id=?")
                .bind(id)
                .fetch_one(&store.pool)
                .await?
        }
        _ => return Err(ApiError::BadRequest("Project required".into())),
    };
    let guarantees = json!({"request_deduplication":a.request_id.is_some(),"observed_revision_check":a.expected_revision.is_some(),"receipt_owner":"shared_internal_principal_not_run_isolation"});
    let pool = store.pool.clone();
    let request_id = a.request_id;
    let action = name.clone();
    let targets = json!({"project_id":project,"issue_id":a.issue_id});
    let execute = move |id| async move {
        let mutation = match prepare(&pool, &action, project, a).await {
            Ok(value) => value,
            Err(error) => {
                return super::issue_mutations::domain_failure(
                    crate::routes::local_remote::IssueMutationError::Failed(error),
                );
            }
        };
        mutation.apply(&pool, id).await
    };
    let mut value = if let Some(request) = request_id {
        let receipt = store
            .submit_and_wait(principal, request, project, name, input, targets, execute)
            .await
            .map_err(|_| {
                ApiError::Conflict("Inspect original operation and state before any retry".into())
            })?;
        receipt_value(receipt, |_| String::new())
    } else {
        let (status, result) = execute(Uuid::new_v4()).await;
        json!({"status":status,"result":result})
    };
    value["guarantees"] = guarantees;
    Ok(value)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkspaceStart {
    goal_objective: Option<String>,
    issue_id: Option<Uuid>,
    request_id: Option<Uuid>,
    project_id: Option<Uuid>,
    expected_revision: Option<String>,
    request: db::models::requests::CreateAndStartWorkspaceRequest,
}
async fn start_workspace(
    State(d): State<DeploymentImpl>,
    Extension(actor): Extension<server_access::Principal>,
    Json(input): Json<Value>,
) -> Result<Json<ApiResponse<Value>>, ApiError> {
    use super::launch::LaunchActions;
    let principal = owner(&actor, true)?;
    let mut args: WorkspaceStart = serde_json::from_value(input.clone())
        .map_err(|_| ApiError::BadRequest("Invalid Workspace start".into()))?;
    if let Some(id) = args.request_id
        && let Some(receipt) = store(&d)
            .replay(&principal, id, "start_workspace", &input)
            .await
            .map_err(|_| ApiError::Conflict("Inspect original operation before retrying".into()))?
    {
        let mut value = receipt_value(receipt, |_| String::new());
        value["guarantees"] = json!({"request_deduplication":true});
        value["workspace_id"] = value["result"]["workspace_id"].clone();
        value["guarantees"]["observed_revision_check"] = json!(args.expected_revision.is_some());
        return Ok(Json(ApiResponse::success(value)));
    }

    if let Some(issue_id) = args.issue_id {
        let issue = crate::routes::local_remote::get_local_issue(&d.db().pool, issue_id).await?;
        args.request.linked_issue = Some(db::models::requests::LinkedIssueInfo {
            remote_project_id: issue.project_id,
            issue_id,
        });
    }

    // Preserve the same-engine profile defaults, applying only explicit inputs.
    let defaults: executors::profile::ExecutorConfig =
        d.config().read().await.executor_profile.clone().into();
    let requested = args.request.executor_config;
    let explicit_settings = requested.model_id.is_some() || requested.reasoning_id.is_some();
    let invalid_mode = requested
        .execution_mode
        .is_some_and(|mode| !mode.supported_by(requested.executor));
    let mut config = if requested.executor == defaults.executor {
        defaults
    } else {
        executors::profile::ExecutorConfig::new(requested.executor)
    };
    if requested.variant.is_some() {
        config.variant = requested.variant;
    }
    if requested.model_id.is_some() {
        config.model_id = requested.model_id;
    }
    if requested.reasoning_id.is_some() {
        config.reasoning_id = requested.reasoning_id;
    }
    if let Some(mode) = requested.execution_mode {
        config.execution_mode = Some(mode);
        if mode != executors::profile::ExecutionMode::Goal {
            config.goal_token_budget = None;
            config.goal_max_concurrent_agents = None;
        }
    }
    args.request.executor_config = config;

    let project = args
        .request
        .linked_issue
        .as_ref()
        .map(|i| i.remote_project_id)
        .or(args.project_id);
    if args.request_id.is_some() && project.is_none() {
        return Err(ApiError::BadRequest(
            "request_id requires a Project context or linked Issue".into(),
        ));
    }
    let guarantees = json!({"request_deduplication":args.request_id.is_some(),"observed_revision_check":args.expected_revision.is_some()});
    let request_id = args.request_id;
    let execution = super::launch::ExistingLaunch(d.clone());
    let store = store(&d);
    let execute = move |id| async move {
        use crate::routes::issue_goal;
        let issue = if let Some(link) = &args.request.linked_issue {
            let issue = match issue_goal::IssueLaunchSpec::read(&d.db().pool, link.issue_id).await {
                Ok(issue) if issue.project_id == link.remote_project_id => issue,
                _ => return ("failed", json!({"code":"issue_not_found"})),
            };
            if args.expected_revision.as_ref().is_some_and(|expected| {
                super::issue_mutations::parse_revision(expected).ok()
                    != super::issue_mutations::parse_revision(&issue.revision).ok()
            }) {
                return ("failed", json!({"code":"revision_conflict"}));
            }
            Some(issue)
        } else {
            if args.expected_revision.is_some() || args.goal_objective.is_some() {
                return (
                    "failed",
                    json!({"code":"linked_issue_required","message":"A linked Issue is required for goal_objective or expected_revision"}),
                );
            }
            None
        };
        if invalid_mode {
            return (
                "failed",
                json!({"code":"configuration_rejected", "message":"Unsupported execution_mode for this engine. Claude Code supports CODE and REVIEW."}),
            );
        }
        let mut request = args.request;
        let supplied = args.goal_objective.as_deref();
        let reject = super::launch::goal_validation_failure;
        if let Err(error) = issue_goal::check_explicit_mode(&request.executor_config, supplied) {
            return reject(error);
        }
        if supplied.is_some() && !request.prompt.trim().is_empty() {
            return reject(ApiError::BadRequest(
                "Specify goal_objective or prompt, not both".into(),
            ));
        }
        let prepared = match (&issue, supplied) {
            (Some(issue), Some(supplied)) => issue
                .objective(&request.executor_config, Some(supplied), Some(id))
                .map(Some),
            (Some(issue), None) => issue.workspace_objective(
                &request.executor_config,
                // Preserve the legacy stdio prompt fallback. The explicit
                // goal_objective above always retains the supplied text.
                if request.prompt.trim() == issue.saved_prompt() {
                    ""
                } else {
                    &request.prompt
                },
                Some(id),
            ),
            (None, _) => Ok(None),
        };
        match prepared {
            Ok(Some(prompt)) => request.prompt = prompt,
            Err(error) => return reject(error),
            Ok(None) => {
                if let Some(issue) = &issue {
                    if request.prompt.trim().is_empty() {
                        request.prompt = issue.saved_prompt();
                    }
                    if !issue_goal::is_goal(&request.executor_config) {
                        request.prompt = issue.regular_workspace_prompt(request.prompt);
                    }
                }
                if request.prompt.trim().is_empty() {
                    return reject(ApiError::BadRequest(
                        "Prompt or non-empty linked Issue required".into(),
                    ));
                }
                if let Err(error) =
                    issue_goal::preflight(&request.executor_config, request.prompt.trim())
                {
                    return reject(error);
                }
            }
        }
        match execution
            .start_validated(request, id, explicit_settings)
            .await
        {
            Ok(value) => ("succeeded", value),
            Err(error) if super::errors::is_todo_run_rejection(&error) => {
                super::errors::todo_run_rejection()
            }
            Err(ApiError::InitialConfigurationRejected(message)) => (
                "failed",
                json!({"code":"configuration_rejected", "message":message, "workspace_id":id, "execution_accepted":false}),
            ),
            Err(_) => (
                "uncertain",
                json!({"workspace_id":id,"execution_accepted":null}),
            ),
        }
    };
    let mut value = if let Some(id) = request_id {
        let receipt = store
            .submit_and_wait(
                principal,
                id,
                project.unwrap(),
                "start_workspace".into(),
                input,
                json!({"project_id":project}),
                execute,
            )
            .await
            .map_err(|_| ApiError::Conflict("Inspect original operation before retrying".into()))?;
        receipt_value(receipt, |_| String::new())
    } else {
        let (status, result) = execute(Uuid::new_v4()).await;
        json!({"status":status,"result":result})
    };
    if value["status"] == "succeeded" {
        value["workspace_id"] = value["result"]["workspace_id"].clone();
    }
    value["guarantees"] = guarantees;
    Ok(Json(ApiResponse::success(value)))
}
#[derive(Deserialize)]
struct SessionCreate {
    project_id: Option<Uuid>,
    request_id: Option<Uuid>,
    workspace_id: Uuid,
    executor: Option<String>,
    name: Option<String>,
}
async fn create_session(
    State(d): State<DeploymentImpl>,
    Extension(actor): Extension<server_access::Principal>,
    Json(input): Json<Value>,
) -> Result<Json<ApiResponse<Value>>, ApiError> {
    let principal = owner(&actor, true)?;
    let args: SessionCreate = serde_json::from_value(input.clone())
        .map_err(|_| ApiError::BadRequest("Invalid Session input".into()))?;
    if let Some(id) = args.request_id
        && let Some(receipt) = store(&d)
            .replay(&principal, id, "create_session", &input)
            .await
            .map_err(|_| ApiError::Conflict("Inspect original operation before retrying".into()))?
    {
        let mut value = receipt_value(receipt, |_| String::new());
        value["guarantees"] = json!({"request_deduplication":true});
        value["session"] = value["result"]["session"].clone();
        return Ok(Json(ApiResponse::success(value)));
    }

    let project = project_for_workspace(&d.db().pool, args.workspace_id, args.project_id).await?;
    if args.request_id.is_some() && project.is_none() {
        return Err(ApiError::BadRequest(
            "request_id requires Project context or linked Workspace".into(),
        ));
    }
    let request_id = args.request_id;
    let store = store(&d);
    let execute = move |_| async move {
        let result = crate::routes::sessions::create_session(
            State(d),
            Json(crate::routes::sessions::CreateSessionRequest {
                workspace_id: args.workspace_id,
                executor: args.executor,
                name: args.name,
            }),
        )
        .await;
        match result {
            Ok(value) => ("succeeded", json!({"session":value.0.into_data()})),
            Err(_) => ("uncertain", json!({"workspace_id":args.workspace_id})),
        }
    };
    let mut value = if let Some(id) = request_id {
        receipt_value(
            store
                .submit_and_wait(
                    principal,
                    id,
                    project.unwrap(),
                    "create_session".into(),
                    input,
                    json!({"workspace_id":args.workspace_id}),
                    execute,
                )
                .await
                .map_err(|_| {
                    ApiError::Conflict("Inspect original operation before retrying".into())
                })?,
            |_| String::new(),
        )
    } else {
        let (status, result) = execute(Uuid::new_v4()).await;
        json!({"status":status,"result":result})
    };
    value["guarantees"] = json!({"request_deduplication":request_id.is_some()});
    if value["status"] == "succeeded" {
        value["session"] = value["result"]["session"].clone();
    }
    Ok(Json(ApiResponse::success(value)))
}
async fn project_for_workspace(
    pool: &SqlitePool,
    workspace: Uuid,
    explicit: Option<Uuid>,
) -> Result<Option<Uuid>, ApiError> {
    let linked:Option<Uuid>=sqlx::query_scalar("SELECT l.project_id FROM local_workspace_links l JOIN local_issues i ON i.id=l.issue_id AND i.project_id=l.project_id WHERE l.workspace_id=?").bind(workspace).fetch_optional(pool).await?;
    if let (Some(a), Some(b)) = (explicit, linked)
        && a != b
    {
        return Err(ApiError::BadRequest("Workspace Project mismatch".into()));
    }
    Ok(linked.or(explicit))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Continue {
    project_id: Option<Uuid>,
    request_id: Option<Uuid>,
    agent_run_id: Option<Uuid>,
    session_id: Uuid,
    prompt: String,
    #[serde(default)]
    overrides: executors::profile::NextRunOverrides,
    model_id: Option<String>,
    reasoning_id: Option<String>,
    execution_mode: Option<executors::profile::ExecutionMode>,
}
async fn continue_session(
    State(d): State<DeploymentImpl>,
    Extension(actor): Extension<server_access::Principal>,
    Json(input): Json<Value>,
) -> Result<Json<ApiResponse<Value>>, ApiError> {
    use super::runtime_write::RuntimeActions;
    let principal = owner(&actor, true)?;
    let args: Continue = serde_json::from_value(input.clone())
        .map_err(|_| ApiError::BadRequest("Invalid continuation".into()))?;

    if let Some(id) = args.request_id
        && let Some(receipt) = store(&d)
            .replay(&principal, id, "continue_execution", &input)
            .await
            .map_err(|_| ApiError::Conflict("Inspect original operation before retrying".into()))?
    {
        let mut value = receipt_value(receipt, |_| String::new());
        value["guarantees"] = json!({"request_deduplication":true});
        value["agent_run_id"] = value["result"]["agent_run_id"].clone();
        value["session_id"] = json!(args.session_id);
        value["guarantees"]["caller_selected_run"] = json!(args.agent_run_id.is_some());
        value["guarantees"]["latest_run_check"] = json!(true);
        return Ok(Json(ApiResponse::success(value)));
    }

    if args.prompt.trim().is_empty() {
        return Err(ApiError::BadRequest("Prompt required".into()));
    }
    let session = db::models::session::Session::find_by_id(&d.db().pool, args.session_id)
        .await?
        .ok_or_else(|| ApiError::BadRequest("Session missing".into()))?;
    let project =
        project_for_workspace(&d.db().pool, session.workspace_id, args.project_id).await?;
    if args.request_id.is_some() && project.is_none() {
        return Err(ApiError::BadRequest(
            "request_id requires Project context or linked Workspace".into(),
        ));
    }
    let request_id = args.request_id;
    let explicit_run = args.agent_run_id.is_some();
    let store = store(&d);
    let execute = move |operation| async move {
        let latest:Option<Uuid>=match sqlx::query_scalar("SELECT id FROM agent_runs WHERE session_id=? ORDER BY created_at DESC,rowid DESC LIMIT 1").bind(session.id).fetch_optional(&d.db().pool).await{Ok(v)=>v,Err(_)=>return ("failed",json!({"code":"run_unavailable"}))};
        let runtime = super::runtime_write::ExistingRuntime(d.clone());
        if let Some(run) = args.agent_run_id.or(latest) {
            if args.model_id.is_some()
                || args.reasoning_id.is_some()
                || args.execution_mode.is_some()
            {
                return (
                    "failed",
                    json!({"code":"initial_settings_require_new_session","message":"model_id, reasoning_id and execution_mode apply only to the first Run"}),
                );
            }
            let target = super::runtime_write::Target {
                project_id: project.unwrap_or(Uuid::nil()),
                workspace_id: session.workspace_id,
                session_id: session.id,
                agent_run_id: run,
            };
            if super::runtime_write::validate_run(&d.db().pool, &target, true)
                .await
                .is_err()
            {
                return (
                    "failed",
                    json!({"code":"run_conflict","message":"Continue requires the latest finished Run; use steer for running execution"}),
                );
            }
            let kind = match runtime
                .prepare_change(
                    &target,
                    super::runtime_write::Change::Continue(args.overrides),
                )
                .await
            {
                Ok(v) => v,
                Err(_) => return ("failed", json!({"code":"configuration_rejected"})),
            };
            match runtime.change(target, operation, args.prompt, kind).await {
                Ok(value) => ("succeeded", value),
                Err(error) if super::errors::is_todo_run_rejection(&error) => {
                    super::errors::todo_run_rejection()
                }
                Err(_) => ("uncertain", json!({"code":"delivery_unconfirmed"})),
            }
        } else {
            // The initial read above races other admissions. Serialize with UI
            // and MCP follow-ups, then recheck while holding the lock through
            // validation and Run creation.
            let _queue_lock = d.queued_message_service().lock_session(session.id).await;
            if d.queued_message_service().has_queued(session.id) {
                return (
                    "failed",
                    json!({"code":"queue_conflict","message":"Resume or clear the follow-up queue first"}),
                );
            }
            let latest: Result<Option<Uuid>, _> = sqlx::query_scalar("SELECT id FROM agent_runs WHERE session_id=? ORDER BY created_at DESC,rowid DESC LIMIT 1")
                .bind(session.id).fetch_optional(&d.db().pool).await;
            match latest {
                Ok(None) => {}
                Ok(Some(_)) => {
                    return (
                        "failed",
                        json!({"code":"run_conflict","message":"Session already has a Run; inspect it before continuing"}),
                    );
                }
                Err(_) => return ("failed", json!({"code":"run_unavailable"})),
            }
            if !args.overrides.is_empty() {
                return (
                    "failed",
                    json!({"code":"initial_session_requires_saved_configuration"}),
                );
            }
            let mut config = match crate::routes::sessions::executor_config::read_executor_config(
                &d.db().pool,
                session.id,
            )
            .await
            {
                Ok(Some(c)) => c,
                Err(_) => return ("failed", json!({"code":"saved_configuration_unavailable"})),
                Ok(None) => {
                    let default: executors::profile::ExecutorConfig =
                        d.config().read().await.executor_profile.clone().into();
                    match session.executor.as_deref() {
                        Some("CLAUDE_CODE")
                            if default.executor
                                != executors::executors::BaseCodingAgent::ClaudeCode =>
                        {
                            executors::profile::ExecutorConfig::new(
                                executors::executors::BaseCodingAgent::ClaudeCode,
                            )
                        }
                        Some("CODEX")
                            if default.executor != executors::executors::BaseCodingAgent::Codex =>
                        {
                            executors::profile::ExecutorConfig::new(
                                executors::executors::BaseCodingAgent::Codex,
                            )
                        }
                        _ => default,
                    }
                }
            };
            let explicit_settings = args.model_id.is_some() || args.reasoning_id.is_some();
            if args
                .execution_mode
                .is_some_and(|mode| !mode.supported_by(config.executor))
            {
                return (
                    "failed",
                    json!({"code":"configuration_rejected","message":"Unsupported execution_mode for this engine. Claude Code supports CODE and REVIEW."}),
                );
            }
            if let Some(model) = args.model_id {
                config.model_id = Some(model);
            }
            if let Some(reasoning) = args.reasoning_id {
                config.reasoning_id = Some(reasoning);
            }
            if let Some(mode) = args.execution_mode {
                config.execution_mode = Some(mode);
                if mode != executors::profile::ExecutionMode::Goal {
                    config.goal_token_budget = None;
                    config.goal_max_concurrent_agents = None;
                }
            }
            if let Err(error) = crate::routes::issue_goal::preflight(&config, &args.prompt) {
                return super::launch::goal_validation_failure(error);
            }
            let workspace = match db::models::workspace::Workspace::find_by_id(
                &d.db().pool,
                session.workspace_id,
            )
            .await
            {
                Ok(Some(workspace)) => workspace,
                _ => return ("failed", json!({"code":"workspace_unavailable"})),
            };
            let path = match d.container().ensure_container_exists(&workspace).await {
                Ok(path) => path,
                Err(_) => return ("failed", json!({"code":"workspace_unavailable"})),
            };
            if explicit_settings
                && let Err(error) =
                    crate::routes::sessions::executor_config::validate_initial_config(
                        &config,
                        std::path::Path::new(&path),
                    )
                    .await
            {
                return (
                    "failed",
                    json!({"code":"configuration_rejected","message":error.to_string()}),
                );
            }
            match crate::routes::sessions::start_coding_agent_execution_for_session(
                &d,
                session,
                args.prompt,
                None,
                config,
                None,
                None,
            )
            .await
            {
                Ok(run) => (
                    "succeeded",
                    json!({"agent_run_id":run.agent_run_id,"execution_accepted":true,"implementation_complete":false}),
                ),
                Err(error) if super::errors::is_todo_run_rejection(&error) => {
                    super::errors::todo_run_rejection()
                }
                Err(_) => ("uncertain", json!({"code":"initial_execution_unconfirmed"})),
            }
        }
    };
    let mut value = if let Some(id) = request_id {
        receipt_value(
            store
                .submit_and_wait(
                    principal,
                    id,
                    project.unwrap(),
                    "continue_execution".into(),
                    input,
                    json!({"session_id":args.session_id}),
                    execute,
                )
                .await
                .map_err(|_| {
                    ApiError::Conflict("Inspect original operation before retrying".into())
                })?,
            |_| String::new(),
        )
    } else {
        let (status, result) = execute(Uuid::new_v4()).await;
        json!({"status":status,"result":result})
    };
    value["guarantees"] = json!({"request_deduplication":request_id.is_some(),"caller_selected_run":explicit_run,"latest_run_check":true});
    if value["status"] == "succeeded" {
        value["agent_run_id"] = value["result"]["agent_run_id"].clone();
        value["session_id"] = json!(args.session_id);
    }
    Ok(Json(ApiResponse::success(value)))
}

async fn workflow(
    State(d): State<DeploymentImpl>,
    Json(value): Json<Value>,
) -> Result<Json<ApiResponse<Value>>, ApiError> {
    let actor = server_access::ACTOR
        .try_with(Clone::clone)
        .map_err(|_| ApiError::Forbidden("Authenticated actor required".into()))?;
    let args: super::workflow::WorkflowArgs =
        serde_json::from_value(value).map_err(|e| ApiError::BadRequest(e.to_string()))?;
    // Apply the same project/Issue/Workspace authorization as the remote adapter.
    let ids = sqlx::query_scalar::<_, Uuid>("SELECT id FROM projects")
        .fetch_all(&d.db().pool)
        .await?
        .into_iter()
        .collect();
    let principal = super::auth::Principal {
        subject: actor.subject.clone(),
        scopes: actor.scopes.clone(),
    };
    let remote = super::Remote {
        pool: d.db().pool.clone(),
        runtime: None,
        launch: Some(std::sync::Arc::new(super::launch::ExistingLaunch(d))),
        environment: None,
        process_instance: Uuid::new_v4(),
        config: std::sync::Arc::new(super::config::Config {
            public_base_url: String::new(),
            issuer: actor.issuer,
            #[cfg(test)]
            introspection_endpoint: String::new(),
            #[cfg(test)]
            introspection_client_id: String::new(),
            #[cfg(test)]
            introspection_secret_env: String::new(),
            #[cfg(test)]
            owner_subject: actor.subject,
            project_ids: ids,
        }),
    };
    let result = super::workflow::call(
        &remote,
        &principal,
        serde_json::to_value(args).map_err(|e| ApiError::BadRequest(e.to_string()))?,
    )
    .await
    .map_err(|e| ApiError::BadRequest(e.to_string()))?;
    Ok(Json(ApiResponse::success(result)))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn create_issue_requires_an_explicit_status_in_the_project() {
        let (remote, _, _, target, existing) = super::super::runtime_write_tests::fixture().await;
        let mut input = json!({"project_id":target.project_id,"title":"Create fixture"});
        for status in [None, Some(Uuid::new_v4())] {
            if let Some(status) = status {
                input["status_id"] = json!(status);
            }
            let response = issue_write(
                remote.operations(),
                "internal-owner".into(),
                "create_issue".into(),
                input.clone(),
            )
            .await
            .unwrap();
            assert_eq!(response["status"], "failed");
            assert_eq!(response["result"]["code"], "invalid_status_id");
            assert!(response["result"].to_string().contains("status_id"));
        }
        let existing = crate::routes::local_remote::get_local_issue(&remote.pool, existing)
            .await
            .unwrap();
        let preferences = json!({"data":{"kanban_project_view_preferences":{
            target.project_id.to_string():{"team":{"filters":{"sortField":"sort_order","sortDirection":"desc"}}}
        }}});
        sqlx::query("INSERT INTO scratch(id,scratch_type,payload) VALUES(?,'UI_PREFERENCES',?)")
            .bind(Uuid::from_u128(1))
            .bind(preferences.to_string())
            .execute(&remote.pool)
            .await
            .unwrap();
        input["status_id"] = json!(existing.status_id);
        let mut with_result = input.clone();
        with_result["acceptance_result"] = Value::Null;
        assert!(
            issue_write(
                remote.operations(),
                "internal-owner".into(),
                "create_issue".into(),
                with_result
            )
            .await
            .is_err()
        );
        let response = issue_write(
            remote.operations(),
            "internal-owner".into(),
            "create_issue".into(),
            input,
        )
        .await
        .unwrap();
        assert_eq!(response["status"], "succeeded", "{response}");
        let id: Uuid = serde_json::from_value(response["result"]["issue_id"].clone()).unwrap();
        let created = crate::routes::local_remote::get_local_issue(&remote.pool, id)
            .await
            .unwrap();
        assert!(created.description.is_none());
        assert_eq!(response["result"]["simple_id"], created.simple_id);
        assert_eq!(created.sort_order, existing.sort_order + 1.0);
    }

    #[tokio::test]
    async fn optional_guarantees_replay_conflict_and_deleted_target_receipt() {
        let (remote, _, _, target, issue) = super::super::runtime_write_tests::fixture().await;
        let store = remote.operations();
        let principal = "internal-owner".to_string();
        let revision = |pool: SqlitePool| async move {
            sqlx::query_scalar::<_, String>("SELECT updated_at FROM local_issues WHERE id=?")
                .bind(issue)
                .fetch_one(&pool)
                .await
                .unwrap()
        };
        for (dedup, cas) in [(false, false), (true, false), (false, true), (true, true)] {
            let mut input = json!({"issue_id":issue,"title":format!("changed-{dedup}-{cas}")});
            if dedup {
                input["request_id"] = json!(Uuid::new_v4());
            }
            if cas {
                input["expected_revision"] = json!(revision(store.pool.clone()).await);
            }
            let first = issue_write(
                store.clone(),
                principal.clone(),
                "update_issue".into(),
                input.clone(),
            )
            .await
            .unwrap();
            assert_eq!(first["status"], "succeeded", "{first}");
            assert_eq!(first["guarantees"]["request_deduplication"], dedup);
            assert_eq!(first["guarantees"]["observed_revision_check"], cas);
            if dedup {
                let second = issue_write(
                    store.clone(),
                    principal.clone(),
                    "update_issue".into(),
                    input.clone(),
                )
                .await
                .unwrap();
                assert_eq!(first["operation_id"], second["operation_id"]);
                input["title"] = json!("different");
                assert!(
                    issue_write(
                        store.clone(),
                        principal.clone(),
                        "update_issue".into(),
                        input
                    )
                    .await
                    .is_err()
                );
            }
        }
        let stale = issue_write(
            store.clone(),
            principal.clone(),
            "update_issue".into(),
            json!({"issue_id":issue,"title":"stale","expected_revision":"2000-01-01 00:00:00"}),
        )
        .await
        .unwrap();
        assert_eq!(stale["status"], "failed");
        assert_eq!(stale["result"]["error"]["category"], "conflict");
        let key = Uuid::new_v4();
        let status: Uuid = sqlx::query_scalar("SELECT status_id FROM local_issues WHERE id=?")
            .bind(issue)
            .fetch_one(&remote.pool)
            .await
            .unwrap();
        let create = json!({"project_id":target.project_id,"status_id":status,"request_id":key,"title":"deduplicated"});
        let (a, b) = tokio::join!(
            issue_write(
                store.clone(),
                principal.clone(),
                "create_issue".into(),
                create.clone()
            ),
            issue_write(
                store.clone(),
                principal.clone(),
                "create_issue".into(),
                create
            )
        );
        let a = a.unwrap();
        let b = b.unwrap();
        assert_eq!(a["operation_id"], b["operation_id"]);
        assert!(store.by_request("external-owner", key).await.is_err());
        let id = a["result"]["issue_id"].clone();
        let delete = json!({"issue_id":id,"request_id":Uuid::new_v4()});
        let first = issue_write(
            store.clone(),
            principal.clone(),
            "delete_issue".into(),
            delete.clone(),
        )
        .await
        .unwrap();
        let replay = issue_write(
            store.clone(),
            principal.clone(),
            "delete_issue".into(),
            delete,
        )
        .await
        .unwrap();
        assert_eq!(first["status"], "succeeded");
        assert_eq!(first["operation_id"], replay["operation_id"]);
        let missing = issue_write(
            store,
            principal,
            "delete_issue".into(),
            json!({"issue_id":id}),
        )
        .await
        .unwrap();
        assert_eq!(missing["status"], "succeeded");
    }
    #[tokio::test]
    async fn worker_id_mixing_is_rejected_without_claiming_caller_run_authentication() {
        let (remote, _, _, target, _) = super::super::runtime_write_tests::fixture().await;
        // This fixture normally stores an intentionally minimal envelope. The
        // real worker reader deserializes the complete persisted request.
        let envelope = json!({"schema_version":1,"payload_version":1,"request_id":Uuid::new_v4(),"idempotency_key":"worker-fixture","session_id":target.session_id,"agent_run_id":target.agent_run_id,"turn_id":Uuid::new_v4(),"correlation_id":Uuid::new_v4(),"intent":"initial","runtime_profile_id":"CODEX:default","provider_id":"codex","workspace":{"workspace_id":target.workspace_id,"mode":"shared_workspace","path":"/fixture"},"input":{"message_id":Uuid::new_v4(),"role":"user","content":"fixture"},"created_at":chrono::Utc::now()});
        sqlx::query("UPDATE agent_runs SET request_envelope=? WHERE id=?")
            .bind(envelope.to_string())
            .bind(target.agent_run_id)
            .execute(&remote.pool)
            .await
            .unwrap();
        let agent =
            db::models::agent_runtime::AgentRunRecord::find(&remote.pool, target.agent_run_id)
                .await
                .unwrap()
                .unwrap();
        let check = crate::routes::integrations::conversation::require_worker_ids;
        assert!(
            check(
                &remote.pool,
                agent.workspace_id,
                agent.id,
                Some(agent.session_id),
                agent.correlation_id
            )
            .await
            .is_ok()
        );
        assert!(
            check(
                &remote.pool,
                Uuid::new_v4(),
                agent.id,
                Some(agent.session_id),
                agent.correlation_id
            )
            .await
            .is_err()
        );
        assert!(
            check(
                &remote.pool,
                agent.workspace_id,
                agent.id,
                Some(Uuid::new_v4()),
                agent.correlation_id
            )
            .await
            .is_err()
        );
        assert!(
            check(
                &remote.pool,
                agent.workspace_id,
                agent.id,
                Some(agent.session_id),
                Uuid::new_v4()
            )
            .await
            .is_err()
        );
        // A consistent tuple passes this guard; no caller-Run credential is checked.
        // This test does not claim rejection of a different caller using that tuple.
    }
    #[tokio::test]
    async fn priority_null_and_omission_preserve_medium_is_explicit_and_create_defaults() {
        let (remote, _, principal, target, issue) =
            super::super::runtime_write_tests::fixture().await;
        sqlx::query("UPDATE local_issues SET priority='high' WHERE id=?")
            .bind(issue)
            .execute(&remote.pool)
            .await
            .unwrap();
        for priority in [None, Some(Value::Null), Some(json!("medium"))] {
            let revision: String =
                sqlx::query_scalar("SELECT updated_at FROM local_issues WHERE id=?")
                    .bind(issue)
                    .fetch_one(&remote.pool)
                    .await
                    .unwrap();
            let mut input = json!({"project_id":target.project_id,"issue_id":issue,"request_id":Uuid::new_v4(),"expected_revision":revision,"title":"keep requirements"});
            if let Some(value) = &priority {
                input["priority"] = value.clone();
            }
            let result =
                super::super::issue_write::call(&remote, &principal, "update_issue", input)
                    .await
                    .unwrap();
            let request: Uuid = serde_json::from_value(result["request_id"].clone()).unwrap();
            let receipt = super::super::tests::settled_operation(
                &remote,
                &principal,
                target.project_id,
                request,
            )
            .await;
            assert_eq!(receipt["status"], "succeeded", "{receipt}");
            let current: String =
                sqlx::query_scalar("SELECT priority FROM local_issues WHERE id=?")
                    .bind(issue)
                    .fetch_one(&remote.pool)
                    .await
                    .unwrap();
            assert_eq!(
                current,
                if priority == Some(json!("medium")) {
                    "medium"
                } else {
                    "high"
                }
            );
        }
        sqlx::query("UPDATE local_issues SET priority='high' WHERE id=?")
            .bind(issue)
            .execute(&remote.pool)
            .await
            .unwrap();
        for priority in [None, Some(Value::Null), Some(json!("medium"))] {
            let mut input = json!({"issue_id":issue,"title":"stdio priority"});
            if let Some(value) = &priority {
                input["priority"] = value.clone();
            }
            let result = issue_write(
                remote.operations(),
                "internal-owner".into(),
                "update_issue".into(),
                input,
            )
            .await
            .unwrap();
            assert_eq!(result["status"], "succeeded");
            let current: String =
                sqlx::query_scalar("SELECT priority FROM local_issues WHERE id=?")
                    .bind(issue)
                    .fetch_one(&remote.pool)
                    .await
                    .unwrap();
            assert_eq!(
                current,
                if priority == Some(json!("medium")) {
                    "medium"
                } else {
                    "high"
                }
            );
        }
        let status: Uuid = sqlx::query_scalar("SELECT status_id FROM local_issues WHERE id=?")
            .bind(issue)
            .fetch_one(&remote.pool)
            .await
            .unwrap();
        let created = issue_write(
            remote.operations(),
            "internal-owner".into(),
            "create_issue".into(),
            json!({"project_id":target.project_id,"status_id":status,"title":"default priority"}),
        )
        .await
        .unwrap();
        let id: Uuid = serde_json::from_value(created["result"]["issue_id"].clone()).unwrap();
        let current: String = sqlx::query_scalar("SELECT priority FROM local_issues WHERE id=?")
            .bind(id)
            .fetch_one(&remote.pool)
            .await
            .unwrap();
        assert_eq!(current, "medium");
    }
}
