//! Script records, output and setup gates remain on Main. Query by the
//! admitted execution id after a disconnect, never submit a second start.
use anyhow::ensure;
use db::models::workspace_assignment::Assignment;
use executors::actions::{ExecutorActionType, script::WorkerScriptObservation as Observation};
use serde_json::json;
use services::services::remote_workspace::{
    target,
    transport::{Target, call},
};
use utils::execution_logs::{ExecutionLogWriter, process_log_file_path};

use super::*;

impl LocalContainerService {
    pub(super) async fn remote_script(&self, id: Uuid) -> Result<Option<Target>, ContainerError> {
        let row: Option<(Uuid, Option<i64>)> = sqlx::query_as(
            "SELECT s.workspace_id,s.assignment_generation FROM execution_processes p
            JOIN sessions s ON s.id=p.session_id WHERE p.id=? AND p.status='running'",
        )
        .bind(id)
        .fetch_optional(&self.db.pool)
        .await?;
        let Some((workspace, Some(generation))) = row else {
            return Ok(None);
        };
        let assignment = Assignment::find(&self.db.pool, workspace)
            .await?
            .filter(|a| a.generation == generation && !a.revoked)
            .ok_or_else(|| ContainerError::Other(anyhow!("Script assignment changed")))?;
        Ok(Some(target(&assignment)))
    }

    pub(super) async fn remote_script_running(&self, target: &Target, id: Uuid) -> Option<bool> {
        let value = call(
            &self.db.pool,
            target,
            "script.status",
            json!({"id":id}),
            None,
            None,
        )
        .await
        .ok()?;
        let status: Observation = serde_json::from_value(value).ok()?;
        (status.running || status.complete).then_some(status.running)
    }

    pub(super) async fn start_remote_script(
        &self,
        target: Target,
        process: &ExecutionProcess,
        action: &ExecutorAction,
    ) {
        let id = process.id;
        let mut scripts = vec![];
        let mut item = Some(action);
        while let Some(action) = item {
            let ExecutorActionType::ScriptRequest(req) = action.typ();
            scripts.push(req);
            item = action.next_action();
        }
        if let Err(error) = call(
            &self.db.pool,
            &target,
            "script.start",
            json!({"id":id,"scripts":scripts}),
            None,
            None,
        )
        .await
        {
            tracing::warn!(%error,%id,"Script start unconfirmed. Recovering by execution ID");
        }
        self.observe_script(target, id, process.session_id);
    }

    pub(super) async fn recover_remote_scripts(&self) -> Result<(), ContainerError> {
        for process in ExecutionProcess::find_running(&self.db.pool).await? {
            if let Ok(Some(target)) = self.remote_script(process.id).await {
                self.observe_script(target, process.id, process.session_id);
            }
        }
        Ok(())
    }

    fn observe_script(&self, target: Target, id: Uuid, session: Uuid) {
        let container = self.clone();
        tokio::spawn(async move {
            let store = container
                .msg_stores
                .write()
                .await
                .entry(id)
                .or_default()
                .clone();
            let path = process_log_file_path(session, id);
            if let Ok(history) = tokio::fs::read_to_string(&path).await {
                for msg in utils::execution_logs::parse_log_jsonl_lossy(id, &history) {
                    store.push(msg);
                }
            }
            loop {
                match container.remote_script(id).await {
                    Ok(Some(active)) if active == target => {}
                    Err(ContainerError::Sqlx(_)) => {
                        tokio::time::sleep(Duration::from_secs(1)).await;
                        continue;
                    }
                    _ => break,
                }
                match container.script_page(&target, id, session, &store).await {
                    Ok(true) => break,
                    Ok(false) => tokio::time::sleep(Duration::from_millis(400)).await,
                    Err(error) => {
                        tracing::debug!(%error,%id,"Script observation interrupted");
                        tokio::time::sleep(Duration::from_secs(2)).await;
                    }
                }
            }
            store.push_finished();
            container.msg_stores.write().await.remove(&id);
        });
    }

    async fn script_page(
        &self,
        target: &Target,
        id: Uuid,
        session: Uuid,
        store: &MsgStore,
    ) -> anyhow::Result<bool> {
        let mut writer = ExecutionLogWriter::new_for_execution(session, id).await?;
        let offset = tokio::fs::metadata(writer.path()).await?.len();
        let value = call(
            &self.db.pool,
            target,
            "script.observe",
            json!({"id":id,"offset":offset}),
            None,
            None,
        )
        .await?;
        let page: Observation = serde_json::from_value(value)?;
        ensure!(
            self.remote_script(id).await?.as_ref() == Some(target),
            "Script assignment changed"
        );
        if !page.logs.is_empty() {
            writer.append_jsonl_line(&page.logs).await?;
            for msg in utils::execution_logs::parse_log_jsonl_lossy(id, &page.logs) {
                store.push(msg);
            }
        }
        if !page.complete {
            return Ok(false);
        }
        if page.stop_unconfirmed {
            let msg = utils::log_msg::LogMsg::Stderr(
                "Worker lost script management. Stop unconfirmed.".into(),
            );
            writer
                .append_jsonl_line(&format!("{}\n", serde_json::to_string(&msg)?))
                .await?;
            store.push(msg);
        }
        let status = if page.killed {
            ExecutionProcessStatus::Killed
        } else if page.exit == Some(0) {
            ExecutionProcessStatus::Completed
        } else {
            ExecutionProcessStatus::Failed
        };
        let mut tx = self.db.pool.begin_with("BEGIN IMMEDIATE").await?;
        let updated=sqlx::query("UPDATE execution_processes SET status=?,exit_code=?,completed_at=?,updated_at=?
            WHERE id=? AND status='running' AND EXISTS(SELECT 1 FROM sessions s JOIN workspace_assignments w ON w.workspace_id=s.workspace_id
            AND w.generation=s.assignment_generation WHERE s.id=execution_processes.session_id AND w.workspace_id=? AND w.generation=? AND w.worker_id=? AND NOT w.revoked)")
            .bind(status).bind(page.exit).bind(chrono::Utc::now()).bind(chrono::Utc::now()).bind(id).bind(target.workspace_id).bind(target.generation).bind(target.worker_id)
            .execute(&mut *tx).await?;
        db::ui_changes::commit(
            tx,
            &self.db.pool,
            db::ui_changes::UiChange::ExecutionProcesses,
        )
        .await?;
        if updated.rows_affected() == 1 {
            publish_execution_completed(ExecutionCompletedEvent {
                execution_process_id: id,
                session_id: session,
            });
        }
        Ok(true)
    }
}
