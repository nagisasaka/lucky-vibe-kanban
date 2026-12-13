use std::collections::HashMap;

use json_patch::Patch;
use serde::{Deserialize, Serialize};
use serde_json::{from_value, json};
use ts_rs::TS;
use workspace_utils::diff::Diff;

use crate::{
    executor_discovery::ExecutorDiscoveredOptions, executors::SlashCommandDescription,
    logs::NormalizedEntry,
};

#[derive(Deserialize, Serialize, Debug, Clone, PartialEq, Eq, TS)]
#[serde(rename_all = "lowercase")]
enum PatchOperation {
    Add,
    Remove,
}

#[allow(clippy::large_enum_variant)]
#[derive(Serialize, TS)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE", tag = "type", content = "content")]
pub enum PatchType {
    NormalizedEntry(NormalizedEntry),
    Stdout(String),
    Stderr(String),
    Diff(Diff),
}

#[derive(Serialize)]
struct PatchEntry {
    op: PatchOperation,
    path: String,
    value: PatchType,
}

pub fn escape_json_pointer_segment(s: &str) -> String {
    s.replace('~', "~0").replace('/', "~1")
}

/// Helper functions to create JSON patches for conversation entries
pub struct ConversationPatch;

impl ConversationPatch {
    /// Create an ADD patch for a new string at the given index
    pub fn add_stdout(entry_index: usize, entry: String) -> Patch {
        let patch_entry = PatchEntry {
            op: PatchOperation::Add,
            path: format!("/entries/{entry_index}"),
            value: PatchType::Stdout(entry),
        };

        from_value(json!([patch_entry])).unwrap()
    }

    /// Create an ADD patch for a new string at the given index
    pub fn add_stderr(entry_index: usize, entry: String) -> Patch {
        let patch_entry = PatchEntry {
            op: PatchOperation::Add,
            path: format!("/entries/{entry_index}"),
            value: PatchType::Stderr(entry),
        };

        from_value(json!([patch_entry])).unwrap()
    }

    /// Create a REMOVE patch for removing a diff.
    pub fn remove_diff(entry_index: String) -> Patch {
        from_value(json!([{
            "op": PatchOperation::Remove,
            "path": format!("/entries/{entry_index}"),
        }]))
        .unwrap()
    }

    /// Add a diff entry under a repo namespace: `/entries/<repo>/<file>`
    pub fn add_repo_diff(repo_key: &str, file_path: &str, diff: Diff) -> Patch {
        let patch_entry = PatchEntry {
            op: PatchOperation::Add,
            path: format!(
                "/entries/{}/{}",
                escape_json_pointer_segment(repo_key),
                escape_json_pointer_segment(file_path)
            ),
            value: PatchType::Diff(diff),
        };
        from_value(json!([patch_entry])).unwrap()
    }

    /// Remove a diff entry under a repo namespace: `/entries/<repo>/<file>`
    pub fn remove_repo_diff(repo_key: &str, file_path: &str) -> Patch {
        from_value(json!([{
            "op": PatchOperation::Remove,
            "path": format!(
                "/entries/{}/{}",
                escape_json_pointer_segment(repo_key),
                escape_json_pointer_segment(file_path)
            ),
        }]))
        .unwrap()
    }

    /// Atomically replace all diffs for a repo. Single op, no intermediate empty state.
    pub fn replace_repo_diffs(repo_key: &str, diffs: HashMap<String, Diff>) -> Patch {
        let entries: HashMap<String, PatchType> = diffs
            .into_iter()
            .map(|(path, diff)| (path, PatchType::Diff(diff)))
            .collect();
        from_value(json!([{
            "op": "replace",
            "path": format!("/entries/{}", escape_json_pointer_segment(repo_key)),
            "value": entries,
        }]))
        .unwrap()
    }
}

pub fn executor_discovered_options(options: ExecutorDiscoveredOptions) -> Patch {
    serde_json::from_value(json!([
        {"op": "replace", "path": "/options", "value": options},
    ]))
    .unwrap_or_default()
}

pub fn slash_commands(
    commands: Vec<SlashCommandDescription>,
    discovering: bool,
    error: Option<String>,
) -> Patch {
    serde_json::from_value(json!([
        {"op": "replace", "path": "/commands", "value": commands},
        {"op": "replace", "path": "/discovering", "value": discovering},
        {"op": "replace", "path": "/error", "value": error},
    ]))
    .unwrap_or_default()
}

pub fn update_models(models: Vec<crate::model_selector::ModelInfo>) -> Patch {
    serde_json::from_value(json!([
        {"op": "replace", "path": "/options/model_selector/models", "value": models},
    ]))
    .unwrap_or_default()
}

pub fn models_loaded() -> Patch {
    serde_json::from_value(json!([
        {"op": "replace", "path": "/options/loading_models", "value": false},
    ]))
    .unwrap_or_default()
}

pub fn update_agents(agents: Vec<crate::model_selector::AgentInfo>) -> Patch {
    serde_json::from_value(json!([
        {"op": "replace", "path": "/options/model_selector/agents", "value": agents},
    ]))
    .unwrap_or_default()
}

pub fn agents_loaded() -> Patch {
    serde_json::from_value(json!([
        {"op": "replace", "path": "/options/loading_agents", "value": false},
    ]))
    .unwrap_or_default()
}

pub fn update_slash_commands(
    slash_commands: Vec<crate::executors::SlashCommandDescription>,
) -> Patch {
    serde_json::from_value(json!([
        {"op": "replace", "path": "/options/slash_commands", "value": slash_commands},
    ]))
    .unwrap_or_default()
}

pub fn slash_commands_loaded() -> Patch {
    serde_json::from_value(json!([
        {"op": "replace", "path": "/options/loading_slash_commands", "value": false},
    ]))
    .unwrap_or_default()
}

pub fn update_skills(skills: Vec<crate::executor_discovery::CodexSkillDescription>) -> Patch {
    serde_json::from_value(json!([
        {"op": "replace", "path": "/options/skills", "value": skills},
    ]))
    .unwrap_or_default()
}

pub fn update_skill_errors(errors: Vec<crate::executor_discovery::CodexSkillLoadError>) -> Patch {
    serde_json::from_value(json!([
        {"op": "replace", "path": "/options/skill_errors", "value": errors},
    ]))
    .unwrap_or_default()
}

pub fn skills_loaded() -> Patch {
    serde_json::from_value(json!([
        {"op": "replace", "path": "/options/loading_skills", "value": false},
    ]))
    .unwrap_or_default()
}

pub fn update_providers(providers: Vec<crate::model_selector::ModelProvider>) -> Patch {
    serde_json::from_value(json!([
        {"op": "replace", "path": "/options/model_selector/providers", "value": providers},
    ]))
    .unwrap_or_default()
}

pub fn update_default_model(default_model: Option<String>) -> Patch {
    serde_json::from_value(json!([
        {"op": "replace", "path": "/options/model_selector/default_model", "value": default_model},
    ]))
    .unwrap_or_default()
}

pub fn discovery_error(error: String) -> Patch {
    serde_json::from_value(json!([
        {"op": "replace", "path": "/options/error", "value": error},
        {"op": "replace", "path": "/options/loading_models", "value": false},
        {"op": "replace", "path": "/options/loading_agents", "value": false},
        {"op": "replace", "path": "/options/loading_slash_commands", "value": false},
        {"op": "replace", "path": "/options/loading_skills", "value": false},
    ]))
    .unwrap_or_default()
}

/// Defaults are display metadata, never ExecutorConfig overrides.
pub fn update_run_defaults(defaults: crate::model_selector::RunDefaults) -> Patch {
    serde_json::from_value(json!([
        {"op": "add", "path": "/options/model_selector/run_defaults", "value": defaults},
    ]))
    .unwrap_or_default()
}

/// A failed capability read must not be interpreted as unsupported.
pub fn unsupported_reasoning_models(models: Vec<String>) -> Patch {
    serde_json::from_value(json!([
        {"op": "add", "path": "/options/model_selector/unsupported_reasoning_models", "value": models},
    ])).unwrap_or_default()
}
