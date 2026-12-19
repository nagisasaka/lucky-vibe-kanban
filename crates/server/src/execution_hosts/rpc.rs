//! RPCs are scoped to the WSS connection. An HTTPS request claims a file
//! direction exactly once. It never supplies paths or chooses its own target.
use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow, ensure};
use axum::{
    body::Body,
    extract::{Query, State},
    http::{Method, StatusCode},
    response::{IntoResponse, Response},
};
use futures_util::StreamExt;
use services::services::remote_workspace::{
    authorize_transfer,
    transport::{Target, Transport},
};
use tokio::{fs::File, io::AsyncWriteExt};
use tokio_util::io::ReaderStream;

use super::*;

type Reply = oneshot::Sender<Result<Value, String>>;

pub(super) struct Pending {
    target: Target,
    method: String,
    download: Option<PathBuf>,
    upload: Option<PathBuf>,
    pub(super) reply: Reply,
}

#[async_trait::async_trait]
impl Transport for Slots {
    async fn online(&self, worker: Uuid) -> bool {
        let Some(slot) = self.hosts.lock().unwrap().get(&worker).cloned() else {
            return false;
        };
        slot.lock().await.live().is_some()
    }

    async fn call(
        &self,
        target: &Target,
        method: &str,
        input: Value,
        download: Option<&Path>,
        upload: Option<&Path>,
    ) -> Result<Value> {
        let unavailable = || anyhow!("Worker offline or connection replaced");
        let slot = self
            .hosts
            .lock()
            .unwrap()
            .get(&target.worker_id)
            .cloned()
            .ok_or_else(unavailable)?;
        let id = Uuid::new_v4();
        let (reply, rx) = oneshot::channel();
        let frame = MainFrame::Call {
            id,
            target: *target,
            method: method.to_owned(),
            input,
        };
        ensure!(
            serde_json::to_vec(&frame)?.len() <= execution_host::MAX_WORKER_MESSAGE_BYTES,
            "Worker request too large"
        );
        {
            let mut state = slot.lock().await;
            let c = state.live().ok_or_else(unavailable)?;
            c.calls.retain(|_, call| !call.reply.is_closed());
            c.outgoing
                .try_send(frame)
                .map_err(|_| anyhow!("Worker transport busy"))?;
            c.calls.insert(
                id,
                Pending {
                    target: *target,
                    method: method.to_owned(),
                    download: download.map(Path::to_owned),
                    upload: upload.map(Path::to_owned),
                    reply,
                },
            );
        }
        let result = timeout(Duration::from_secs(3600), rx)
            .await
            .map_err(|_| anyhow!("Worker request timed out, outcome unknown"))?
            .map_err(|_| anyhow!("Worker disconnected, outcome unknown"))?;
        result.map_err(anyhow::Error::msg)
    }
}

#[derive(serde::Deserialize)]
pub(super) struct Transfer {
    worker: Uuid,
    id: Uuid,
}

pub(super) async fn transfer(
    State(hosts): State<Hosts>,
    Query(transfer): Query<Transfer>,
    method: Method,
    headers: HeaderMap,
    body: Body,
) -> Result<Response, StatusCode> {
    let denied = StatusCode::FORBIDDEN;
    let upload = method == Method::POST;
    if !upload && method != Method::GET {
        return Err(denied);
    }
    let slot = hosts.existing(transfer.worker).ok_or(denied)?;
    let (target, operation) = {
        let mut state = slot.lock().await;
        let c = state
            .live()
            .filter(|c| c.authorizes(&headers))
            .ok_or(denied)?;
        let call = c.calls.get(&transfer.id).ok_or(denied)?;
        (call.target, call.method.clone())
    };
    authorize_transfer(&hosts.pool, &target, &operation)
        .await
        .map_err(|_| denied)?;
    let (mut file, completion) = {
        let mut state = slot.lock().await;
        let c = state
            .live()
            .filter(|c| c.authorizes(&headers))
            .ok_or(denied)?;
        let call = c
            .calls
            .get_mut(&transfer.id)
            .filter(|call| !call.reply.is_closed())
            .ok_or(denied)?;
        let path = if upload {
            call.upload.take()
        } else {
            call.download.take()
        }
        .ok_or(denied)?;
        // Open a private staging file at admission. Its descriptor survives
        // a disconnect, even if the caller unlinks the temporary path.
        // The caller inspects uploads only after a successful RPC.
        let file = if upload {
            std::fs::OpenOptions::new()
                .write(true)
                .truncate(true)
                .create_new(operation == "mcp")
                .open(path)
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        } else {
            std::fs::File::open(path).map_err(|_| StatusCode::NOT_FOUND)?
        };
        // For path uploads the transfer itself completes the nested request.
        // If WSS drops after admission the original save can still complete.
        let completion = if operation == "mcp" && upload {
            Some(c.calls.remove(&transfer.id).unwrap().reply)
        } else {
            None
        };
        (File::from_std(file), completion)
    };

    if upload {
        let length = headers
            .get(header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok()?.parse::<u64>().ok())
            .ok_or(StatusCode::LENGTH_REQUIRED)?;
        if completion.is_some() && length > services::services::file::MAX_SIZE {
            return Err(StatusCode::PAYLOAD_TOO_LARGE);
        }
        let mut stream = body.into_data_stream();
        let mut remaining = length;
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|_| StatusCode::BAD_REQUEST)?;
            remaining = remaining
                .checked_sub(chunk.len() as u64)
                .ok_or(StatusCode::BAD_REQUEST)?;
            file.write_all(&chunk)
                .await
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        }
        if remaining != 0 {
            return Err(StatusCode::BAD_REQUEST);
        }
        file.flush()
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        if let Some(completion) = completion {
            let _ = completion.send(Ok(Value::Null));
        }
        Ok(StatusCode::NO_CONTENT.into_response())
    } else {
        let size = file
            .metadata()
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
            .len();
        Ok((
            [
                (header::CONTENT_LENGTH, size.to_string()),
                (header::CACHE_CONTROL, "no-store".to_string()),
            ],
            Body::from_stream(ReaderStream::new(file)),
        )
            .into_response())
    }
}
