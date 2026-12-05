use axum::{
    Extension,
    extract::{Query, State, ws::Message},
    response::IntoResponse,
};
use deployment::Deployment;
use serde::Deserialize;
use services::services::container::ContainerService;

use crate::{
    DeploymentImpl,
    middleware::websocket::{LocalWebSocket, LocalWsUpgrade},
};

#[derive(Debug, Deserialize)]
pub struct DiffStreamQuery {
    #[serde(default)]
    pub stats_only: bool,
}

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

pub async fn stream_workspace_diff_ws(
    ws: LocalWsUpgrade,
    Query(params): Query<DiffStreamQuery>,
    Extension(workspace): Extension<db::models::workspace::Workspace>,
    State(deployment): State<DeploymentImpl>,
) -> impl IntoResponse {
    let stats_only = params.stats_only;
    ws.on_upgrade(move |socket| async move {
        if let Err(e) = handle_workspace_diff_ws(socket, deployment, workspace, stats_only).await {
            tracing::warn!("diff WS closed: {}", e);
        }
    })
}

async fn handle_workspace_diff_ws(
    mut socket: LocalWebSocket,
    deployment: DeploymentImpl,
    workspace: db::models::workspace::Workspace,
    stats_only: bool,
) -> anyhow::Result<()> {
    use futures_util::StreamExt;
    use utils::log_msg::LogMsg;

    let mut stream = match deployment
        .container()
        .stream_diff(&workspace, stats_only)
        .await
    {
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
