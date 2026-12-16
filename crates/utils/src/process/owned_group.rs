//! Cleanup while the unreaped group leader still anchors the group's identity.
//! Never signal a bare, potentially recycled PGID after `Child::wait`.
#[cfg(target_os = "linux")]
use std::time::Duration;
use std::{io, process::ExitStatus};

use command_group::AsyncGroupChild;

pub struct OwnedProcessGroup {
    purpose: &'static str,
    settled: bool,
    #[cfg(target_os = "linux")]
    root: linux::Process,
}

impl OwnedProcessGroup {
    pub fn capture(child: &mut AsyncGroupChild, purpose: &'static str) -> io::Result<Self> {
        #[cfg(not(target_os = "linux"))]
        let _ = &child;
        #[cfg(target_os = "linux")]
        let root = linux::Process::leader(
            child
                .inner()
                .id()
                .ok_or_else(|| io::Error::other("provider leader was already reaped"))?,
        )?;
        #[cfg(target_os = "linux")]
        tracing::info!(
            purpose,
            pid = root.pid,
            start = root.identity.start,
            pgid = root.identity.group,
            "owned provider group started"
        );
        Ok(Self {
            purpose,
            settled: false,
            #[cfg(target_os = "linux")]
            root,
        })
    }

    /// Linux waitid(WNOWAIT) keeps the leader unreaped, so its PID/PGID cannot
    /// be recycled while cleanup discovers orphaned members of the same group.
    pub async fn wait(&self, child: &mut AsyncGroupChild) -> io::Result<ExitStatus> {
        #[cfg(target_os = "linux")]
        {
            let _ = child;
            self.root.wait_without_reaping().await
        }
        #[cfg(not(target_os = "linux"))]
        child.wait().await
    }

    pub async fn terminate(&mut self, child: &mut AsyncGroupChild) -> io::Result<()> {
        match self.terminate_with_descendants(child).await {
            (Ok(()), Ok(())) => Ok(()),
            (Err(group), Err(descendants)) => Err(io::Error::other(format!(
                "group cleanup failed: {group}; descendant cleanup failed: {descendants}"
            ))),
            (Err(error), _) | (_, Err(error)) => Err(error),
        }
    }

    /// Return the group/leader and pinned descendant outcomes separately.
    /// A future observer can recheck the PGID but cannot reconstruct pidfds
    /// for escaped descendants after the leader has gone.
    pub async fn terminate_with_descendants(
        &mut self,
        child: &mut AsyncGroupChild,
    ) -> (io::Result<()>, io::Result<()>) {
        #[cfg(target_os = "linux")]
        let result = self.terminate_linux(child).await;
        #[cfg(not(target_os = "linux"))]
        let result = (super::kill_process_group(child).await, Ok(()));
        self.settled = result.0.is_ok() && result.1.is_ok();
        #[cfg(target_os = "linux")]
        tracing::info!(
            purpose = self.purpose,
            pid = self.root.pid,
            start = self.root.identity.start,
            pgid = self.root.identity.group,
            success = self.settled,
            "owned provider cleanup settled"
        );
        if !self.settled {
            tracing::error!(
                purpose = self.purpose,
                ?result,
                "owned provider cleanup failed"
            );
        }
        result
    }

    #[cfg(target_os = "linux")]
    async fn terminate_linux(
        &self,
        child: &mut AsyncGroupChild,
    ) -> (io::Result<()>, io::Result<()>) {
        // Capture session-escaping descendants before sending any signals.
        if let Err(error) = self.root.verify_anchor() {
            return (
                Err(error),
                Err(io::Error::other("descendant identity unavailable")),
            );
        }
        let descendants = super::CancelledDescendants::capture(Some(self.root.pid));
        let group_cleanup = async {
            for signal in [nix::libc::SIGINT, nix::libc::SIGTERM] {
                let members = self.root.members()?;
                let mut alive = false;
                for member in &members {
                    if !member.exited()? {
                        member.signal(signal)?;
                        alive = true;
                    }
                }
                if !alive {
                    break;
                }
                // Grace is a deadline, not a mandatory delay after kernel exit.
                // Keep the anchor until the final rescan also confirms no late forks.
                let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
                loop {
                    let mut exited = true;
                    for member in &members {
                        exited &= member.exited()?;
                    }
                    if exited || tokio::time::Instant::now() >= deadline {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    // Include children created during the grace period. Every
                    // signal targets a verified pidfd, never a numeric group.
                    let members = self.root.members()?;
                    for member in &members {
                        member.signal(nix::libc::SIGKILL)?;
                    }
                    let mut exited = true;
                    for member in &members {
                        exited &= member.exited()?;
                    }
                    if exited {
                        // A member may have forked immediately before its exit.
                        let mut remaining = false;
                        for member in self.root.members()? {
                            remaining |= !member.exited()?;
                        }
                        if !remaining {
                            return Ok::<_, io::Error>(());
                        }
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "owned group did not exit"))?
        };
        // Both outcomes are observed, even when one cleanup fails.
        let (mut group, descendants) =
            tokio::join!(group_cleanup, async { descendants?.terminate().await });
        if group.is_ok() {
            // Only now release the PID/PGID anchor. Do not call group wait again:
            // waitpid(ECHILD) alone is not proof that orphaned members have exited.
            group = tokio::time::timeout(Duration::from_secs(5), child.inner().wait())
                .await
                .unwrap_or_else(|_| {
                    Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "leader reap timed out",
                    ))
                })
                .map(|_| ());
        }
        (group, descendants)
    }
}

/// A PTY shell owns a POSIX session, including foreground/background job groups.
/// Keep its leader unreaped until every observed member has exited.
#[cfg(target_os = "linux")]
pub struct OwnedProcessSession {
    root: linux::Process,
    settled: bool,
}

#[cfg(target_os = "linux")]
impl OwnedProcessSession {
    pub fn capture(pid: u32) -> io::Result<Self> {
        let root = linux::Process::leader(pid)?;
        if root.identity.session != pid {
            return Err(io::Error::other("PTY child is not our session leader"));
        }
        Ok(Self {
            root,
            settled: false,
        })
    }

    pub async fn wait(&self) -> io::Result<ExitStatus> {
        self.root.wait_without_reaping().await
    }

    pub async fn terminate(&mut self) -> io::Result<()> {
        self.root.verify_anchor()?;
        // Reuse pidfd descendant capture for jobs that escaped into a new session
        // but are still children at cancellation. This is not a daemon sandbox.
        let descendants = super::CancelledDescendants::capture(Some(self.root.pid))?;
        let cleanup = async {
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    let members = self.root.session_members()?;
                    // Signal job groups before the shell, including background jobs.
                    for member in members.iter().filter(|m| m.pid != self.root.pid) {
                        member.signal(nix::libc::SIGKILL)?;
                    }
                    self.root.signal(nix::libc::SIGKILL)?;
                    let mut exited = true;
                    for member in &members {
                        exited &= member.exited()?;
                    }
                    if exited
                        && self
                            .root
                            .session_members()?
                            .iter()
                            .all(|m| m.exited().unwrap_or(false))
                    {
                        return Ok::<_, io::Error>(());
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "PTY session did not exit"))?
        };
        let (session, descendants) = tokio::join!(cleanup, descendants.terminate());
        let result = session.and(descendants);
        self.settled = result.is_ok();
        result
    }
}

#[cfg(target_os = "linux")]
impl Drop for OwnedProcessSession {
    fn drop(&mut self) {
        if !self.settled {
            // Last-resort cancellation safety. No numeric PID/PGID signalling.
            if let Ok(members) = self.root.session_members() {
                for member in members {
                    let _ = member.signal(nix::libc::SIGKILL);
                }
            }
            tracing::error!(
                pid = self.root.pid,
                "PTY owner dropped without confirmed wait/cleanup"
            );
        }
    }
}

impl Drop for OwnedProcessGroup {
    fn drop(&mut self) {
        #[cfg(target_os = "linux")]
        if !self.settled {
            tracing::error!(
                purpose = self.purpose,
                "provider ownership dropped without confirmed cleanup"
            );
        }
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::{
        io,
        os::{
            fd::{AsRawFd, FromRawFd, OwnedFd},
            unix::process::ExitStatusExt,
        },
        process::ExitStatus,
        time::Duration,
    };

    use nix::libc;

    #[derive(Clone, Copy, PartialEq, Eq)]
    pub(super) struct Identity {
        parent: u32,
        pub group: u32,
        pub(super) session: u32,
        pub start: u64,
    }

    pub(super) fn identity(pid: u32) -> io::Result<Identity> {
        identity_from(pid, || std::fs::read_to_string(format!("/proc/{pid}/stat")))
    }

    // Context replaces the errno, and std maps ESRCH (a stat read after the
    // task was reaped) to Uncategorized. Classify exit before wrapping.
    fn identity_from(pid: u32, read: impl FnMut() -> io::Result<String>) -> io::Result<Identity> {
        read_identity(read).map_err(|error| {
            let kind = if vanished(&error) {
                io::ErrorKind::NotFound
            } else {
                error.kind()
            };
            io::Error::new(kind, format!("process identity for pid {pid}: {error}"))
        })
    }

    /// procfs or pidfd reported that the PID no longer exists. Permission and
    /// unknown failures are never treated as exit.
    fn vanished(error: &io::Error) -> bool {
        error.kind() == io::ErrorKind::NotFound
            || matches!(error.raw_os_error(), Some(libc::ENOENT | libc::ESRCH))
    }

    /// One procfs snapshot. A non-anchor PID that exits between enumeration
    /// and its stat read or pidfd pin is not a live member and is skipped.
    /// The anchor, enumeration, permission and other errors fail closed.
    fn scan_members<T>(
        anchor: u32,
        pids: impl IntoIterator<Item = io::Result<u32>>,
        mut identity: impl FnMut(u32) -> io::Result<Identity>,
        owned: impl Fn(&Identity) -> bool,
        mut pin: impl FnMut(u32, Identity) -> io::Result<T>,
    ) -> io::Result<Vec<T>> {
        let mut members = Vec::new();
        for pid in pids {
            let pid = pid?;
            let exited = |error: &io::Error| pid != anchor && vanished(error);
            let observed = match identity(pid) {
                Ok(value) => value,
                Err(error) if exited(&error) => continue,
                Err(error) => return Err(error),
            };
            if !owned(&observed) {
                continue;
            }
            match pin(pid, observed) {
                Ok(member) => members.push(member),
                Err(error) if exited(&error) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(members)
    }

    // procfs enumeration races with exit. Retry an incomplete/malformed sample,
    // never skip a still-unreadable process or relax the anchored pidfd checks.
    fn read_identity(mut read: impl FnMut() -> io::Result<String>) -> io::Result<Identity> {
        for attempt in 0..3 {
            let stat = read()?;
            match parse_identity(&stat) {
                Ok(identity) => return Ok(identity),
                Err(_) if attempt < 2 => std::thread::yield_now(),
                Err(error) => return Err(error),
            }
        }
        unreachable!()
    }

    fn parse_identity(stat: &str) -> io::Result<Identity> {
        let fields: Vec<_> = stat
            .rsplit_once(')')
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "invalid process stat delimiter")
            })?
            .1
            .split_whitespace()
            .collect();
        let number = |index: usize, name: &str| -> io::Result<u64> {
            fields
                .get(index)
                .and_then(|value| value.parse().ok())
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("invalid process identity field: {name}"),
                    )
                })
        };
        let pid_number = |index, name| -> io::Result<u32> {
            u32::try_from(number(index, name)?).map_err(|_| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("invalid process identity field: {name}"),
                )
            })
        };
        Ok(Identity {
            parent: pid_number(1, "ppid")?,
            group: pid_number(2, "pgrp")?,
            session: pid_number(3, "session")?,
            start: number(19, "starttime")?,
        })
    }

    pub(super) struct Process {
        pub pid: u32,
        pub identity: Identity,
        fd: OwnedFd,
    }

    impl Process {
        pub(super) fn pin(pid: u32, expected: Identity) -> io::Result<Self> {
            Self::pin_with(pid, expected, identity)
        }

        fn pin_with(
            pid: u32,
            expected: Identity,
            identity: impl FnOnce(u32) -> io::Result<Identity>,
        ) -> io::Result<Self> {
            // SAFETY: scalar pidfd_open arguments, descriptor owned on success.
            let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            let fd = unsafe { OwnedFd::from_raw_fd(fd as i32) };
            let actual = identity(pid)?;
            if actual.start != expected.start
                || actual.group != expected.group
                || actual.session != expected.session
            {
                return Err(io::Error::other("process identity changed"));
            }
            Ok(Self {
                pid,
                identity: expected,
                fd,
            })
        }

        pub fn leader(pid: u32) -> io::Result<Self> {
            let expected = identity(pid)?;
            if expected.parent != std::process::id() || expected.group != pid {
                return Err(io::Error::other("process is not our group leader"));
            }
            Self::pin(pid, expected)
        }

        pub fn verify_anchor(&self) -> io::Result<()> {
            if identity(self.pid)? != self.identity {
                return Err(io::Error::other("owned group leader identity changed"));
            }
            Ok(())
        }

        pub fn members(&self) -> io::Result<Vec<Self>> {
            self.find_members(true)
        }

        pub fn session_members(&self) -> io::Result<Vec<Self>> {
            self.find_members(false)
        }

        fn find_members(&self, same_group: bool) -> io::Result<Vec<Self>> {
            self.verify_anchor()?;
            let pids = std::fs::read_dir("/proc")?.filter_map(|entry| match entry {
                Ok(entry) => entry.file_name().to_str()?.parse().ok().map(Ok),
                Err(error) => Some(Err(error)),
            });
            let members = scan_members(
                self.pid,
                pids,
                identity,
                |observed| {
                    (!same_group || observed.group == self.identity.group)
                        && observed.session == self.identity.session
                },
                Self::pin,
            )?;
            self.verify_anchor()?;
            Ok(members)
        }

        pub fn signal(&self, signal: i32) -> io::Result<()> {
            // SAFETY: owned pidfd; recycled numeric PIDs are never signalled.
            let result = unsafe {
                libc::syscall(
                    libc::SYS_pidfd_send_signal,
                    self.fd.as_raw_fd(),
                    signal,
                    std::ptr::null::<libc::siginfo_t>(),
                    0,
                )
            };
            if result < 0 {
                let error = io::Error::last_os_error();
                if error.raw_os_error() != Some(libc::ESRCH) {
                    return Err(error);
                }
            }
            Ok(())
        }

        pub fn exited(&self) -> io::Result<bool> {
            let mut poll = libc::pollfd {
                fd: self.fd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            if unsafe { libc::poll(&mut poll, 1, 0) } < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(poll.revents & libc::POLLIN != 0)
        }

        pub async fn wait_without_reaping(&self) -> io::Result<ExitStatus> {
            loop {
                // SAFETY: initialized siginfo buffer, valid owned child pidfd.
                let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
                let result = unsafe {
                    libc::waitid(
                        libc::P_PIDFD,
                        self.fd.as_raw_fd() as libc::id_t,
                        &mut info,
                        libc::WEXITED | libc::WNOWAIT | libc::WNOHANG,
                    )
                };
                if result < 0 {
                    return Err(io::Error::last_os_error());
                }
                if unsafe { info.si_pid() } != 0 {
                    let status = unsafe { info.si_status() };
                    let raw = match info.si_code {
                        libc::CLD_EXITED => status << 8,
                        libc::CLD_KILLED => status,
                        libc::CLD_DUMPED => status | 0x80,
                        _ => return Err(io::Error::other("unexpected child wait status")),
                    };
                    return Ok(ExitStatus::from_raw(raw));
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
    }
    #[cfg(test)]
    mod identity_tests {
        use super::*;
        fn stat() -> String {
            let mut fields = ["0"; 20];
            fields[0] = "Z";
            fields[1] = "1";
            fields[2] = "42";
            fields[3] = "42";
            fields[19] = "900";
            format!("42 (name with ) and spaces) {}", fields.join(" "))
        }
        #[test]
        fn transient_stat_recovers_without_skipping_identity() {
            let mut reads = 0;
            let value = read_identity(|| {
                reads += 1;
                Ok(if reads == 1 {
                    "42 (exiting) Z 1".into()
                } else {
                    stat()
                })
            })
            .unwrap();
            assert_eq!(reads, 2);
            assert_eq!(value.group, 42);
            assert_eq!(value.start, 900);
        }
        #[test]
        fn stable_invalid_identity_fails_closed_and_identifies_field() {
            let mut reads = 0;
            let error = read_identity(|| {
                reads += 1;
                Ok("42 (fixture) Z 1".into())
            })
            .err()
            .unwrap();
            assert_eq!(reads, 3);
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
            assert!(error.to_string().contains("pgrp"));
        }
        #[test]
        fn vanished_procfs_entry_remains_not_found() {
            let error = read_identity(|| Err(io::Error::from(io::ErrorKind::NotFound)))
                .err()
                .unwrap();
            assert_eq!(error.kind(), io::ErrorKind::NotFound);
        }

        fn errno(code: i32) -> io::Error {
            io::Error::from_raw_os_error(code)
        }
        fn fixture(group: u32) -> Identity {
            Identity {
                parent: 1,
                group,
                session: 10,
                start: 900,
            }
        }
        fn injected(pid: u32, code: Option<i32>) -> io::Result<Identity> {
            identity_from(pid, || match code {
                Some(code) => Err(errno(code)),
                None => Ok(stat()),
            })
        }
        fn scan(
            anchor: u32,
            outcomes: &[(u32, Option<i32>)],
            pin: impl FnMut(u32, Identity) -> io::Result<u32>,
        ) -> io::Result<Vec<u32>> {
            let mut reads = outcomes
                .iter()
                .copied()
                .collect::<std::collections::HashMap<_, _>>();
            scan_members(
                anchor,
                outcomes.iter().map(|&(pid, _)| Ok(pid)),
                |pid| injected(pid, reads.remove(&pid).unwrap()),
                |observed| observed.group == 42,
                pin,
            )
        }

        #[test]
        fn reaped_stat_read_keeps_exit_classification_with_context() {
            for code in [libc::ESRCH, libc::ENOENT] {
                let error = injected(7, Some(code)).err().unwrap();
                assert_eq!(error.kind(), io::ErrorKind::NotFound);
                assert!(vanished(&error));
                assert!(error.to_string().contains("pid 7"));
            }
            let denied = injected(7, Some(libc::EACCES)).err().unwrap();
            assert_eq!(denied.kind(), io::ErrorKind::PermissionDenied);
            assert!(!vanished(&denied));
            assert!(!vanished(&injected(7, Some(libc::EIO)).err().unwrap()));
        }

        #[test]
        fn scan_skips_only_non_anchor_pids_that_vanished() {
            let members = scan(
                1,
                &[
                    (1, None),
                    (2, Some(libc::ESRCH)),
                    (3, Some(libc::ENOENT)),
                    (4, None),
                ],
                |pid, _| Ok(pid),
            )
            .unwrap();
            assert_eq!(members, [1, 4]);
            for code in [libc::EACCES, libc::EIO] {
                let error = scan(1, &[(1, None), (2, Some(code))], |pid, _| Ok(pid))
                    .err()
                    .unwrap();
                assert!(!vanished(&error));
            }
            let anchor = scan(1, &[(1, Some(libc::ESRCH))], |pid, _| Ok(pid))
                .err()
                .unwrap();
            assert!(anchor.to_string().contains("pid 1"));
            let enumeration = scan_members(
                1,
                [Err(errno(libc::EIO))],
                |_| Ok(fixture(42)),
                |_| true,
                |pid, _| Ok(pid),
            );
            assert!(enumeration.is_err());
        }

        #[test]
        fn scan_skips_pin_failures_only_when_the_pid_vanished() {
            let pin = |code: i32| {
                move |pid: u32, _: Identity| if pid == 2 { Err(errno(code)) } else { Ok(pid) }
            };
            let members = scan(1, &[(1, None), (2, None)], pin(libc::ESRCH)).unwrap();
            assert_eq!(members, [1]);
            let error = scan(1, &[(1, None), (2, None)], pin(libc::EACCES))
                .err()
                .unwrap();
            assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
            let anchor = scan(1, &[(1, None)], |_, _| Err(errno(libc::ESRCH)));
            assert!(anchor.is_err());
        }

        #[test]
        fn pin_classifies_post_pidfd_stat_race_without_relaxing_identity() {
            // A live PID makes pidfd_open succeed; the stat read is injected.
            let pid = std::process::id();
            let own = identity(pid).unwrap();
            let pin = |code: Option<i32>| {
                Process::pin_with(pid, own, |pid| match code {
                    Some(code) => injected(pid, Some(code)),
                    None => Ok(fixture(own.group)),
                })
                .map(|process| process.pid)
            };
            let reaped = pin(Some(libc::ESRCH)).err().unwrap();
            assert!(vanished(&reaped));
            let denied = pin(Some(libc::EACCES)).err().unwrap();
            assert!(!vanished(&denied));
            // A different start time is PID reuse, not exit.
            let reused = pin(None).err().unwrap();
            assert!(!vanished(&reused));
            assert_eq!(
                scan_members(
                    0,
                    [Ok(pid)],
                    |_| Ok(own),
                    |_| true,
                    |pid, expected| Process::pin_with(pid, expected, |pid| {
                        injected(pid, Some(libc::ESRCH))
                    }),
                )
                .unwrap()
                .len(),
                0
            );
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::command_ext::GroupSpawnNoWindowExt;

    #[tokio::test]
    async fn owned_group_reproduces_direct_drop_native_survivor() {
        let root = tempfile::tempdir().unwrap();
        let record = root.path().join("pids.json");
        let fixture = std::path::Path::new(&std::env::var("CARGO_MANIFEST_DIR").unwrap())
            .join("../../tests/codex-process-cleanup/fake_app_server.py");
        let mut unrelated = tokio::process::Command::new("sleep")
            .arg("60")
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut child = tokio::process::Command::new("python3")
            .arg(fixture)
            .arg("stall")
            .arg(&record)
            .stdin(std::process::Stdio::piped())
            .kill_on_drop(true)
            .group_spawn_no_window()
            .unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while !record.exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let pids: serde_json::Value =
            serde_json::from_slice(&std::fs::read(record).unwrap()).unwrap();
        let pid = pids["native"].as_u64().unwrap() as u32;
        let native = linux::Process::pin(pid, linux::identity(pid).unwrap()).unwrap();
        let wrapper = linux::Process::leader(child.inner().id().unwrap()).unwrap();
        // This is the old discovery lifetime edge: RPC retains stdin, but the
        // AsyncGroupChild is dropped without explicit group cleanup.
        let retained_rpc_stdin = child.inner().stdin.take();
        drop(child);
        let root_exit = tokio::time::timeout(Duration::from_secs(5), async {
            while !wrapper.exited().unwrap() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        let native_survived = !native.exited().unwrap();
        let unrelated_survived = unrelated.try_wait().unwrap().is_none();
        // Exact fixture cleanup before assertions, including on a failed reproduction.
        wrapper.signal(nix::libc::SIGKILL).unwrap();
        native.signal(nix::libc::SIGKILL).unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while !native.exited().unwrap() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        drop(retained_rpc_stdin);
        unrelated.kill().await.unwrap();
        root_exit.unwrap();
        assert!(
            native_survived,
            "expected old direct-child-only drop to leak native"
        );
        assert!(unrelated_survived);
    }

    #[tokio::test]
    async fn owned_group_cleans_orphan_after_wrapper_exit_and_preserves_unrelated() {
        let root = tempfile::tempdir().unwrap();
        let record = root.path().join("pids.json");
        let fixture = std::path::Path::new(&std::env::var("CARGO_MANIFEST_DIR").unwrap())
            .join("../../tests/codex-process-cleanup/fake_app_server.py");
        let mut unrelated = tokio::process::Command::new("sleep")
            .arg("60")
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut child = tokio::process::Command::new("python3")
            .arg(fixture)
            .arg("wrapper-exit")
            .arg(&record)
            .stdin(std::process::Stdio::piped())
            .kill_on_drop(true)
            .group_spawn_no_window()
            .unwrap();
        let mut ownership = OwnedProcessGroup::capture(&mut child, "fixture-natural-exit").unwrap();
        let observed =
            tokio::time::timeout(Duration::from_secs(5), ownership.wait(&mut child)).await;
        let native = std::fs::read(&record).ok().and_then(|bytes| {
            let pids: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
            let pid = pids["native"].as_u64()? as u32;
            linux::Process::pin(pid, linux::identity(pid).ok()?).ok()
        });
        // Always clean the group before asserting the outcome.
        let cleanup = ownership.terminate(&mut child).await;
        let unrelated_alive = unrelated.try_wait().unwrap().is_none();
        unrelated.kill().await.unwrap();
        assert!(observed.unwrap().unwrap().success());
        cleanup.unwrap();
        assert!(unrelated_alive);
        assert!(
            native
                .expect("native was pinned before cleanup")
                .exited()
                .unwrap()
        );
    }

    #[tokio::test]
    async fn owned_group_rejects_unowned_identity_without_signalling() {
        assert!(linux::Process::leader(std::process::id()).is_err());
    }
}
