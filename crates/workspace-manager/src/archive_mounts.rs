//! Check the current Linux mount namespace before either Git or remove_dir_all recurses.
//! This is a snapshot of mounted paths while writers are settled, including same-device binds.
use std::{ffi::OsStr, io, os::unix::ffi::OsStrExt, path::Path};

pub(super) async fn check(root: &Path) -> io::Result<()> {
    let root = match tokio::fs::canonicalize(root).await {
        Ok(root) => root,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    reject_mounted_paths(&root, &tokio::fs::read("/proc/self/mountinfo").await?)
}

fn reject_mounted_paths(root: &Path, mountinfo: &[u8]) -> io::Result<()> {
    if mountinfo.is_empty() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    for line in mountinfo
        .strip_suffix(b"\n")
        .unwrap_or(mountinfo)
        .split(|&byte| byte == b'\n')
    {
        let field = line
            .split(|&byte| byte == b' ')
            .nth(4)
            .ok_or(io::ErrorKind::InvalidData)?;
        if !field.starts_with(b"/") {
            return Err(io::ErrorKind::InvalidData.into());
        }
        // procfs uses octal escapes for characters such as spaces and backslashes.
        let mut decoded = Vec::with_capacity(field.len());
        let mut bytes = field.iter().copied();
        while let Some(byte) = bytes.next() {
            decoded.push(if byte == b'\\' {
                match (bytes.next(), bytes.next(), bytes.next()) {
                    (Some(a @ b'0'..=b'3'), Some(b @ b'0'..=b'7'), Some(c @ b'0'..=b'7')) => {
                        (a - b'0') * 64 + (b - b'0') * 8 + (c - b'0')
                    }
                    _ => return Err(io::ErrorKind::InvalidData.into()),
                }
            } else {
                byte
            });
        }
        if Path::new(OsStr::from_bytes(&decoded)).starts_with(root) {
            return Err(io::Error::new(
                io::ErrorKind::CrossesDevices,
                "Workspace contains a mount point",
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archive_mount_check_covers_same_device_binds_root_and_nested_contents() {
        let root = Path::new("/data/work space");
        let ancestor_and_sibling = b"20 1 8:1 / /data rw - ext4 /dev/root rw\n21 20 8:1 /another /data/work\\040space-other rw - ext4 /dev/root rw\n";
        reject_mounted_paths(root, ancestor_and_sibling).unwrap();
        for point in [
            "/data/work\\040space",
            "/data/work\\040space/checkout/build",
            "/data/work\\040space/.lvk/local/file",
        ] {
            let mountinfo = format!("22 20 8:1 /elsewhere {point} rw - ext4 /dev/root rw\n");
            assert_eq!(
                reject_mounted_paths(root, mountinfo.as_bytes())
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::CrossesDevices
            );
        }
    }

    #[tokio::test]
    async fn archive_mount_check_reads_live_mountinfo_and_accepts_absent_roots() {
        let fixture = tempfile::tempdir().unwrap();
        check(fixture.path()).await.unwrap();
        check(&fixture.path().join("absent")).await.unwrap();
        assert_eq!(
            check(Path::new("/proc")).await.unwrap_err().kind(),
            io::ErrorKind::CrossesDevices
        );
    }
}
