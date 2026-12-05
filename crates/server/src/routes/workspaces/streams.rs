use axum::{
    Extension,
    extract::{Query, State, ws::Message},
    response::IntoResponse,
};
use db::{
    models::workspace::Workspace,
    ui_changes::{self, UiChange},
};
use deployment::Deployment;
use serde::Deserialize;
use services::services::container::ContainerService;
use utils::log_msg::LogMsg;

use crate::{
    DeploymentImpl,
    middleware::websocket::{LocalWebSocket, LocalWsUpgrade},
};

#[derive(Debug, Deserialize)]
pub struct WorkspaceStreamQuery {
    pub archived: Option<bool>,
    pub limit: Option<i64>,
}

pub async fn stream_workspaces_ws(
    ws: LocalWsUpgrade,
    Query(query): Query<WorkspaceStreamQuery>,
    State(deployment): State<DeploymentImpl>,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| async move {
        if let Err(e) = handle_workspaces_ws(socket, deployment, query.archived, query.limit).await
        {
            tracing::warn!("workspaces WS closed: {}", e);
        }
    })
}

pub async fn stream_workspace_session_changes(
    ws: LocalWsUpgrade,
    Extension(workspace): Extension<Workspace>,
    State(deployment): State<DeploymentImpl>,
) -> impl IntoResponse {
    let pool = deployment.db().pool.clone();
    ws.on_upgrade(move |mut socket| async move {
        let mut changes = ui_changes::subscribe(&pool, UiChange::WorkspaceSessions(workspace.id));
        // The first wakeup (including on reconnect) follows subscription. Every
        // wakeup instructs the client to fetch the committed list via GET.
        loop {
            if socket
                .send(LogMsg::Ready.to_ws_message_unchecked())
                .await
                .is_err()
            {
                break;
            }
            loop {
                tokio::select! {
                    _ = pool.close_event() => return,
                    changed = changes.changed() => {
                        if changed.is_err() { return; }
                        break;
                    }
                    incoming = socket.recv() => {
                        match incoming {
                            Ok(Some(Message::Close(_)) | None) | Err(_) => return,
                            Ok(Some(_)) => {}
                        }
                    }
                }
            }
        }
    })
}

pub async fn stream_workspace_diff_ws(
    ws: LocalWsUpgrade,
    Extension(workspace): Extension<db::models::workspace::Workspace>,
    State(deployment): State<DeploymentImpl>,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| async move {
        if let Err(e) = handle_workspace_diff_ws(socket, deployment, workspace).await {
            tracing::warn!("diff WS closed: {}", e);
        }
    })
}

async fn handle_workspace_diff_ws(
    mut socket: LocalWebSocket,
    deployment: DeploymentImpl,
    workspace: db::models::workspace::Workspace,
) -> anyhow::Result<()> {
    use futures_util::StreamExt;
    use utils::log_msg::LogMsg;

    let mut stream = match deployment.container().stream_diff(&workspace).await {
        Ok(stream) => stream,
        Err(error) => {
            send_diff_unavailable(&mut socket).await?;
            return Err(error.into());
        }
    };
    let mut ready = false;
    loop {
        tokio::select! {
            item = stream.next() => {
                match item {
                    Some(Ok(msg)) => {
                        ready |= matches!(msg, LogMsg::Ready);
                        if socket.send(msg.to_ws_message_unchecked()).await.is_err() {
                            break;
                        }
                    }
                    Some(Err(e)) => {
                        if !ready {
                            send_diff_unavailable(&mut socket).await?;
                        }
                        tracing::error!("stream error: {}", e);
                        break;
                    }
                    None => break,
                }
            }
            msg = socket.recv() => {
                match msg {
                    Ok(Some(Message::Close(_))) => break,
                    Ok(Some(_)) => {}
                    Ok(None) => break,
                    Err(_) => break,
                }
            }
        }
    }
    Ok(())
}

async fn send_diff_unavailable(socket: &mut LocalWebSocket) -> anyhow::Result<()> {
    use utils::log_msg::LogMsg;
    let unavailable = LogMsg::JsonPatch(serde_json::from_value(serde_json::json!([
        { "op": "add", "path": "/unavailable", "value": true }
    ]))?);
    for message in [unavailable, LogMsg::Ready, LogMsg::Finished] {
        socket.send(message.to_ws_message_unchecked()).await?;
    }
    Ok(())
}

async fn handle_workspaces_ws(
    mut socket: LocalWebSocket,
    deployment: DeploymentImpl,
    archived: Option<bool>,
    limit: Option<i64>,
) -> anyhow::Result<()> {
    use futures_util::{StreamExt, TryStreamExt};

    let mut stream = deployment
        .events()
        .stream_workspaces_raw(archived, limit)
        .await?
        .map_ok(|msg| msg.to_ws_message_unchecked());

    loop {
        tokio::select! {
            item = stream.next() => {
                match item {
                    Some(Ok(msg)) => {
                        if socket.send(msg).await.is_err() {
                            break;
                        }
                    }
                    Some(Err(e)) => {
                        tracing::error!("stream error: {}", e);
                        break;
                    }
                    None => break,
                }
            }
            msg = socket.recv() => {
                match msg {
                    Ok(Some(Message::Close(_))) => break,
                    Ok(Some(_)) => {}
                    Ok(None) => break,
                    Err(_) => break,
                }
            }
        }
    }
    Ok(())
}
