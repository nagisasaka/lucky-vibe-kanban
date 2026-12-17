//! Isolated, owner-only Unix socket for Worker stdio. Neither the Main
//! internal token nor a Worker HTTPS credential is ever given to an Agent.
use std::{collections::HashMap, fs, io::Write, path::Path, sync::Mutex, time::Duration};

use anyhow::{Context, Result};
use axum::{
    Json, Router,
    extract::DefaultBodyLimit,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
};
use execution_host::{NativeRequest, NativeResponse, Target, WorkerFrame};
use serde_json::Value;
use tokio::{
    net::UnixListener,
    sync::{mpsc, oneshot},
};
use utils::mcp_connection::{BACKEND_URL_ENV, TOKEN_FILE_ENV};
use uuid::Uuid;

type Admission = (Target, NativeRequest, oneshot::Sender<NativeResponse>);
static ONLINE: Mutex<Option<mpsc::Sender<Admission>>> = Mutex::new(None);

pub(super) struct Bridge {
    requests: mpsc::Receiver<Admission>,
    pending: HashMap<Uuid, oneshot::Sender<NativeResponse>>,
}

pub(super) fn connect() -> Bridge {
    let (sender, requests) = mpsc::channel(32);
    *ONLINE.lock().unwrap() = Some(sender);
    Bridge {
        requests,
        pending: HashMap::new(),
    }
}

impl Bridge {
    pub(super) async fn next(&mut self) -> Option<WorkerFrame> {
        let (target, request, reply) = self.requests.recv().await?;
        let id = Uuid::new_v4();
        self.pending.retain(|_, v| !v.is_closed());
        self.pending.insert(id, reply);
        Some(WorkerFrame::Native {
            id,
            target,
            request,
        })
    }

    pub(super) fn complete(&mut self, id: Uuid, response: NativeResponse) {
        if let Some(reply) = self.pending.remove(&id) {
            let _ = reply.send(response);
        }
    }
}

pub(super) fn start(root: &Path) -> Result<()> {
    let dir = fs::File::open(root.join("data/worker"))?;
    // Avoid sockaddr_un path length restrictions on long instance paths.
    let path = git::confined::anchor(&dir).join("stdio.sock");
    if let Ok(meta) = path.symlink_metadata() {
        use std::os::unix::fs::FileTypeExt;
        anyhow::ensure!(meta.file_type().is_socket(), "Unexpected Worker IPC path");
        fs::remove_file(&path)?;
    }
    let listener = UnixListener::bind(path)?;
    let app = Router::new()
        .route("/api/mcp/native", post(native))
        .layer(DefaultBodyLimit::max(4 * 1024 * 1024));
    tokio::spawn(async move {
        if axum::serve(listener, app).await.is_err() {
            eprintln!("Worker stdio socket unavailable");
        }
    });
    Ok(())
}

fn credential(attempt: Uuid) -> Result<std::path::PathBuf> {
    Ok(utils::assets::asset_dir_path()?
        .join("worker")
        .join(format!("mcp-{attempt}.token")))
}

pub(crate) fn mcp_env(target: &Target) -> Result<Vec<(String, String)>> {
    let attempt = target.attempt_id.context("Missing attempt")?;
    let run = target.run_id.context("Missing Run")?;
    let path = credential(attempt)?;
    let mut tmp = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
    write!(tmp, "{}{}", Uuid::new_v4(), Uuid::new_v4())?;
    tmp.persist(&path)?;
    let command = std::env::current_exe()?.with_file_name("lvk-mcp");
    Ok(vec![
        (
            "LVK_NATIVE_MCP_COMMAND".into(),
            command.to_string_lossy().into_owned(),
        ),
        (BACKEND_URL_ENV.into(), "unix://localhost/".into()),
        (TOKEN_FILE_ENV.into(), path.to_string_lossy().into_owned()),
        ("VK_WORKSPACE_ID".into(), target.workspace_id.to_string()),
        ("VK_AGENT_RUN_ID".into(), run.to_string()),
        ("VK_RUN_ATTEMPT_ID".into(), attempt.to_string()),
    ])
}

fn authorize(headers: &HeaderMap) -> Option<Target> {
    let read = |key: &str| headers.get(key)?.to_str().ok();
    let id = |key: &str| read(key)?.parse::<Uuid>().ok();
    let attempt = id("x-lvk-attempt")?;
    let token = fs::read_to_string(credential(attempt).ok()?).ok()?;
    if token.is_empty() || read("x-lvk-internal-token")? != token {
        return None;
    }
    let target = crate::manager::launched_target(attempt).ok()?;
    (id("x-lvk-workspace")? == target.workspace_id
        && Some(id("x-lvk-run")?) == target.run_id
        && target.attempt_id == Some(attempt))
    .then_some(target)
}

async fn native(headers: HeaderMap, Json(body): Json<Value>) -> Result<Response, StatusCode> {
    let unavailable = StatusCode::SERVICE_UNAVAILABLE;
    let target = authorize(&headers).ok_or(StatusCode::FORBIDDEN)?;
    let version = headers
        .get("mcp-protocol-version")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let workspace_cwd = headers
        .get("x-lvk-stdio-cwd")
        .and_then(|v| {
            reqwest::Url::parse(v.to_str().ok()?)
                .ok()?
                .to_file_path()
                .ok()
        })
        .zip(crate::workspace::root(target.workspace_id, target.generation).ok())
        .is_some_and(|(cwd, root)| cwd.canonicalize().is_ok_and(|cwd| cwd.starts_with(root)));
    let request = NativeRequest {
        version,
        workspace_cwd,
        body,
    };
    let (tx, rx) = oneshot::channel();
    ONLINE
        .lock()
        .unwrap()
        .as_ref()
        .ok_or(unavailable)?
        .try_send((target, request, tx))
        .map_err(|_| unavailable)?;
    let response = tokio::time::timeout(Duration::from_secs(180), rx)
        .await
        .map_err(|_| unavailable)?
        .map_err(|_| unavailable)?;
    let status = StatusCode::from_u16(response.status).map_err(|_| unavailable)?;
    Ok(match response.body {
        Some(json) => (status, Json(json)).into_response(),
        None => status.into_response(),
    })
}
