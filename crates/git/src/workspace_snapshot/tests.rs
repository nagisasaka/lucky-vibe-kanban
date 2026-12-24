use std::{
    cell::Cell,
    os::unix::fs::{PermissionsExt, symlink},
    path::Path,
};

use tempfile::TempDir;

use super::*;

thread_local! {
    pub(super) static FALLBACKS: Cell<usize> = const { Cell::new(0) };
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
        self.send(tip, rebuild)
    }
    fn send(&self, tip: String, rebuild: bool) -> Result<(String, bool, u64)> {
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
        put(&path, "modified");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o000))?;
        if fs::File::open(&path).is_ok() {
            return Ok(()); // Privileged process.
        }
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o000))?;
        for value in ["first", "second"] {
            put(pair.worker.root.join("beta/available"), value);
            FALLBACKS.set(0);
            let (tip, warnings) = capture(&pair.worker, false)?;
            println!(
                "{root} {value}: {} fallbacks, {warnings:?}",
                FALLBACKS.get()
            );
            if value == "first" {
                assert_eq!(FALLBACKS.get(), 1);
            }
            pair.send(tip, false)?;
            let paths = git(
                &pair.main.store,
                &["ls-tree", "-r", "--name-only", PUBLISHED],
            );
            assert_eq!(
                git(
                    &pair.main.store,
                    &["show", "refs/lvk/published:beta/available"]
                ),
                value
            );
            for name in ["hidden", "private"] {
                let relative = format!("{root}/{name}");
                assert!(
                    warnings.iter().any(|warning| warning.contains(&relative)
                        && warning.contains("Permission denied"))
                );
                assert!(!paths.contains(&relative));
            }
        }
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
        let (tip, warnings) = capture(&pair.worker, false)?;
        assert!(warnings.is_empty());
        pair.send(tip, false)?;
        for (name, value) in [("hidden/child", "nested"), ("private", "modified")] {
            assert_eq!(
                git(
                    &pair.main.store,
                    &["show", &format!("{PUBLISHED}:{root}/{name}")]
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

#[test]
fn stable_worktree_files_are_not_opened_by_capture_or_git() -> Result<()> {
    use std::{
        mem::MaybeUninit,
        time::{Duration, SystemTime},
    };

    use rustix::fs::inotify::{self, CreateFlags, ReadFlags, WatchFlags};

    let dir = tempfile::tempdir()?;
    let mut worker = side(dir.path(), "worker");
    let linked = worker.root.join("linked");
    git(
        &worker.root.join("alpha"),
        &["worktree", "add", "--detach", linked.to_str().unwrap()],
    );
    worker.repos.push("linked".into());
    put(worker.root.join("alpha/large"), vec![7; 2 << 20]);
    let watch = inotify::init(CreateFlags::NONBLOCK | CreateFlags::CLOEXEC)?;
    let mut ids = vec![];
    let small = worker.root.join("alpha/file");
    for name in [
        "alpha/large",
        "alpha/untracked",
        "linked/file",
        ".lvk/local/note",
        "alpha/file",
    ] {
        let path = worker.root.join(name);
        fs::File::open(&path)?.set_modified(SystemTime::now() - Duration::from_secs(5))?;
        ids.push(inotify::add_watch(
            &watch,
            &path,
            WatchFlags::OPEN | WatchFlags::ACCESS,
        )?);
    }
    let events = || -> Result<(Vec<i32>, Vec<i32>)> {
        let mut buf = [MaybeUninit::uninit(); 1024];
        let mut reader = inotify::Reader::new(&watch, &mut buf);
        let mut opens = vec![];
        let mut reads = vec![];
        loop {
            match reader.next() {
                Ok(event) => {
                    if event.events().contains(ReadFlags::OPEN) {
                        opens.push(event.wd());
                    } else {
                        assert!(event.events().contains(ReadFlags::ACCESS));
                        reads.push(event.wd());
                    }
                }
                Err(rustix::io::Errno::WOULDBLOCK) => return Ok((opens, reads)),
                Err(e) => return Err(e.into()),
            }
        }
    };
    READS.set(0);
    let pair = Pair::initial(dir, worker)?;
    let initial = events()?;
    println!(
        "initial (opens, accesses) {initial:?}, inspections {}",
        READS.get()
    );
    assert!(
        ids.iter()
            .all(|id| initial.0.contains(id) && initial.1.contains(id))
    );
    READS.set(0);
    assert!(!pair.sync(false)?.1);
    assert_eq!(events()?, (vec![], vec![]));
    assert_eq!(READS.get(), 0);
    put(&small, "edit");
    events()?; // Discard the writer's open.
    assert!(pair.sync(false)?.1);
    let changed = events()?;
    println!(
        "small change (opens, accesses) {changed:?}, inspections {}",
        READS.get()
    );
    for events in [changed.0, changed.1] {
        assert!(!events.is_empty() && events.iter().all(|id| Some(id) == ids.last()));
    }
    assert_eq!(READS.get(), 1);

    // A rewrite with identical bytes should refresh the index after the
    // content comparison, so even libgit2 need not reopen it next time.
    fs::File::open(&small)?.set_modified(SystemTime::now() - Duration::from_secs(10))?;
    events()?;
    READS.set(0);
    assert!(!pair.sync(false)?.1);
    assert!(!events()?.1.is_empty());
    assert_eq!(READS.get(), 0);
    assert!(!pair.sync(false)?.1);
    assert_eq!(events()?, (vec![], vec![]));
    Ok(())
}

#[test]
fn raw_changes_survive_attributes_and_rapid_same_size_edits() -> Result<()> {
    let pair = Pair::new()?;
    let dir = pair.worker.root.join("alpha");
    put(
        dir.join(".gitattributes"),
        "*.raw text eol=lf ident filter=example\n",
    );
    git(&dir, &["config", "filter.example.clean", "false"]);
    git(&dir, &["config", "filter.example.required", "true"]);
    put(dir.join("test.raw"), b"a\nb\n");
    symlink("old", dir.join("link"))?;
    put(dir.join("file"), "staged");
    git(&dir, &["add", "file"]);
    let staged = fs::read(dir.join(".git/index"))?;
    pair.sync(false)?;
    // Git may zero the size of a racily clean entry. Force a content check
    // where normalizing CRLF would incorrectly match the previous LF blob.
    let mut cache = git2::Index::open(&pair.worker.store.join("index"))?;
    let mut raw = cache.get_path(Path::new("alpha/test.raw"), 0).unwrap();
    raw.file_size = 0;
    cache.add(&raw)?;
    cache.write()?;
    put(dir.join("test.raw"), b"a\r\nb\r\n");
    put(dir.join("file"), "edited");
    fs::remove_file(dir.join("link"))?;
    symlink("new", dir.join("link"))?;
    fs::set_permissions(dir.join("untracked"), fs::Permissions::from_mode(0o755))?;
    let tip = pair.sync(false)?.0;
    let repo = open(&pair.main.store)?;
    let tree = repo.find_commit(parse(&tip)?)?.tree()?;
    for (name, data, mode) in [
        ("test.raw", "a\r\nb\r\n", 0o100644),
        ("file", "edited", 0o100644),
        ("link", "new", 0o120000),
        ("untracked", "placed", 0o100755),
    ] {
        let entry = tree.get_path(&Path::new("alpha").join(name))?;
        assert_eq!(entry.filemode(), mode);
        assert_eq!(repo.find_blob(entry.id())?.content(), data.as_bytes());
    }
    assert_eq!(fs::read(dir.join(".git/index"))?, staged);
    assert!(!pair.worker.root.join(".git").exists());
    Ok(())
}

#[test]
fn snapshot_pins_change_detection_in_existing_stores() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let worker = side(dir.path(), "worker");
    let dev = worker.root.join("alpha");
    let config = worker.store.join("config");
    let dev_config = fs::read(dev.join(".git/config"))?;
    let file = dev.join("file");
    let mtime = fs::metadata(&file)?.modified()?;
    symlink("target", dev.join("link"))?;
    capture(&worker, false)?;

    // Simulate a store created before the overrides, with inherited settings.
    put(&config, "[core]\nbare = true\nfilemode = false\n");
    put(&file, "edit");
    fs::File::open(&file)?.set_modified(mtime)?;
    fs::set_permissions(dev.join("untracked"), fs::Permissions::from_mode(0o755))?;
    fs::remove_file(dev.join("link"))?;
    put(dev.join("link"), "target");
    let (tip, _) = capture(&worker, false)?;
    let repo = open(&worker.store)?;
    let tree = repo.find_commit(parse(&tip)?)?.tree()?;
    let entry = |path: &str| tree.get_path(Path::new(path));
    assert_eq!(
        repo.find_blob(entry("alpha/file")?.id())?.content(),
        b"edit"
    );
    assert_eq!(entry("alpha/untracked")?.filemode(), 0o100755);
    assert_eq!(entry("alpha/link")?.filemode(), 0o100644);

    // Only permissions change. A second capture must leave config untouched.
    fs::File::open(&config)?.set_modified(mtime)?;
    fs::set_permissions(&file, fs::Permissions::from_mode(0o000))?;
    let (tip, warnings) = capture(&worker, false)?;
    if fs::File::open(&file).is_err() {
        assert!(warnings.iter().any(|w| w.contains("alpha/file")));
        let tree = repo.find_commit(parse(&tip)?)?.tree()?;
        assert!(tree.get_path(Path::new("alpha/file")).is_err());
    }
    let local = git2::Config::open(&config)?;
    for key in ["core.trustctime", "core.filemode", "core.symlinks"] {
        assert!(local.get_bool(key)?);
    }
    assert_eq!(fs::metadata(config)?.modified()?, mtime);
    assert_eq!(fs::read(dev.join(".git/config"))?, dev_config);
    Ok(())
}

#[test]
fn cache_is_rebuildable_and_never_acknowledges_a_capture() -> Result<()> {
    let pair = Pair::new()?;
    let cache = pair.worker.store.join("index");
    let old = pair.public();
    fs::remove_file(&cache)?;
    assert_eq!(pair.sync(false)?.0, old);
    assert!(cache.is_file());
    put(&cache, "corrupt");
    assert_eq!(pair.sync(false)?.0, old);
    let lock = pair.worker.store.join(format!("{TIP}.lock"));
    put(&lock, "locked");
    put(pair.worker.root.join("alpha/file"), "first");
    assert!(capture(&pair.worker, false).is_err());
    assert_eq!(git(&pair.worker.store, &["rev-parse", TIP]), old);
    assert_eq!(git(&pair.worker.store, &["show", ":alpha/file"]), "first");
    fs::remove_file(lock)?;
    let pending = capture(&pair.worker, false)?.0;
    assert_ne!(pending, old);
    assert_eq!(pair.public(), old);
    put(pair.worker.root.join("beta/file"), "second");
    fs::remove_file(pair.worker.root.join(".lvk/local/note"))?;
    let tip = pair.sync(false)?.0;
    assert_eq!(
        git(&pair.main.store, &["show", &format!("{tip}:alpha/file")]),
        "first"
    );
    assert_eq!(
        git(&pair.main.store, &["show", &format!("{tip}:beta/file")]),
        "second"
    );
    assert!(
        !git(&pair.main.store, &["ls-tree", "-r", "--name-only", &tip]).contains(".lvk/local/note")
    );
    fs::remove_file(&cache)?;
    fs::create_dir(&cache)?;
    put(pair.worker.root.join("beta/file"), "third");
    assert!(pair.sync(false).is_err());
    assert_eq!(git(&pair.worker.store, &["rev-parse", TIP]), tip);
    assert_eq!(pair.public(), tip);
    Ok(())
}

#[test]
fn restore_cannot_write_or_delete_through_a_parent_symlink() -> Result<()> {
    let pair = Pair::new()?;
    put(pair.worker.root.join("alpha/nested/file"), "replacement");
    let tip = pair.sync(false)?.0;
    let mut dest = side(pair.dir.path(), "destination");
    dest.store = pair.main.store.clone();
    let repo = dest.root.join("alpha");
    let nested = repo.join("nested");
    put(nested.join("extra"), "keep");
    git(&repo, &["add", "nested/extra"]);
    let outside = pair.dir.path().join("outside");
    fs::rename(&nested, &outside)?;
    put(outside.join("file"), "original");
    symlink(&outside, &nested)?;
    assert!(restore(&dest, &tip).is_err());
    assert_eq!(fs::read(outside.join("extra"))?, b"keep");
    assert_eq!(fs::read(outside.join("file"))?, b"original");
    Ok(())
}

struct Mount(PathBuf);
impl Mount {
    fn new(args: &[&str], source: &Path, target: PathBuf) -> Result<Self> {
        fs::create_dir_all(&target)?;
        ensure!(
            Command::new("mount")
                .args(args)
                .arg(source)
                .arg(&target)
                .status()?
                .success()
        );
        Ok(Self(target))
    }
    fn tmpfs(target: PathBuf) -> Result<Self> {
        Self::new(
            &["-t", "tmpfs", "-o", "size=1m"],
            Path::new("tmpfs"),
            target,
        )
    }
    fn bind(source: &Path, target: PathBuf) -> Result<Self> {
        fs::create_dir_all(source)?;
        Self::new(&["--bind"], source, target)
    }
}
impl Drop for Mount {
    fn drop(&mut self) {
        assert!(
            Command::new("umount")
                .arg(&self.0)
                .status()
                .unwrap()
                .success()
        );
    }
}

#[test]
#[ignore = "requires mount privileges in a private Linux mount namespace"]
fn mounted_full_store_fails_capture_and_keeps_refs() -> Result<()> {
    let store = tempfile::tempdir()?;
    let _mount = Mount::tmpfs(store.path().join("limited"))?;
    let dir = tempfile::tempdir()?;
    let mut worker = side(dir.path(), "worker");
    worker.store = store.path().join("limited/sync.git");
    let pair = Pair::initial(dir, worker)?;
    let tip = pair.sync(false)?.0;
    let fill = store.path().join("limited/fill");
    assert_eq!(
        fs::write(&fill, vec![1; 2 << 20]).unwrap_err().kind(),
        std::io::ErrorKind::StorageFull
    );
    let error = capture(&pair.worker, false).unwrap_err();
    println!("full store: {error:?}");
    assert!(!rebuild_needed(&error));
    assert_eq!(git(&pair.worker.store, &["rev-parse", TIP]), tip);
    assert_eq!(pair.public(), tip);
    fs::remove_file(fill)?;
    assert_eq!(pair.sync(false)?.0, tip);
    Ok(())
}

#[test]
#[ignore = "requires mount privileges in a private Linux mount namespace"]
fn mounted_sources_follow_selection_but_restore_cannot_cross_mounts() -> Result<()> {
    let pair = Pair::new()?;
    let repo = pair.worker.root.join("alpha");
    let local = pair.worker.root.join(".lvk/local");
    let _development = Mount::bind(&pair.dir.path().join("development"), repo.join("bound"))?;
    let _local = Mount::bind(&pair.dir.path().join("local"), local.join("bound"))?;
    let _repo_fs = Mount::tmpfs(repo.join("memory"))?;
    let _local_fs = Mount::tmpfs(local.join("memory"))?;
    for dir in ["bound", "memory", "ordinary"] {
        put(repo.join(dir).join("tracked.env"), "tracked");
        put(repo.join(dir).join("ignored.env"), "private");
        put(repo.join(dir).join("new"), "untracked");
        put(local.join(dir).join("file.env"), "local");
        git(&repo, &["add", "-f", &format!("{dir}/tracked.env")]);
    }
    let tip = pair.sync(false)?.0;
    assert!(!pair.sync(false)?.1);
    let store = open(&pair.main.store)?;
    let tree = store.find_commit(parse(&tip)?)?.tree()?;
    for root in ["alpha", ".lvk/local"] {
        let id = |dir| tree.get_path(&Path::new(root).join(dir)).unwrap().id();
        assert_eq!(id("bound"), id("ordinary"));
        assert_eq!(id("memory"), id("ordinary"));
    }
    assert!(tree.get_path(Path::new("alpha/bound/ignored.env")).is_err());
    for name in [
        "alpha/bound/new",
        "alpha/bound/tracked.env",
        ".lvk/local/bound/file.env",
    ] {
        tree.get_path(Path::new(name))?;
    }

    let mut dest = side(pair.dir.path(), "destination");
    dest.store = pair.main.store.clone();
    let outside = pair.dir.path().join("outside");
    let _target = Mount::bind(&outside, dest.root.join("alpha/bound"))?;
    put(outside.join("new"), "untouched");
    let protected = || {
        let error = restore(&dest, &tip).unwrap_err();
        assert_eq!(
            error
                .downcast_ref::<std::io::Error>()
                .unwrap()
                .raw_os_error(),
            Some(libc::EXDEV)
        );
    };
    protected(); // replacement
    assert_eq!(fs::read(outside.join("new"))?, b"untouched");
    put(outside.join("extra"), "preserved");
    git(&dest.root.join("alpha"), &["add", "bound/extra"]);
    protected(); // deletion of a tracked destination-only file
    assert_eq!(fs::read(outside.join("extra"))?, b"preserved");
    Ok(())
}
