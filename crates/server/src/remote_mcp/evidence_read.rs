//! Repository evidence from scoped Workspace records, without model calls or
//! memory/Wiki initialisation. Bodies are reference data, not execution authority.
use std::path::PathBuf;

use anyhow::ensure;
use db::models::{repo::Repo, workspace::Workspace, workspace_repo::WorkspaceRepo};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::Remote;

#[derive(Clone, Deserialize, JsonSchema)]
pub(super) struct Target {
    pub(super) project_id: Uuid,
    pub(super) workspace_id: Uuid,
    pub(super) repository_id: Uuid,
}

pub(super) struct Source {
    pub(super) repo: Repo,
    pub(super) workspace: Workspace,
    pub(super) target_branch: String,
}
impl Source {
    pub(super) fn root(&self) -> anyhow::Result<PathBuf> {
        ensure!(
            !self.workspace.worktree_deleted,
            super::errors::rejection_with_message(
                utils::mcp_error::Category::NotFound,
                "Workspace checkout was deleted; repository evidence unavailable"
            )
        );
        let root = if self.workspace.is_direct_folder() {
            self.repo.path.clone()
        } else {
            // The stored checkout location is never taken from tool parameters.
            PathBuf::from(
                self.workspace
                    .container_ref
                    .as_deref()
                    .ok_or_else(|| anyhow::anyhow!("Workspace checkout is not available"))?,
            )
            .join(self.repo.worktree_name())
        };
        let root = root
            .canonicalize()
            .map_err(|_| anyhow::anyhow!("Workspace checkout is not available"))?;
        ensure!(
            root.is_dir(),
            super::errors::rejection_with_message(
                utils::mcp_error::Category::NotFound,
                "Workspace checkout is not a directory"
            )
        );
        Ok(root)
    }
}
impl Remote {
    pub(super) async fn evidence_source(&self, target: &Target) -> anyhow::Result<Source> {
        self.require_workspace(target.project_id, target.workspace_id)
            .await?;
        let membership = WorkspaceRepo::find_by_workspace_and_repo_id(
            &self.pool,
            target.workspace_id,
            target.repository_id,
        )
        .await?
        .ok_or_else(|| anyhow::anyhow!("Repository does not belong to this Workspace"))?;
        let repo = WorkspaceRepo::find_repo_for_workspace(
            &self.pool,
            target.workspace_id,
            target.repository_id,
        )
        .await?
        .ok_or_else(|| anyhow::anyhow!("Repository no longer exists"))?;
        let workspace = Workspace::find_by_id(&self.pool, target.workspace_id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("Workspace no longer exists"))?;
        Ok(Source {
            repo,
            workspace,
            target_branch: membership.target_branch,
        })
    }
    pub(super) async fn evidence_link(
        &self,
        target: &Target,
        result: &mut Value,
    ) -> anyhow::Result<()> {
        // Recheck membership after I/O instead of returning a deleted/relinked target.
        let issue = self
            .require_workspace(target.project_id, target.workspace_id)
            .await?;
        ensure!(
            WorkspaceRepo::find_by_workspace_and_repo_id(
                &self.pool,
                target.workspace_id,
                target.repository_id
            )
            .await?
            .is_some(),
            super::errors::rejection_with_message(
                utils::mcp_error::Category::Validation,
                "Repository no longer belongs to this Workspace"
            )
        );
        result["project_id"] = json!(target.project_id);
        result["workspace_id"] = json!(target.workspace_id);
        result["repository_id"] = json!(target.repository_id);
        result["url"] = json!(self.config.workspace_url(
            target.project_id,
            issue,
            target.workspace_id
        ));
        result["observed_at"] = json!(chrono::Utc::now());
        Ok(())
    }
}
