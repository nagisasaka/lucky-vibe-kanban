//! Only the server-configured worktree storage destination, never caller paths.
use std::path::Path;

use serde_json::{Value, json};

use super::field;

fn entry(target: &str, observation: Value) -> Value {
    json!({"target":target, "scope":"configured_destination_filesystem", "observation":observation})
}

pub(super) fn initial() -> Value {
    json!([entry("worktree_base", field::<Value>(Err("not_observed")))])
}

pub(super) fn snapshot(send: &tokio::sync::mpsc::Sender<(&'static str, Value)>) {
    destination(send, observe);
}

fn destination(
    send: &tokio::sync::mpsc::Sender<(&'static str, Value)>,
    observe: impl Fn(&Path) -> Result<Value, &'static str>,
) {
    if send.is_closed() {
        return;
    }
    let result = worktree_manager::WorktreeManager::get_worktree_base_dir_read_only()
        .map_err(|_| "unreadable_destination")
        .and_then(|path| observe(&path));
    let _ = send.blocking_send(("disks.0", entry("worktree_base", field(result))));
}

fn usage(total: u64, free: u64, available: u64) -> Result<Value, &'static str> {
    if free > total || available > free || total == 0 {
        return Err("invalid_filesystem_counters");
    }
    let used = total - free;
    Ok(
        json!({"total_bytes":total, "used_bytes":used, "available_bytes":available,
        "used_percent":used as f64 / total as f64 * 100.0,
        "percent_basis":"used / total"}),
    )
}

#[cfg(target_os = "linux")]
fn observe(path: &Path) -> Result<Value, &'static str> {
    use std::os::fd::AsRawFd;
    let file = std::fs::File::open(path).map_err(|_| "unreadable_destination")?;
    let metadata = file.metadata().map_err(|_| "unreadable_destination")?;
    if !metadata.is_dir() {
        return Err("destination_not_directory");
    }
    let mut stats = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: live file descriptor and correctly sized writable output. Read
    // the structure only after a successful syscall; no paths are returned.
    if unsafe { libc::fstatvfs(file.as_raw_fd(), stats.as_mut_ptr()) } != 0 {
        return Err("unreadable_filesystem");
    }
    let stats = unsafe { stats.assume_init() };
    let bytes = |blocks: u64| {
        blocks
            .checked_mul(stats.f_frsize)
            .ok_or("filesystem_counter_overflow")
    };
    usage(
        bytes(stats.f_blocks)?,
        bytes(stats.f_bfree)?,
        bytes(stats.f_bavail)?,
    )
}

#[cfg(not(target_os = "linux"))]
fn observe(_: &Path) -> Result<Value, &'static str> {
    Err("unsupported_platform")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disk_usage_accounts_for_reserved_blocks_and_invalid_counters() {
        let v = usage(1000, 300, 200).unwrap();
        assert_eq!(v["available_bytes"], 200);
        assert_eq!(v["total_bytes"], 1000);
        assert_eq!(v["used_bytes"], 700);
        assert_eq!(v["used_percent"], 70.0);
        assert_eq!(usage(1000, 100, 50).unwrap()["used_percent"], 90.0);
        for (total, free, available) in [(0, 0, 0), (10, 11, 1), (10, 5, 6)] {
            assert!(usage(total, free, available).is_err());
        }
        assert_eq!(usage(10, 10, 0).unwrap()["used_percent"], 0.0);
        assert_eq!(usage(10, 0, 0).unwrap()["used_percent"], 100.0);
        assert_eq!(usage(10, 10, 10).unwrap()["used_percent"], 0.0);
    }

    #[test]
    fn only_worktree_destination_is_observed_and_errors_stay_unknown() {
        for failed in [false, true] {
            let (send, mut recv) = tokio::sync::mpsc::channel(2);
            let calls = std::cell::Cell::new(0);
            destination(&send, |path| {
                calls.set(calls.get() + 1);
                assert_eq!(
                    path,
                    worktree_manager::WorktreeManager::get_worktree_base_dir_read_only().unwrap()
                );
                if failed {
                    Err("unreadable_destination")
                } else {
                    usage(1000, 200, 150)
                }
            });
            assert_eq!(calls.get(), 1);
            let (key, worktrees) = recv.try_recv().unwrap();
            assert_eq!(key, "disks.0");
            assert_eq!(worktrees["target"], "worktree_base");
            assert!(recv.try_recv().is_err());
            assert_eq!(initial().as_array().unwrap().len(), 1);
            if failed {
                assert_eq!(
                    worktrees["observation"],
                    json!({"status":"unknown", "error":"unreadable_destination"})
                );
            } else {
                assert_eq!(worktrees["observation"]["status"], "known");
                assert_eq!(worktrees["observation"]["value"]["used_percent"], 80.0);
            }
        }
    }

    #[test]
    fn missing_destination_is_unknown_and_not_created() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("absent");
        assert!(observe(&path).is_err());
        assert!(!path.exists());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn live_configured_destination_observes_only_capacity() {
        // The worktree override is process-wide and can only be set once.
        const DESTINATION_MODE: &str = "LVK_TEST_RESOURCE_DISK_DESTINATION";
        const FIXTURE_ROOT: &str = "LVK_TEST_RESOURCE_DISK_ROOT";
        let fixture = tempfile::tempdir().unwrap();
        let fixture_path = fixture.path().canonicalize().unwrap();
        let path = match std::env::var(DESTINATION_MODE).as_deref() {
            Ok("default") => {
                let instance = std::path::PathBuf::from(std::env::var_os(FIXTURE_ROOT).unwrap())
                    .join("instance");
                assert_eq!(utils::instance::instance_dir_read_only().unwrap(), instance);
                instance.join("runtime/worktrees")
            }
            Ok("override") => {
                let external = fixture_path.join("external");
                worktree_manager::WorktreeManager::set_workspace_dir_override(external.clone());
                external.join(".vibe-kanban-workspaces")
            }
            _ => {
                for mode in ["default", "override"] {
                    let output = std::process::Command::new(std::env::current_exe().unwrap())
                        .args([
                            "--exact",
                            "resource_observation::disk::tests::live_configured_destination_observes_only_capacity",
                        ])
                        .env(DESTINATION_MODE, mode)
                        .env(FIXTURE_ROOT, &fixture_path)
                        .env("LVK_INSTANCE_DIR", fixture_path.join("instance"))
                        .output()
                        .unwrap();
                    assert!(
                        output.status.success()
                            && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
                        "{mode}: {}{}",
                        String::from_utf8_lossy(&output.stdout),
                        String::from_utf8_lossy(&output.stderr),
                    );
                }
                return;
            }
        };
        let sample = || {
            let (send, mut recv) = tokio::sync::mpsc::channel(1);
            snapshot(&send);
            let (key, disk) = recv.try_recv().unwrap();
            assert_eq!(key, "disks.0");
            assert_eq!(disk["target"], "worktree_base");
            assert_eq!(disk["scope"], "configured_destination_filesystem");
            disk["observation"].clone()
        };
        assert_eq!(
            sample(),
            json!({"status":"unknown", "error":"unreadable_destination"})
        );
        assert!(!path.exists());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::File::create(&path).unwrap();
        assert_eq!(
            sample(),
            json!({"status":"unknown", "error":"destination_not_directory"})
        );
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        let observation = sample();
        assert_eq!(observation["status"], "known");
        let value = &observation["value"];
        let total = value["total_bytes"].as_u64().unwrap();
        let used = value["used_bytes"].as_u64().unwrap();
        let available = value["available_bytes"].as_u64().unwrap();
        assert!(total > 0 && used <= total && available <= total - used);
        assert_eq!(
            value,
            &json!({
                "total_bytes":total,
                "used_bytes":used,
                "available_bytes":available,
                "used_percent":used as f64 / total as f64 * 100.0,
                "percent_basis":"used / total"
            })
        );
    }
}
