use std::{collections::HashMap, sync::Arc};

use async_trait::async_trait;
use client_info::ClientInfo;
use db::DBService;
use deployment::{Deployment, DeploymentError};
use executors::profile::ExecutorConfigs;
use git::GitService;
use services::services::{
    approvals::Approvals,
    config::{Config, load_config_from_file, save_config_to_file},
    container::ContainerService,
    events::EventService,
    file::FileService,
    file_search::FileSearchCache,
    filesystem::FilesystemService,
    pr_monitor::PrMonitorService,
    queued_message::QueuedMessageService,
    repo::RepoService,
};
#[cfg(test)]
use sqlite_test_init as _;
use tokio::sync::{Notify, RwLock, mpsc};
use tokio_util::sync::CancellationToken;
use utils::assets::config_path;
use uuid::Uuid;
use workspace_manager::WorkspaceManager;
use worktree_manager::WorktreeManager;

use crate::{container::LocalContainerService, pty::PtyService};
mod agent_process_registry;
pub mod agent_run_port;
mod agent_runtime_supervisor;
mod command;
pub mod container;
mod copy;
pub mod process_host;
mod process_supervisor;
pub mod pty;
mod transport;
mod workspace_diff_stats;

#[derive(Clone)]
pub struct LocalDeployment {
    config: Arc<RwLock<Config>>,
    db: DBService,
    workspace_manager: WorkspaceManager,
    container: LocalContainerService,
    agent_run_port: agent_run_port::LocalAgentRunPort,
    git: GitService,
    repo: RepoService,
    file: FileService,
    filesystem: FilesystemService,
    events: EventService,
    file_search_cache: Arc<FileSearchCache>,
    approvals: Approvals,
    queued_message_service: QueuedMessageService,
    client_info: Arc<ClientInfo>,
    pty: PtyService,
    pr_sync_notify: Arc<Notify>,
    published_workspaces: mpsc::UnboundedSender<Uuid>,
}

impl LocalDeployment {
    pub async fn new_with_startup<T, F>(
        shutdown: CancellationToken,
        address: Option<std::net::SocketAddr>,
        initialize: impl FnOnce(sqlx::SqlitePool) -> F,
    ) -> Result<(Self, T), DeploymentError>
    where
        F: std::future::Future<Output = Result<T, DeploymentError>>,
    {
        let mut raw_config = load_config_from_file(&config_path()).await;

        let profiles = ExecutorConfigs::get_cached();
        if !raw_config.onboarding_acknowledged
            && let Ok(recommended_executor) = profiles.get_recommended_executor_profile().await
        {
            raw_config.executor_profile = recommended_executor;
        }

        // Always save config (it may have been migrated).
        save_config_to_file(&raw_config, &config_path()).await?;

        if let Some(workspace_dir) = &raw_config.workspace_dir {
            let path = utils::path::expand_tilde(workspace_dir);
            WorktreeManager::set_workspace_dir_override(path);
        }

        let config = Arc::new(RwLock::new(raw_config));
        let git = GitService::new();
        let repo = RepoService::new();
        let msg_stores = Arc::new(RwLock::new(HashMap::new()));
        let filesystem = FilesystemService::new();

        let db = DBService::new().await?;
        // One server manages this DB. Finish recovery before any observer,
        // worker or HTTP handler can admit a new command.
        db::models::agent_runtime::AgentRunCommandRecord::close_interrupted(&db.pool).await?;
        let startup_resource = initialize(db.pool.clone()).await?;
        let events = EventService::new(db.clone()).await?;

        services::services::workspace_usage::backfill(&db.pool).await?;
        services::services::pet_images::PetImages::for_instance(&db.pool)
            .migrate_legacy()
            .await?;
        let file = FileService::new(db.pool.clone());
        {
            let file = file.clone();
            let shutdown = shutdown.clone();
            tokio::spawn(async move {
                let mut interval = tokio::time::interval(std::time::Duration::from_secs(60));
                loop {
                    tokio::select! {
                        _ = shutdown.cancelled() => break,
                        _ = interval.tick() => {
                            if let Err(error) = file.cleanup_originals(None).await {
                                tracing::warn!(%error, "Attachment original cleanup will retry");
                            }
                        }
                    }
                }
            });
        }

        let approvals = Approvals::new();
        let queued_message_service = QueuedMessageService::new();

        let client_info = Arc::new(ClientInfo::new());
        if let Some(address) = address {
            client_info
                .set_server_addr(address)
                .expect("new client info");
        }

        let workspace_manager = WorkspaceManager::new(db.clone());
        let agent_run_port = agent_run_port::LocalAgentRunPort::with_config(
            db.clone(),
            config.clone(),
            client_info.clone(),
        );
        let container = LocalContainerService::new(
            db.clone(),
            agent_run_port.clone(),
            msg_stores.clone(),
            config.clone(),
            git.clone(),
            approvals.clone(),
            queued_message_service.clone(),
        )
        .await;
        container.spawn_agent_run_terminal_monitor();
        let diff_terminal_events = agent_run_port.subscribe_terminal_events();
        agent_run_port.reconcile_process_hosts().await;
        let published_workspaces = workspace_diff_stats::spawn(
            db.pool.clone(),
            git.clone(),
            diff_terminal_events,
            shutdown.clone(),
        );
        agent_run_port.spawn_prelaunch_reconciliation(shutdown.clone());

        let file_search_cache = Arc::new(FileSearchCache::new());

        let pty = PtyService::new();
        let pr_sync_notify = Arc::new(Notify::new());
        PrMonitorService::spawn(db.clone(), pr_sync_notify.clone()).await;

        let deployment = Self {
            config,
            db,
            workspace_manager,
            container,
            agent_run_port,
            git,
            repo,
            file,
            filesystem,
            events,
            file_search_cache,
            approvals,
            queued_message_service,
            client_info,
            pty,
            pr_sync_notify,
            published_workspaces,
        };

        Ok((deployment, startup_resource))
    }
}

#[async_trait]
impl Deployment for LocalDeployment {
    async fn new(shutdown: CancellationToken) -> Result<Self, DeploymentError> {
        Self::new_with_startup(shutdown, None, |_| async { Ok(()) })
            .await
            .map(|(deployment, ())| deployment)
    }

    fn config(&self) -> &Arc<RwLock<Config>> {
        &self.config
    }

    fn db(&self) -> &DBService {
        &self.db
    }

    fn container(&self) -> &impl ContainerService {
        &self.container
    }

    fn git(&self) -> &GitService {
        &self.git
    }

    fn repo(&self) -> &RepoService {
        &self.repo
    }

    fn file(&self) -> &FileService {
        &self.file
    }

    fn filesystem(&self) -> &FilesystemService {
        &self.filesystem
    }

    fn events(&self) -> &EventService {
        &self.events
    }

    fn file_search_cache(&self) -> &Arc<FileSearchCache> {
        &self.file_search_cache
    }

    fn approvals(&self) -> &Approvals {
        &self.approvals
    }

    fn queued_message_service(&self) -> &QueuedMessageService {
        &self.queued_message_service
    }

    fn client_info(&self) -> &ClientInfo {
        &self.client_info
    }
}

impl LocalDeployment {
    #[cfg(target_os = "linux")]
    pub fn remote_schedule(
        &self,
        workspace_id: Uuid,
    ) -> Arc<services::services::remote_workspace::schedule::Schedule> {
        services::services::remote_workspace::schedule::Schedule::for_workspace(
            workspace_id,
            self.published_workspaces.clone(),
        )
    }

    pub fn refresh_published_workspace_diff(&self, workspace_id: Uuid) {
        if self.published_workspaces.send(workspace_id).is_err() {
            tracing::warn!(%workspace_id, "Workspace diff sampler stopped");
        }
    }

    pub fn agent_run_port(&self) -> &agent_run_port::LocalAgentRunPort {
        &self.agent_run_port
    }

    pub fn workspace_manager(&self) -> &WorkspaceManager {
        &self.workspace_manager
    }

    pub fn pty(&self) -> &PtyService {
        &self.pty
    }

    pub fn trigger_pr_sync(&self) {
        self.pr_sync_notify.notify_one();
    }
}
