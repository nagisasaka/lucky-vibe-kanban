//! Credentials live outside worktrees. A process lock protects against accidental
//! simultaneous registrations or reconnect loops using the same identity.
use std::{
    fs::{self, DirBuilder, File},
    io::Write,
    os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use ed25519_dalek::SigningKey;
use execution_host::fingerprint;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub(super) struct Storage {
    directory: File,
    identity: PathBuf,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Identity {
    pub main: String,
    pub ca: Option<String>,
    pub host_id: Uuid,
    pub key: [u8; 32],
}

impl Identity {
    pub fn display(&self) {
        let public_key = SigningKey::from_bytes(&self.key).verifying_key();
        println!(
            "Host ID: {}\nEd25519: {}",
            self.host_id,
            fingerprint(public_key.as_bytes())
        );
    }
}

fn check_owner(metadata: &fs::Metadata, mode: u32) -> Result<()> {
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    ensure!(
        metadata.uid() == uid && metadata.permissions().mode() & 0o7777 == mode,
        "Worker storage must be owned by the current user with mode {mode:04o}"
    );
    Ok(())
}

impl Storage {
    pub fn open(root: &Path) -> Result<Self> {
        let private = root.join("data/worker");
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&private)?;
        let meta = private.symlink_metadata()?;
        ensure!(meta.is_dir(), "Expected private Worker directory");
        check_owner(&meta, 0o700)?;
        let directory = File::open(&private)?;
        directory
            .try_lock()
            .context("Another Worker is using this instance")?;
        let worktrees = root.join("runtime/worktrees");
        fs::create_dir_all(&worktrees)?;
        ensure!(
            worktrees.canonicalize()? == worktrees,
            "Unexpected Worker storage symlink"
        );
        Ok(Self {
            directory,
            identity: private.join("identity.json"),
        })
    }

    pub fn check_new(&self) -> Result<()> {
        ensure!(
            matches!(self.identity.symlink_metadata(), Err(err) if err.kind() == std::io::ErrorKind::NotFound),
            "Worker identity already exists or cannot be inspected"
        );
        Ok(())
    }

    pub fn save(&self, identity: &Identity) -> Result<()> {
        let mut tmp = tempfile::NamedTempFile::new_in(self.identity.parent().unwrap())?;
        tmp.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
        serde_json::to_writer(&mut tmp, identity)?;
        tmp.flush()?;
        tmp.as_file().sync_all()?;
        tmp.persist_noclobber(&self.identity)?;
        self.directory.sync_all()?;
        Ok(())
    }

    pub fn load(&self) -> Result<Identity> {
        let meta = self
            .identity
            .symlink_metadata()
            .context("Worker registration required")?;
        ensure!(meta.is_file(), "Expected regular Worker identity file");
        check_owner(&meta, 0o600)?;
        serde_json::from_reader(File::open(&self.identity)?)
            .map_err(|_| anyhow::anyhow!("Invalid Worker identity file"))
    }
}
