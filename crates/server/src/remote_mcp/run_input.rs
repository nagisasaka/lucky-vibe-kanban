//! Resolve the persisted Run/Session hierarchy at the MCP boundary. Domain
//! writes repeat their existing freshness and ownership checks at admission.
use rmcp::model::Tool;
use serde_json::{Value, json};
use utils::mcp_error::Category;
use uuid::Uuid;

use super::{Remote, errors};

fn run_key(name: &str) -> Option<&'static str> {
    match name {
        "continue_session" => Some("expected_run_id"),
        "get_run" | "steer_run" | "list_run_events" | "list_run_commands" | "get_question"
        | "answer_question" | "decide_approval" | "control_goal" | "cancel_run" => Some("run_id"),
        _ => None,
    }
}

pub(super) fn describe(tool: &mut Tool) {
    let name = tool.name.as_ref();
    if name == "get_token_usage" {
        let schema = std::sync::Arc::make_mut(&mut tool.input_schema);
        if let Some(required) = schema.get_mut("required").and_then(Value::as_array_mut) {
            required.retain(|k| k != "workspace_id");
        }
        return;
    }
    let command = name == "get_run_command";
    let Some(key) = run_key(name).or(command.then_some("command_id")) else {
        return;
    };
    let schema = std::sync::Arc::make_mut(&mut tool.input_schema);
    let properties = schema["properties"].as_object_mut().expect("object schema");
    let id = properties.remove("agent_run_id");
    if !command {
        properties.insert(
            key.into(),
            id.unwrap_or_else(|| json!({"type":"string","format":"uuid"})),
        );
    }
    for field in ["project_id", "issue_id", "workspace_id", "session_id"] {
        if field != "session_id" || name != "continue_session" {
            properties.remove(field);
        }
    }
    if let Some(required) = schema.get_mut("required").and_then(Value::as_array_mut) {
        required.retain(|f| {
            !matches!(
                f.as_str(),
                Some("project_id" | "workspace_id" | "agent_run_id" | "issue_id")
            ) && (f != "session_id" || name == "continue_session")
        });
        if !command {
            required.push(json!(key));
        }
    }
}

pub(super) async fn resolve(remote: &Remote, name: &str, input: &mut Value) -> anyhow::Result<()> {
    let command = name == "get_run_command";
    let run_key = run_key(name);
    let workspace_op = matches!(
        name,
        "start_session" | "control_dev_server" | "list_models" | "get_token_usage"
    );
    if run_key.is_none() && !command && !workspace_op {
        return Ok(());
    }
    let invalid = || errors::rejection(Category::Validation);
    let missing = || errors::rejection(Category::NotFound);
    let args = input.as_object_mut().ok_or_else(invalid)?;
    if args.contains_key("agent_run_id") {
        return Err(invalid());
    }
    let id = |v: &Value| {
        v.as_str()
            .and_then(|s| s.parse::<Uuid>().ok())
            .ok_or_else(invalid)
    };
    if name == "get_token_usage" && !args.contains_key("workspace_id") {
        let run = id(args
            .get("run_ids")
            .and_then(|ids| ids.get(0))
            .ok_or_else(invalid)?)?;
        let workspace: Uuid = sqlx::query_scalar("SELECT workspace_id FROM agent_runs WHERE id=?")
            .bind(run)
            .fetch_optional(&remote.pool)
            .await?
            .ok_or_else(missing)?;
        args.insert("workspace_id".into(), json!(workspace));
    }
    let run = if command {
        let command = id(args.get("command_id").ok_or_else(invalid)?)?;
        Some(
            sqlx::query_scalar::<_, Uuid>(
                "SELECT agent_run_id FROM agent_run_commands WHERE command_id=?",
            )
            .bind(command)
            .fetch_optional(&remote.pool)
            .await?
            .ok_or_else(missing)?,
        )
    } else if let Some(key) = run_key {
        Some(id(&args.remove(key).ok_or_else(invalid)?)?)
    } else {
        None
    };
    let workspace = if let Some(run) = run {
        let (session,workspace):(Uuid,Uuid)=sqlx::query_as("SELECT r.session_id,r.workspace_id FROM agent_runs r JOIN sessions s ON s.id=r.session_id AND s.workspace_id=r.workspace_id WHERE r.id=?").bind(run).fetch_optional(&remote.pool).await?.ok_or_else(missing)?;
        if name == "continue_session" {
            anyhow::ensure!(args.get("session_id") == Some(&json!(session)), missing());
        } else if args.contains_key("session_id") {
            return Err(invalid());
        }
        if args.contains_key("workspace_id")
            || args.contains_key("project_id")
            || args.contains_key("issue_id")
        {
            return Err(invalid());
        }
        if !matches!(name, "get_run" | "list_run_commands" | "get_run_command") {
            args.insert("session_id".into(), json!(session));
        }
        args.insert("agent_run_id".into(), json!(run));
        args.insert("workspace_id".into(), json!(workspace));
        workspace
    } else if let Some(raw) = args.get("workspace_id") {
        id(raw)?
    } else {
        return Ok(());
    };
    let (project, _) = remote.workspace_membership(workspace).await?;
    if let Some(asserted) = args.get("project_id") {
        anyhow::ensure!(Some(id(asserted)?) == project, missing());
    }
    let value = if matches!(name, "get_run" | "start_session" | "list_models") {
        json!(project)
    } else {
        json!(project.unwrap_or_default())
    };
    args.insert("project_id".into(), value);
    Ok(())
}
