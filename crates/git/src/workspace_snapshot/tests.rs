use std::{
    cell::Cell,
    io,
    os::unix::fs::{PermissionsExt, symlink},
    path::Path,
};

use tempfile::TempDir;

use super::*;

thread_local! {
    pub(super) static READS: Cell<usize> = const { Cell::new(0) };
    static FAIL_AFTER: Cell<Option<usize>> = const { Cell::new(None) };
}
pub(super) fn after_edit() -> Result<()> {
    if let Some(left) = FAIL_AFTER.take() {
        if left <= 1 {
            return Err(io::Error::from_raw_os_error(libc::ENOSPC).into());
        }
        FAIL_AFTER.set(Some(left - 1));
    }
    Ok(())
}

fn git(path: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(path)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .args([
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.invalid",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{args:?} {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim_end().to_owned()
}

fn put(path: impl AsRef<Path>, contents: impl AsRef<[u8]>) {
    fs::create_dir_all(path.as_ref().parent().unwrap()).unwrap();
    fs::write(path, contents).unwrap();
}

fn side(parent: &Path, name: &str) -> Layout {
    let layout = Layout {
        root: parent.join(name).join("work"),
        store: parent.join(name).join("sync.git"),
        repos: vec!["alpha".into(), "beta".into()],
    };
    put(layout.root.join("AGENTS.md"), "root");
    put(layout.root.join(".lvk/local/note"), "original");
    put(layout.root.join(".lvk/attachments/123"), "attachment");
    symlink(parent.join("shared"), layout.root.join(".lvk/shared")).unwrap();
    for placement in &layout.repos {
        let dir = layout.root.join(placement);
        put(dir.join("file"), "base");
        put(dir.join("AGENTS.md"), "tracked");
        put(dir.join("tracked.env"), "tracked");
        put(dir.join(".gitignore"), "*.env\n.env.server\n");
        git(&dir, &["init", "-q", "-b", "test"]);
        git(&dir, &["add", "-f", "."]);
        git(&dir, &["commit", "-qm", "created"]);
        put(dir.join("subdir/.env.server"), "private");
        put(dir.join("untracked"), "placed");
    }
    layout
}

struct Pair {
    dir: TempDir,
    worker: Layout,
    main: Layout,
}
impl Pair {
    fn new() -> Result<Self> {
        let dir = tempfile::tempdir()?;
        put(dir.path().join("shared/cache/sentinel"), "shared");
        let worker = side(dir.path(), "worker");
        let main = side(dir.path(), "main");
        let base = capture(&worker, None)?;
        assert!(candidate(&main, &base)?);
        baseline(&main, &base)?;
        Ok(Self { dir, worker, main })
    }
    fn transfer(&self, tip: &str) -> Result<u64> {
        let have = applied(&self.main, false)?.into_iter().collect::<Vec<_>>();
        let path = self.dir.path().join("sync.bundle");
        if !bundle::create(&self.worker.store, tip, &have, &path)? {
            return Ok(0);
        }
        bundle::import(&self.main.store, tip, &path)?;
        Ok(path.metadata()?.len())
    }
    fn tick(&self) -> Result<(String, u64, usize)> {
        let tip = capture(&self.worker, None)?;
        let bytes = self.transfer(&tip)?;
        READS.set(0);
        receive(&self.main, &tip, false)?;
        Ok((tip, bytes, READS.get()))
    }
    fn state(&self) -> Vec<(String, String, Vec<u8>)> {
        [&self.worker, &self.main]
            .into_iter()
            .flat_map(|layout| {
                layout.repos.iter().map(|repo| {
                    let path = layout.root.join(repo);
                    (
                        git(&path, &["rev-parse", "HEAD"]),
                        git(&path, &["symbolic-ref", "HEAD"]),
                        fs::read(path.join(".git/index")).unwrap(),
                    )
                })
            })
            .collect()
    }
    fn positions(&self) -> Result<(String, String, String)> {
        Ok((
            git(&self.worker.store, &["rev-parse", TIP]),
            git(&self.main.store, &["rev-parse", RECEIVED]),
            git(&self.main.store, &["rev-parse", APPLIED]),
        ))
    }
}

#[test]
fn initial_deletes_ignore_transitions_raw_bytes_and_scope() -> Result<()> {
    let pair = Pair::new()?;
    let s = pair.worker.root.join("alpha");
    let m = pair.main.root.join("alpha");
    fs::remove_file(s.join("file"))?;
    fs::remove_file(s.join("untracked"))?;
    put(s.join("AGENTS.md"), "changed");
    put(s.join("tracked.env"), "changed");
    put(s.join("next"), "new");
    put(s.join(".gitattributes"), "*.raw text eol=lf");
    put(s.join("with\nnewline.raw"), b"\x00hello\r\n");
    put(s.join("run.sh"), "test\r\n");
    fs::set_permissions(s.join("run.sh"), fs::Permissions::from_mode(0o755))?;
    put(pair.worker.root.join("AGENTS.md"), "not returned");
    put(pair.worker.root.join("extra"), "not returned");
    put(
        pair.worker.root.join(".lvk/attachments/123"),
        "not returned",
    );
    put(pair.worker.root.join(".lvk/local/note"), "changed");
    put(s.join("subdir/.env.server"), "worker private");
    let before = pair.state();
    pair.tick()?;
    assert_eq!(pair.state(), before);
    for name in ["file", "untracked"] {
        assert!(!m.join(name).exists());
    }
    for name in [
        "AGENTS.md",
        "tracked.env",
        "next",
        "with\nnewline.raw",
        "run.sh",
    ] {
        assert_eq!(fs::read(s.join(name))?, fs::read(m.join(name))?);
    }
    assert_eq!(
        m.join("run.sh").metadata()?.permissions().mode() & 0o111,
        0o111
    );
    assert_eq!(fs::read(pair.main.root.join("AGENTS.md"))?, b"root");
    assert!(!pair.main.root.join("extra").exists());
    assert_eq!(
        fs::read(pair.main.root.join(".lvk/attachments/123"))?,
        b"attachment"
    );
    assert_eq!(
        fs::read(pair.main.root.join(".lvk/local/note"))?,
        b"changed"
    );
    assert_eq!(fs::read(m.join("subdir/.env.server"))?, b"private");
    assert_eq!(pair.tick()?.1, 0);
    fs::set_permissions(s.join("run.sh"), fs::Permissions::from_mode(0o644))?;
    pair.tick()?;
    assert_eq!(m.join("run.sh").metadata()?.permissions().mode() & 0o111, 0);
    put(s.join(".gitignore"), "*.env\n.env.server\nnext\n");
    git(&s, &["rm", "--cached", "-f", "tracked.env"]);
    git(&s, &["add", "-f", "subdir/.env.server"]);
    let before = pair.state();
    pair.tick()?;
    assert_eq!(pair.state(), before);
    for path in ["tracked.env", "next"] {
        assert!(!m.join(path).exists());
        assert!(s.join(path).exists());
    }
    assert_eq!(fs::read(m.join("subdir/.env.server"))?, b"worker private");
    git(&s, &["rm", "--cached", "subdir/.env.server"]);
    pair.tick()?;
    assert!(!m.join("subdir/.env.server").exists());
    assert!(s.join("subdir/.env.server").exists());
    Ok(())
}

#[test]
fn protected_sibling_blocks_directory_replacement() -> Result<()> {
    let pair = Pair::new()?;
    let base = applied(&pair.main, false)?;
    let s = pair.worker.root.join("alpha/subdir");
    fs::remove_dir_all(&s)?;
    put(&s, "replacement");
    assert!(pair.tick().is_err());
    assert_eq!(
        fs::read(pair.main.root.join("alpha/subdir/.env.server"))?,
        b"private"
    );
    assert_eq!(applied(&pair.main, false)?, base);
    assert_eq!(pair.positions()?.1, base.unwrap());
    fs::remove_file(&s)?;
    put(s.join("other"), "compatible");
    pair.tick()?;
    assert_eq!(
        fs::read(pair.main.root.join("alpha/subdir/other"))?,
        b"compatible"
    );
    Ok(())
}

#[test]
fn links_and_file_directory_replacements_do_not_follow_targets() -> Result<()> {
    let pair = Pair::new()?;
    let s = pair.worker.root.join("alpha/swap");
    let m = pair.main.root.join("alpha/swap");
    let outside = pair.dir.path().join("shared/cache");
    symlink(&outside, &s)?;
    symlink(
        "../shared/cache",
        pair.worker.root.join(".lvk/local/linked"),
    )?;
    pair.tick()?;
    assert_eq!(fs::read_link(&m)?, outside);
    assert_eq!(
        fs::read_link(pair.main.root.join(".lvk/local/linked"))?,
        Path::new("../shared/cache")
    );
    fs::remove_file(&s)?;
    put(s.join("sentinel"), "inside");
    pair.tick()?;
    assert_eq!(fs::read(m.join("sentinel"))?, b"inside");
    fs::remove_dir_all(&s)?;
    put(&s, "regular");
    pair.tick()?;
    assert_eq!(fs::read(&m)?, b"regular");
    fs::remove_file(&s)?;
    symlink(&outside, &s)?;
    pair.tick()?;
    fs::remove_file(&s)?;
    pair.tick()?;
    assert!(!m.is_symlink());
    assert_eq!(fs::read(outside.join("sentinel"))?, b"shared");
    Ok(())
}

#[test]
fn hostile_parent_and_unregistered_targets_never_publish() -> Result<()> {
    let pair = Pair::new()?;
    let old = applied(&pair.main, false)?;
    let outside = pair.dir.path().join("shared/cache");
    symlink(&outside, pair.main.root.join("alpha/dir"))?;
    put(pair.worker.root.join("alpha/dir/sentinel"), "new");
    assert!(pair.tick().is_err());
    assert_eq!(applied(&pair.main, false)?, old);
    assert_eq!(fs::read(outside.join("sentinel"))?, b"shared");
    for path in [
        "",
        "/abs",
        "../x",
        "alpha",
        "alpha/.git/config",
        "alpha/../beta/file",
        "alpha//x",
        ".lvk/shared/x",
        ".lvk/local",
        ".lvk/local/.git/config",
    ] {
        assert!(!files::allowed(&pair.main, Path::new(path)));
    }
    let repo = pair.main.open()?;
    let mut builder = repo.treebuilder(None)?;
    builder.insert("AGENTS.md", repo.blob(b"replacement")?, 0o100644)?;
    let id = write_commit(&repo, builder.write()?, None, None)?;
    assert!(mirror::validate(&pair.main, &repo, &repo.find_commit(id)?.tree()?).is_err());
    assert_eq!(fs::read(pair.main.root.join("AGENTS.md"))?, b"root");
    Ok(())
}

#[test]
fn replay_from_actual_refs_after_short_writes_and_lost_replies() -> Result<()> {
    for cut in [0, 1, 2, 3, 4] {
        let pair = Pair::new()?;
        let old = applied(&pair.main, false)?;
        fs::remove_file(pair.worker.root.join("beta/file"))?;
        put(pair.worker.root.join("alpha/file"), "change");
        put(pair.worker.root.join("alpha/new"), "added");
        let tip = capture(&pair.worker, None)?;
        assert!(pair.transfer(&tip)? > 0);
        if cut == 0 {
            let repo = pair.main.open()?;
            advance(
                &repo,
                RECEIVED,
                Some(parse(old.as_ref().unwrap())?),
                parse(&tip)?,
            )?;
        } else if cut < 4 {
            FAIL_AFTER.set(Some(cut));
            let error = receive(&pair.main, &tip, false).unwrap_err();
            assert_eq!(
                error.downcast_ref::<io::Error>().unwrap().raw_os_error(),
                Some(libc::ENOSPC)
            );
            assert_eq!(applied(&pair.main, false)?, old);
        } else {
            receive(&pair.main, &tip, false)?;
            assert_eq!(pair.transfer(&tip)?, 0);
        }
        assert_eq!(pair.positions()?.1, tip);
        // No in-memory state is retained across these calls.
        receive(&pair.main, &tip, true)?;
        assert_eq!(pair.positions()?, (tip.clone(), tip.clone(), tip));
        assert_eq!(fs::read(pair.main.root.join("alpha/file"))?, b"change");
        assert_eq!(fs::read(pair.main.root.join("alpha/new"))?, b"added");
        assert!(!pair.main.root.join("beta/file").exists());
    }
    Ok(())
}

#[test]
fn real_loss_forces_full_bundle_without_recopying_initial_files() -> Result<()> {
    for loss in [
        APPLIED,
        RECEIVED,
        "blob",
        "store",
        "objects",
        "ref corruption",
        "blob corruption",
        "worker",
        "worker objects",
    ] {
        let pair = Pair::new()?;
        let before = pair.state();
        let secret = pair.worker.root.join("alpha/subdir/.env.server");
        let copy = pair.main.root.join("alpha/subdir/.env.server");
        put(&secret, "Worker");
        // With no Worker change the offer still has to detect lost positions
        // and objects. Change the tree only when exercising Worker-side loss.
        let expected = if loss.starts_with("worker") {
            "new version"
        } else {
            "base"
        };
        put(pair.worker.root.join("alpha/file"), expected);
        let old = applied(&pair.main, false)?.unwrap();
        put(pair.main.store.join("old-store"), "marker");
        put(pair.main.root.join("alpha/stale"), "stale");
        match loss {
            "objects" => fs::remove_dir_all(pair.main.store.join("objects"))?,
            "ref corruption" => put(pair.main.store.join(RECEIVED), "broken"),
            "worker objects" => fs::remove_dir_all(pair.worker.store.join("objects"))?,
            "store" => fs::remove_dir_all(&pair.main.store)?,
            "worker" => {
                pair.worker.open()?.find_reference(TIP)?.delete()?;
            }
            "blob" | "blob corruption" => {
                let sha = git(
                    &pair.main.store,
                    &["rev-parse", &format!("{old}:alpha/file")],
                );
                let file = pair
                    .main
                    .store
                    .join(format!("objects/{}/{}", &sha[..2], &sha[2..]));
                fs::remove_file(&file)?;
                if loss == "blob corruption" {
                    put(file, "corrupt");
                }
            }
            name => pair.main.open()?.find_reference(name)?.delete()?,
        }
        if !loss.starts_with("worker") {
            assert!(applied(&pair.main, false)?.is_none(), "{loss}");
            assert!(!pair.main.store.join("old-store").exists());
        }
        let (tip, bytes, _) = pair.tick()?;
        assert!(bytes > 0);
        assert_eq!(pair.positions()?, (tip.clone(), tip.clone(), tip));
        assert_eq!(pair.state(), before);
        assert_eq!(fs::read(&secret)?, b"Worker");
        assert_eq!(
            fs::read_to_string(pair.main.root.join("alpha/file"))?,
            expected
        );
        assert_eq!(
            fs::read(pair.dir.path().join("shared/cache/sentinel"))?,
            b"shared"
        );
        assert!(!copy.exists());
        assert!(!pair.main.root.join("alpha/stale").exists(), "{loss}");
    }
    Ok(())
}

#[test]
fn normal_scan_scope_frozen_final_and_interrupted_compaction() -> Result<()> {
    let pair = Pair::new()?;
    assert_eq!(pair.tick()?.2, 0);
    put(pair.worker.root.join("alpha/file"), "change");
    let (before, bytes, reads) = pair.tick()?;
    assert!(bytes > 0);
    assert_eq!(reads, 2);
    let op = Uuid::new_v4();
    let final_commit = capture(&pair.worker, Some(op))?;
    assert!(reuse_tree(&pair.main, op, &final_commit)?);
    put(pair.worker.root.join("alpha/file"), "writer continued");
    assert_eq!(capture(&pair.worker, Some(op))?, final_commit);
    put(pair.main.root.join("beta/file"), "corruption");
    READS.set(0);
    assert!(receive_final(&pair.main, &final_commit, Uuid::new_v4()).is_err());
    assert_eq!(applied(&pair.main, false)?, Some(before.clone()));
    assert_eq!(fs::read(pair.main.root.join("beta/file"))?, b"corruption");
    let tree = receive_final(&pair.main, &final_commit, op)?;
    assert!(READS.get() > reads);
    assert_eq!(fs::read(pair.main.root.join("beta/file"))?, b"base");
    assert_eq!(verify_final(&pair.main, op)?, tree);
    assert!(verify_final(&pair.main, Uuid::new_v4()).is_err());
    let root = compact_tip(&pair.worker, op)?;
    assert_eq!(compact_tip(&pair.worker, op)?, root);
    assert_ne!(root, final_commit);
    assert!(bundle::healthy(&pair.worker.store, &before));
    assert!(collect_garbage(&pair.main, &root).is_err());
    compact_applied(&pair.main, op, &root)?;
    compact_applied(&pair.main, op, &root)?;
    for side in [&pair.main, &pair.worker] {
        collect_garbage(side, &root)?;
        assert_eq!(git(&side.store, &["rev-list", "--count", &root]), "1");
        assert!(!bundle::healthy(&side.store, &before));
    }
    assert_eq!(verify_final(&pair.main, op)?, tree);
    assert_eq!(pair.positions()?, (root.clone(), root.clone(), root));
    READS.set(0);
    receive(&pair.main, &applied(&pair.main, false)?.unwrap(), false)?;
    assert_eq!(READS.get(), 0);
    let (_, size, reads) = pair.tick()?;
    assert!(size > 0 && size < 1024);
    assert_eq!(reads, 2);
    assert_eq!(
        fs::read(pair.main.root.join("alpha/file"))?,
        b"writer continued"
    );
    Ok(())
}

mod load;

#[test]
fn different_host_excludes_leave_no_main_candidate_objects() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let worker = side(dir.path(), "worker");
    let main = side(dir.path(), "main");
    let private = b"file ignored by Worker only";
    for side in [&worker, &main] {
        put(side.root.join("alpha/filter"), private);
    }
    put(worker.root.join("alpha/.git/info/exclude"), "filter\n");
    let tip = capture(&worker, None)?;
    assert!(!candidate(&main, &tip)?);
    let pair = Pair { dir, worker, main };
    pair.transfer(&tip)?;
    baseline(&pair.main, &tip)?;
    assert!(
        pair.main
            .open()?
            .find_blob(Oid::hash_object(git2::ObjectType::Blob, private)?)
            .is_err()
    );
    assert_eq!(fs::read(pair.main.root.join("alpha/filter"))?, private);
    Ok(())
}

#[test]
fn loss_without_changes_and_recovery_before_subsequent_diff() -> Result<()> {
    let pair = Pair::new()?;
    let original = applied(&pair.main, false)?.unwrap();
    fs::remove_dir_all(&pair.main.store)?;
    put(pair.main.root.join("alpha/stale"), "remove");
    let (id, size, reads) = pair.tick()?;
    assert_eq!(id, original);
    assert!(size > 0 && reads > 2);
    assert!(!pair.main.root.join("alpha/stale").exists());
    put(pair.worker.root.join("alpha/a"), "added");
    put(pair.worker.root.join("alpha/z"), "added");
    FAIL_AFTER.set(Some(1));
    assert!(pair.tick().is_err());
    assert!(pair.main.root.join("alpha/a").exists());
    fs::remove_file(pair.worker.root.join("alpha/a"))?;
    let (id, _, _) = pair.tick()?;
    assert_eq!(pair.positions()?, (id.clone(), id.clone(), id));
    assert!(!pair.main.root.join("alpha/a").exists());
    assert!(pair.main.root.join("alpha/z").exists());
    Ok(())
}

#[test]
fn interrupted_addition_and_lost_position_rebuild_before_collection() -> Result<()> {
    for loss in [RECEIVED, APPLIED, "objects"] {
        let pair = Pair::new()?;
        let before = pair.state();
        let worker = pair.worker.root.join(".lvk/local/added");
        let main = pair.main.root.join(".lvk/local/added");
        put(&worker, "partial");
        let tip = capture(&pair.worker, None)?;
        pair.transfer(&tip)?;
        FAIL_AFTER.set(Some(1));
        assert!(receive(&pair.main, &tip, false).is_err());
        assert!(main.exists());
        assert_ne!(pair.positions()?.2, tip);
        if loss == "objects" {
            fs::remove_dir_all(pair.main.store.join("objects"))?;
        } else {
            pair.main.open()?.find_reference(loss)?.delete()?;
        }
        fs::remove_file(worker)?;
        let request = Uuid::new_v4();
        let tip = capture(&pair.worker, Some(request))?;
        assert!(pair.transfer(&tip)? > 0);
        let tree = receive_final(&pair.main, &tip, request)?;
        assert!(!main.exists());
        assert_eq!(pair.positions()?, (tip.clone(), tip.clone(), tip.clone()));
        assert_eq!(verify_final(&pair.main, request)?, tree);
        assert_eq!(pair.state(), before);
        for path in [".lvk/local/added", "alpha/extra"] {
            put(pair.main.root.join(path), "unexpected");
            assert!(verify_final(&pair.main, request).is_err());
            assert!(applied(&pair.main, true)?.is_none());
            assert!(pair.transfer(&tip)? > 0);
            receive_final(&pair.main, &tip, request)?;
            assert_eq!(verify_final(&pair.main, request)?, tree);
            assert!(!pair.main.root.join(path).exists());
        }
    }
    Ok(())
}

#[test]
fn failed_rebuild_reports_enospc_and_does_not_publish() -> Result<()> {
    let pair = Pair::new()?;
    let before = pair.state();
    fs::remove_dir_all(pair.main.store.join("objects"))?;
    put(pair.main.root.join(".lvk/local/extra"), "extra");
    let tip = capture(&pair.worker, None)?;
    assert!(pair.transfer(&tip)? > 0);
    FAIL_AFTER.set(Some(1));
    let error = receive(&pair.main, &tip, true).unwrap_err();
    assert_eq!(
        error.downcast_ref::<io::Error>().unwrap().raw_os_error(),
        Some(libc::ENOSPC)
    );
    let repo = pair.main.open()?;
    assert_eq!(read_ref(&repo, APPLIED)?, None);
    assert_eq!(read_ref(&repo, RECEIVED)?, Some(parse(&tip)?));
    assert_eq!(pair.state(), before);
    assert!(pair.transfer(&tip)? > 0);
    receive(&pair.main, &tip, true)?;
    assert_eq!(pair.positions()?, (tip.clone(), tip.clone(), tip));
    Ok(())
}

#[test]
fn read_error_keeps_existing_position() -> Result<()> {
    let pair = Pair::new()?;
    let positions = pair.positions()?;
    for path in [
        pair.main.store.join(RECEIVED),
        pair.main.store.join("objects"),
        pair.main.store.join("config"),
    ] {
        let permissions = fs::metadata(&path)?.permissions();
        fs::set_permissions(&path, fs::Permissions::from_mode(0))?;
        // A privileged runner or Git ignoring optional configuration may
        // still see a complete position. Neither case permits a reset.
        let result = applied(&pair.main, false);
        fs::set_permissions(&path, permissions)?;
        if let Ok(base) = result {
            assert_eq!(base.as_ref(), Some(&positions.2), "{}", path.display());
        }
        assert_eq!(pair.positions()?, positions);
    }
    Ok(())
}

#[test]
fn interrupted_baseline_retries_through_the_same_position_check() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let worker = side(dir.path(), "worker");
    let main = side(dir.path(), "main");
    let tip = capture(&worker, None)?;
    assert!(candidate(&main, &tip)?);
    fs::remove_dir_all(main.store.join("objects"))?;
    let pair = Pair { dir, worker, main };
    assert!(!candidate(&pair.main, &tip)?);
    assert!(pair.transfer(&tip)? > 0);
    baseline(&pair.main, &tip)?;
    assert_eq!(pair.positions()?, (tip.clone(), tip.clone(), tip));
    assert_eq!(
        fs::read(pair.main.root.join("alpha/subdir/.env.server"))?,
        b"private"
    );
    Ok(())
}
