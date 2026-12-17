use std::{path::Path, time::Duration};

use anyhow::{Context, Result, ensure};
use execution_host::{TRANSFER, Target, WorkerFrame};
use reqwest::{Body, Method, RequestBuilder};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::{
    fs::File,
    io::AsyncWriteExt,
    sync::{mpsc, watch},
};
use tokio_util::io::ReaderStream;
use uuid::Uuid;

use super::client::Main;

#[derive(Clone)]
pub(crate) struct Request {
    pub id: Uuid,
    pub target: Target,
    main: Main,
    bearer: watch::Receiver<String>,
    events: mpsc::Sender<WorkerFrame>,
}

impl Request {
    pub(super) fn new(
        id: Uuid,
        target: Target,
        main: Main,
        bearer: watch::Receiver<String>,
        events: mpsc::Sender<WorkerFrame>,
    ) -> Self {
        Self {
            id,
            target,
            main,
            bearer,
            events,
        }
    }

    pub(super) async fn handle(self, method: String, input: Value) {
        let result = match method.as_str() {
            "agent.call" => crate::manager::handle(self.clone(), &method, input).await,
            "mcp" => self.attachment(&input).await,
            "attachments.copy" => self.copy(&input).await,
            _ => crate::workspace::handle(self.clone(), &method, input).await,
        }
        .map_err(|error| error.to_string());
        let _ = self
            .events
            .send(WorkerFrame::Result {
                id: self.id,
                result,
            })
            .await;
    }

    fn transfer(&self, method: Method) -> Result<RequestBuilder> {
        ensure!(!self.events.is_closed(), "Main disconnected");
        Ok(self
            .main
            .request(method, TRANSFER, &self.bearer.borrow())?
            .query(&[("worker", self.target.worker_id), ("id", self.id)])
            .timeout(Duration::from_secs(3600)))
    }

    pub async fn download(&self, path: &Path) -> Result<()> {
        let mut response = self
            .transfer(Method::GET)?
            .send()
            .await?
            .error_for_status()?;
        let mut file = File::create(path).await?;
        while let Some(bytes) = response.chunk().await? {
            file.write_all(&bytes).await?;
        }
        file.flush().await?;
        Ok(())
    }

    pub async fn upload(&self, path: &Path) -> Result<()> {
        self.upload_file(File::open(path).await?).await
    }

    async fn upload_file(&self, file: File) -> Result<()> {
        let size = file.metadata().await?.len();
        let response = self
            .transfer(Method::POST)?
            .header(reqwest::header::CONTENT_LENGTH, size)
            .body(Body::wrap_stream(ReaderStream::new(file)))
            .send()
            .await?;
        ensure!(
            response.status().is_success(),
            "Worker transfer rejected ({})",
            response.status()
        );
        Ok(())
    }

    async fn attachment(&self, input: &Value) -> Result<Value> {
        let path = input["path"].as_str().context("Missing attachment path")?;
        let root = crate::workspace::root(self.target.workspace_id, self.target.generation)?;
        let path = path.to_owned();
        let snapshot = tokio::task::spawn_blocking(move || snapshot_upload(&root, &path)).await??;
        self.upload_file(File::from_std(snapshot)).await?;
        Ok(Value::Null)
    }

    async fn copy(&self, input: &Value) -> Result<Value> {
        let name = input["name"].as_str().context("Missing attachment name")?;
        ensure!(
            !name.is_empty() && !name.contains(['/', '\\']) && !matches!(name, "." | ".."),
            "Invalid attachment name"
        );
        let root = crate::workspace::root(self.target.workspace_id, self.target.generation)?;
        let relative = Path::new(utils::path::LVK_ATTACHMENTS_DIR);
        let dir = git::confined::open_dir(&root, relative, true)?;
        let destination = git::confined::anchor(&dir).join(name);
        if !destination.try_exists()? {
            let tmp = tempfile::NamedTempFile::new_in(git::confined::anchor(&dir))?;
            self.download(tmp.path()).await?;
            ensure!(
                format!("{:x}", Sha256::digest(tokio::fs::read(tmp.path()).await?))
                    == input["hash"],
                "Attachment corrupt"
            );
            if let Err(error) = tmp.persist_noclobber(&destination)
                && error.error.kind() != std::io::ErrorKind::AlreadyExists
            {
                return Err(error.into());
            }
        }
        let mut file = git::confined::open_file(&root, &relative.join(name))?;
        let mut hash = Sha256::new();
        std::io::copy(&mut file, &mut hash)?;
        ensure!(
            format!("{:x}", hash.finalize()) == input["hash"],
            "Attachment copy was modified"
        );
        Ok(Value::Null)
    }
}

/// Freeze one bounded, single-link regular file before sending the HTTP body.
/// Do not commit mixed bytes if a provider is still writing the source.
pub(super) fn snapshot_upload(root: &Path, path: &str) -> Result<std::fs::File> {
    use std::{
        io::{Read, Seek},
        os::unix::fs::MetadataExt,
    };
    let path: std::path::PathBuf = Path::new(path)
        .components()
        .filter(|part| *part != std::path::Component::CurDir)
        .collect();
    let file = git::confined::open_file(root, &path)?;
    let before = file.metadata()?;
    ensure!(
        before.nlink() == 1,
        "Workspace uploads do not accept hard-linked files"
    );
    ensure!(
        before.len() <= execution_host::MAX_ATTACHMENT_BYTES,
        "Workspace file exceeds 20 MiB"
    );
    let mut snapshot = tempfile::tempfile()?;
    let copied = std::io::copy(
        &mut (&file).take(execution_host::MAX_ATTACHMENT_BYTES + 1),
        &mut snapshot,
    )?;
    let after = file.metadata()?;
    ensure!(
        copied == before.len()
            && copied == after.len()
            && before.ctime() == after.ctime()
            && before.ctime_nsec() == after.ctime_nsec(),
        "Workspace file changed during reading"
    );
    snapshot.rewind()?;
    Ok(snapshot)
}
