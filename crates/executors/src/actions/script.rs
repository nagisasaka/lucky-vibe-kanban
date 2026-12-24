use std::{path::Path, sync::Arc};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::process::Command;
use ts_rs::TS;
use workspace_utils::{command_ext::GroupSpawnNoWindowExt, shell::get_shell_command};

use crate::{
    actions::Executable,
    approvals::ExecutorApprovalService,
    env::ExecutionEnv,
    executors::{ExecutorError, SpawnedChild},
};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, TS)]
pub enum ScriptRequestLanguage {
    Bash,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, TS)]
pub enum ScriptContext {
    SetupScript,
    ArchiveScript,
    DevServer,
    ToolInstallScript,
    IntegrationValidation,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, TS)]
pub struct ScriptRequest {
    pub script: String,
    pub language: ScriptRequestLanguage,
    // The UI reads historical process JSON too. Rust only accepts executable contexts.
    #[ts(type = "ScriptContext | \"CleanupScript\"")]
    pub context: ScriptContext,
    /// Optional relative path to execute the script in (relative to container_ref).
    /// If None, uses the container_ref directory directly.
    #[serde(default)]
    pub working_dir: Option<String>,
}

#[async_trait]
impl Executable for ScriptRequest {
    async fn spawn(
        &self,
        current_dir: &Path,
        _approvals: Arc<dyn ExecutorApprovalService>,
        env: &ExecutionEnv,
    ) -> Result<SpawnedChild, ExecutorError> {
        // Use working_dir if specified, otherwise use current_dir
        let effective_dir = match &self.working_dir {
            Some(rel_path) => current_dir.join(rel_path),
            None => current_dir.to_path_buf(),
        };

        self.spawn_in(&effective_dir, env)
    }
}

impl ScriptRequest {
    /// The Worker builds its own environment. Pin the exact assigned checkout
    /// across chdir, even if a previous script replaced a directory with a link.
    #[cfg(target_os = "linux")]
    pub fn spawn_on_worker(
        &self,
        workspace: uuid::Uuid,
        root: &Path,
        placements: &[String],
    ) -> Result<SpawnedChild, ExecutorError> {
        if !matches!(
            self.context,
            ScriptContext::SetupScript | ScriptContext::ArchiveScript | ScriptContext::DevServer
        ) {
            return Err(ExecutorError::InvalidInput("Not a Workspace script".into()));
        }
        let name = self
            .working_dir
            .as_ref()
            .filter(|name| {
                placements.contains(name)
                    && !name.is_empty()
                    && !name.contains('/')
                    && !matches!(name.as_str(), "." | ".." | ".lvk" | ".git")
            })
            .ok_or_else(|| ExecutorError::InvalidInput("Unassigned script directory".into()))?;
        let checkout = git::confined::open_dir(root, Path::new(name), false)?;
        let mut env = ExecutionEnv::new(crate::env::RepoContext::new(
            root.to_owned(),
            placements.to_vec(),
        ));
        env.insert("VK_WORKSPACE_ID", workspace.to_string());
        env.insert("VK_WORKSPACE_DIR", root.to_string_lossy().into_owned());
        self.spawn_in(&git::confined::anchor(&checkout), &env)
    }

    fn spawn_in(
        &self,
        effective_dir: &Path,
        env: &ExecutionEnv,
    ) -> Result<SpawnedChild, ExecutorError> {
        let (shell_cmd, shell_arg) = get_shell_command();
        let mut command = Command::new(shell_cmd);
        command
            .kill_on_drop(true)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .arg(shell_arg)
            .arg(&self.script)
            .current_dir(effective_dir);

        // Apply environment variables
        env.apply_to_command(&mut command);

        let child = command.group_spawn_no_window()?;

        Ok(child.into())
    }
}

/// Offset is the byte length of Main's existing script log. No separate
/// replication cursor or second execution history is needed.
#[derive(Serialize, Deserialize, Default)]
pub struct WorkerScriptObservation {
    #[serde(default)]
    pub stop_unconfirmed: bool,
    pub running: bool,
    pub complete: bool,
    pub exit: Option<i64>,
    pub killed: bool,
    pub logs: String,
}

/// Setup during relocation and Archive during deletion must finish before
/// placement can commit. Drain both pipes without retaining arbitrary output.
pub async fn run_placement_scripts(
    workspace: uuid::Uuid,
    root: &Path,
    repos: &[String],
    requests: Vec<ScriptRequest>,
) -> Result<(), ExecutorError> {
    for request in requests {
        let mut child = request.spawn_on_worker(workspace, root, repos)?.child;
        let stdout = child.inner().stdout.take().unwrap();
        let stderr = child.inner().stderr.take().unwrap();
        async fn drain(mut stream: impl tokio::io::AsyncRead + Unpin) -> std::io::Result<u64> {
            tokio::io::copy(&mut stream, &mut tokio::io::sink()).await
        }
        let (status, _, _) = tokio::try_join!(child.wait(), drain(stdout), drain(stderr))?;
        if !status.success() {
            return Err(ExecutorError::Io(std::io::Error::other(format!(
                "Workspace script failed: {status}"
            ))));
        }
    }
    Ok(())
}

#[cfg(test)]
#[test]
fn worker_script_batches_reject_historical_contexts_before_launch() {
    let request = |context| {
        serde_json::json!({
            "script": "true", "language": "Bash", "context": context, "working_dir": "repo"
        })
    };
    let mut batch = vec![
        request("SetupScript"),
        request("ArchiveScript"),
        request("DevServer"),
    ];
    assert!(serde_json::from_value::<Vec<ScriptRequest>>(serde_json::json!(batch)).is_ok());
    batch.push(request("CleanupScript"));
    assert!(serde_json::from_value::<Vec<ScriptRequest>>(serde_json::json!(batch)).is_err());
}
