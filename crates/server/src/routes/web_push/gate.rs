use std::{
    fs::{File, OpenOptions, TryLockError},
    io,
    path::{Path, PathBuf},
    time::Duration,
};

use tokio::sync::{Mutex, MutexGuard};

/// Serialize device consent changes with delivery on all servers sharing the
/// instance. The lock is separate from SQLite so notification I/O does not
/// hold a database write transaction.
pub(super) struct DeliveryGate {
    path: PathBuf,
    local: Mutex<()>,
}

pub(super) struct DeliveryGuard<'a> {
    _file: File,
    _local: MutexGuard<'a, ()>,
}

impl DeliveryGate {
    pub(super) fn new(directory: &Path) -> Self {
        Self {
            path: directory.join("web-push-delivery.lock"),
            local: Mutex::new(()),
        }
    }

    pub(super) async fn lock(&self) -> io::Result<DeliveryGuard<'_>> {
        let local = self.local.lock().await;
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let file = options.open(&self.path)?;
        if !file.metadata()?.is_file() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        loop {
            match file.try_lock() {
                Ok(()) => {
                    return Ok(DeliveryGuard {
                        _file: file,
                        _local: local,
                    });
                }
                Err(TryLockError::WouldBlock) => {
                    tokio::time::sleep(Duration::from_millis(25)).await
                }
                Err(TryLockError::Error(error)) => return Err(error),
            }
        }
    }
}
