use std::{
    cell::Cell,
    os::unix::fs::{PermissionsExt, symlink},
    path::Path,
};

use tempfile::TempDir;

use super::*;

thread_local! {
    pub(super) static READS: Cell<usize> = const { Cell::new(0) };
}

mod load;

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
        Self::initial(dir, worker)
    }
    fn initial(dir: TempDir, worker: Layout) -> Result<Self> {
        let main = Layout {
            root: PathBuf::new(),
            store: dir.path().join("main/sync.git"),
            repos: worker.repos.clone(),
        };
        let pair = Self { dir, worker, main };
        let (_, changed, size) = pair.sync(false)?;
        assert!(changed && size > 0);
        Ok(pair)
    }
    fn sync(&self, rebuild: bool) -> Result<(String, bool, u64)> {
        let (tip, _) = capture(&self.worker, rebuild)?;
        let file = self.dir.path().join("sync.bundle");
        let base = if rebuild {
            None
        } else {
            published(&self.main.store)?
        };
        let offered =
            progress_bundle(&self.worker.store, &tip, base, &file)?.then_some(file.as_path());
        let changed = publish(&self.main, &tip, offered, rebuild)?;
        Ok((
            tip,
            changed,
            offered
                .map(|f| f.metadata().unwrap().len())
                .unwrap_or_default(),
        ))
    }
    fn public(&self) -> String {
        published(&self.main.store).unwrap().unwrap()
    }
}

#[test]
fn membership_raw_bytes_and_move_without_main_checkout() -> Result<()> {
    let pair = Pair::new()?;
    assert_eq!(pair.sync(false)?, (pair.public(), false, 0));
    let w = &pair.worker.root;
    let s = w.join("alpha");
    fs::remove_file(s.join("file"))?;
    fs::remove_file(s.join("untracked"))?;
    put(s.join("tracked.env"), "forced");
    put(s.join("new"), "new");
    put(s.join(".gitattributes"), "*.raw text eol=lf");
    put(s.join("with\nnewline.raw"), b"\x00hello\r\n");
    put(s.join("run.sh"), "test\r\n");
    fs::set_permissions(s.join("run.sh"), fs::Permissions::from_mode(0o755))?;
    put(w.join("AGENTS.md"), "not returned");
    put(w.join(".lvk/attachments/123"), "not returned");
    put(w.join(".lvk/local/note"), "changed");
    put(w.join(".lvk/local/private.env"), "included");
    symlink("../../shared//cache", s.join("link"))?;
    put(s.join("subdir/.env.server"), "worker private");
    let index = fs::read(s.join(".git/index"))?;
    let (tip, changed, _) = pair.sync(false)?;
    assert!(changed && !pair.dir.path().join("main/work").exists());
    assert_eq!(fs::read(s.join(".git/index"))?, index);
    let tree = git(
        &pair.main.store,
        &["ls-tree", "-r", "--name-only", PUBLISHED],
    );
    for name in [
        "alpha/file",
        "alpha/untracked",
        "alpha/subdir/.env.server",
        "AGENTS.md",
        ".lvk/attachments/123",
        ".lvk/shared/cache/sentinel",
    ] {
        assert!(!tree.lines().any(|line| line == name));
    }
    let mut target = pair.main.clone();
    target.root = pair.dir.path().join("destination");
    for repo in &target.repos {
        git(
            pair.dir.path(),
            &[
                "clone",
                w.join(repo).to_str().unwrap(),
                target.root.join(repo).to_str().unwrap(),
            ],
        );
    }
    restore(&target, &tip)?;
    let d = target.root.join("alpha");
    assert_eq!(fs::read(d.join("tracked.env"))?, b"forced");
    assert_eq!(fs::read(d.join("new"))?, b"new");
    assert!(!d.join("file").exists());
    assert!(!d.join("subdir/.env.server").exists());
    assert_eq!(fs::read(d.join("with\nnewline.raw"))?, b"\x00hello\r\n");
    assert_eq!(
        fs::read_link(d.join("link"))?.as_os_str(),
        "../../shared//cache"
    );
    assert_eq!(
        fs::metadata(d.join("run.sh"))?.permissions().mode() & 0o777,
        0o755
    );
    assert_eq!(fs::read(target.root.join(".lvk/local/note"))?, b"changed");
    assert_eq!(
        fs::read(target.root.join(".lvk/local/private.env"))?,
        b"included"
    );
    git(&s, &["rm", "--cached", "tracked.env"]);
    put(s.join(".gitignore"), "*.env\n.env.server\nnew\n");
    pair.sync(false)?;
    let tree = git(
        &pair.main.store,
        &["ls-tree", "-r", "--name-only", PUBLISHED],
    );
    assert!(!tree.contains("alpha/tracked.env") && !tree.contains("alpha/new"));
    assert!(s.join("tracked.env").exists() && s.join("new").exists());
    Ok(())
}

#[test]
fn special_entries_are_skipped_and_reconsidered() -> Result<()> {
    let pair = Pair::new()?;
    for dir in ["alpha", ".lvk/local"] {
        let root = pair.worker.root.join(dir);
        let pipe = root.join("pipe");
        let socket = root.join("socket");
        // Exercise both untracked special entries and replacements of indexed files.
        let tracked = root.join("file");
        if tracked.exists() {
            fs::remove_file(&tracked)?;
        }
        for path in [&pipe, &tracked] {
            assert!(Command::new("mkfifo").arg(path).status()?.success());
        }
        let _listener = std::os::unix::net::UnixListener::bind(&socket)?;
        put(root.join("normal"), "kept");
        symlink("normal", root.join("link"))?;
        let (tip, warnings) = capture(&pair.worker, false)?;
        assert!(warnings.is_empty(), "{warnings:?}");
        let files = git(&pair.worker.store, &["ls-tree", "-r", "--name-only", &tip]);
        for name in ["pipe", "socket", "file"] {
            assert!(!files.lines().any(|p| p == format!("{dir}/{name}")));
        }
        for name in ["normal", "link"] {
            assert!(files.lines().any(|p| p == format!("{dir}/{name}")));
        }
        fs::remove_file(&pipe)?;
        put(&pipe, "file");
    }
    assert!(pair.sync(false)?.1);
    Ok(())
}

#[test]
fn unreadable_paths_are_retried_from_the_worktree() -> Result<()> {
    let pair = Pair::new()?;
    for root in ["alpha", ".lvk/local"] {
        let dir = pair.worker.root.join(root).join("hidden");
        let path = pair.worker.root.join(root).join("private");
        put(dir.join("child"), "nested");
        put(&path, "original");
        pair.sync(false)?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o000))?;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o000))?;
        if fs::File::open(&path).is_ok() {
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
            return Ok(());
        }
        put(pair.worker.root.join("beta/available"), "still readable");
        let result = capture(&pair.worker, false);
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
        let (tip, warnings) = result?;
        let paths = git(&pair.worker.store, &["ls-tree", "-r", "--name-only", &tip]);
        assert!(paths.contains("beta/available"));
        for name in ["hidden", "private"] {
            let relative = format!("{root}/{name}");
            assert!(warnings.iter().any(
                |warning| warning.contains(&relative) && warning.contains("Permission denied")
            ));
            assert!(!paths.contains(&relative));
        }
        let (tip, warnings) = capture(&pair.worker, false)?;
        assert!(warnings.is_empty());
        for (name, value) in [("hidden/child", "nested"), ("private", "original")] {
            assert_eq!(
                git(
                    &pair.worker.store,
                    &["show", &format!("{tip}:{root}/{name}")]
                ),
                value
            );
        }
    }
    Ok(())
}

#[test]
fn broken_refs_and_objects_rebuild_without_replacing_public_on_failure() -> Result<()> {
    let pair = Pair::new()?;
    let old = pair.public();
    put(pair.worker.root.join("beta/file"), "changed");
    put(pair.main.store.join(format!("{PUBLISHED}.lock")), "locked");
    assert!(pair.sync(false).is_err());
    assert_eq!(pair.public(), old);
    fs::remove_file(
        pair.worker
            .store
            .join("objects")
            .join(&old[..2])
            .join(&old[2..]),
    )?;
    assert!(rebuild_needed(&pair.sync(false).unwrap_err()));
    let (tip, _) = capture(&pair.worker, true)?;
    let partial = pair.dir.path().join("cut.bundle");
    put(&partial, b"invalid");
    assert!(publish(&pair.main, &tip, Some(&partial), true).is_err());
    assert_eq!(pair.public(), old);
    pair.sync(true)?;
    fs::remove_file(pair.worker.store.join(TIP))?;
    let error = capture(&pair.worker, false).unwrap_err();
    assert!(rebuild_needed(&error), "{error:?}");
    pair.sync(true)?;
    fs::remove_file(pair.main.store.join(PUBLISHED))?;
    assert!(published(&pair.main.store).is_err());
    pair.sync(true)?;
    assert_eq!(
        git(&pair.main.store, &["show", "refs/lvk/published:beta/file"]),
        "changed"
    );
    Ok(())
}

#[test]
fn unchanged_blobs_are_not_read_until_a_new_candidate_is_validated() -> Result<()> {
    let pair = Pair::new()?;
    let mut bytes = vec![0; 128 * 1024];
    std::io::Read::read_exact(&mut fs::File::open("/dev/urandom")?, &mut bytes)?;
    put(pair.worker.root.join("beta/file"), bytes);
    let old = pair.sync(false)?.0;
    let blob = git(&pair.worker.store, &["rev-parse", "refs/lvk/tip:beta/file"]);
    let path = pair
        .worker
        .store
        .join("objects")
        .join(&blob[..2])
        .join(&blob[2..]);
    // Git still checks object headers when writing a tree. Damage only the
    // payload so that a full blob read, but not tree construction, fails.
    let mut object = fs::read(&path)?;
    *object.last_mut().unwrap() ^= 1;
    fs::remove_file(&path)?;
    put(path, object);
    assert_eq!(capture(&pair.worker, false)?.0, old);
    put(pair.worker.root.join("alpha/file"), "next");
    let next = capture(&pair.worker, false)?.0;
    assert_ne!(next, old);

    // Use loose Worker objects as a Main store with the old publication
    // and a new candidate sharing the same unreadable blob.
    git(&pair.worker.store, &["update-ref", PUBLISHED, &old]);
    let main = Layout {
        store: pair.worker.store.clone(),
        ..pair.main
    };
    assert!(!publish(&main, &old, None, false)?);
    let error = publish(&main, &next, None, false).unwrap_err();
    assert!(rebuild_needed(&error), "{error:?}");
    assert_eq!(published(&main.store)?, Some(old));
    Ok(())
}

#[test]
fn missing_historical_blob_is_irrelevant_to_idle_and_incremental_sync() -> Result<()> {
    let pair = Pair::new()?;
    let old_blob = git(
        &pair.worker.store,
        &["rev-parse", "refs/lvk/tip:.lvk/local/note"],
    );
    put(pair.worker.root.join(".lvk/local/note"), "current");
    let tip = pair.sync(false)?.0;

    // Use loose objects on both sides so only the obsolete blob is missing.
    fs::remove_dir_all(&pair.main.store)?;
    git(
        pair.dir.path(),
        &[
            "clone",
            "--bare",
            "--local",
            "worker/sync.git",
            "main/sync.git",
        ],
    );
    git(&pair.main.store, &["update-ref", PUBLISHED, &tip]);
    for store in [&pair.worker.store, &pair.main.store] {
        fs::remove_file(
            store
                .join("objects")
                .join(&old_blob[..2])
                .join(&old_blob[2..]),
        )?;
        assert!(!bundle::healthy(store, &tip));
    }

    assert_eq!(pair.sync(false)?, (tip.clone(), false, 0));
    put(pair.worker.root.join("alpha/file"), "next");
    let (next, changed, size) = pair.sync(false)?;
    assert!(changed && size > 0);
    assert_eq!(pair.public(), next);
    assert_eq!(
        git(&pair.main.store, &["rev-parse", "refs/lvk/published^"]),
        tip
    );
    Ok(())
}

#[test]
fn invalid_candidate_and_damaged_bundle_do_not_advance_the_public_ref() -> Result<()> {
    let pair = Pair::new()?;
    let old = pair.public();
    let file = pair.dir.path().join("candidate");
    let repo = open(&pair.worker.store)?;
    let parent = repo.find_commit(parse(&old)?)?;
    let mut tree = repo.treebuilder(None)?;
    tree.insert("outside", repo.blob(b"not in a repository")?, 0o100644)?;
    let tip = write_commit(&repo, tree.write()?, Some(&parent))?.to_string();
    progress_bundle(&pair.worker.store, &tip, Some(old.clone()), &file)?;
    let bytes = fs::read(&file)?;
    put(&file, &bytes[..bytes.len() - 8]);
    assert!(publish(&pair.main, &tip, Some(&file), false).is_err());
    assert_eq!(pair.public(), old);
    put(&file, &bytes);
    let err = publish(&pair.main, &tip, Some(&file), false).unwrap_err();
    assert!(err.to_string().contains("Invalid snapshot entry"));
    assert_eq!(pair.public(), old);
    Ok(())
}

#[test]
fn move_seeds_only_selected_tree_in_both_directions() -> Result<()> {
    let pair = Pair::new()?;
    let first = pair.public();
    let old_blob = git(
        &pair.main.store,
        &["rev-parse", "refs/lvk/published:.lvk/local/note"],
    );
    put(pair.worker.root.join(".lvk/local/note"), "current");
    put(pair.worker.root.join("alpha/new"), "added");
    fs::remove_file(pair.worker.root.join("beta/file"))?;
    let (tip, _, _) = pair.sync(false)?;
    let file = pair.dir.path().join("move.bundle");
    let seed = move_bundle(&pair.main.store, &tip, &file)?;
    assert_eq!(pair.public(), tip);
    assert_eq!(
        git(&pair.main.store, &["rev-parse", "refs/lvk/published^"]),
        first
    );
    let destination = side(pair.dir.path(), "destination");
    restore_bundle(&destination, &seed, &file)?;
    assert_eq!(
        fs::read(destination.root.join(".lvk/local/note"))?,
        b"current"
    );
    assert_eq!(fs::read(destination.root.join("alpha/new"))?, b"added");
    assert!(!destination.root.join("beta/file").exists());
    let (returned, _) = capture(&destination, false)?;
    assert_eq!(returned, seed);
    progress_bundle(&destination.store, &returned, None, &file)?;
    let published = Layout {
        store: pair.dir.path().join("returned.git"),
        ..pair.main.clone()
    };
    publish(&published, &returned, Some(&file), false)?;
    for store in [&destination.store, &published.store] {
        let repo = open(store)?;
        let commit = repo.find_commit(parse(&seed)?)?;
        assert_eq!(commit.parent_count(), 0);
        assert_eq!(
            commit.tree_id().to_string(),
            git(
                &pair.main.store,
                &["rev-parse", "refs/lvk/published^{tree}"]
            )
        );
        for absent in [&old_blob, &first, &tip] {
            assert!(!repo.odb()?.exists(parse(absent)?));
        }
    }
    Ok(())
}
