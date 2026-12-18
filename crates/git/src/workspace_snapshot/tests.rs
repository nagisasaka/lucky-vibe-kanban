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
        let have: Vec<_> = if rebuild {
            vec![]
        } else {
            published(&self.main.store)?.into_iter().collect()
        };
        let offered =
            bundle::create(&self.worker.store, &tip, &have, &file)?.then_some(file.as_path());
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
    let path = pair.worker.root.join("alpha/pipe");
    assert!(Command::new("mkfifo").arg(&path).status()?.success());
    let (_, warnings) = capture(&pair.worker, false)?;
    assert!(warnings.iter().any(|w| w.contains("alpha/pipe")));
    fs::remove_file(&path)?;
    put(&path, "file");
    assert!(pair.sync(false)?.1);
    Ok(())
}

#[test]
fn unreadable_paths_are_retried_from_the_worktree() -> Result<()> {
    let pair = Pair::new()?;
    let dir = pair.worker.root.join("alpha/hidden");
    let path = pair.worker.root.join("alpha/private");
    put(dir.join("child"), "nested");
    put(&path, "original");
    pair.sync(false)?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0))?;
    fs::set_permissions(&dir, fs::Permissions::from_mode(0))?;
    if fs::File::open(&path).is_ok() {
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
        return Ok(());
    }
    put(pair.worker.root.join("beta/available"), "still readable");
    let result = capture(&pair.worker, false);
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
    let (tip, warnings) = result?;
    for name in ["alpha/hidden", "alpha/private"] {
        assert!(warnings.iter().any(|warning| warning.contains(name)));
    }
    let paths = git(&pair.worker.store, &["ls-tree", "-r", "--name-only", &tip]);
    assert!(paths.contains("beta/available"));
    assert!(!paths.contains("alpha/hidden/child") && !paths.contains("alpha/private"));
    let (tip, warnings) = capture(&pair.worker, false)?;
    assert!(warnings.is_empty());
    assert_eq!(
        git(
            &pair.worker.store,
            &["show", &format!("{tip}:alpha/hidden/child")]
        ),
        "nested"
    );
    assert_eq!(
        git(
            &pair.worker.store,
            &["show", &format!("{tip}:alpha/private")]
        ),
        "original"
    );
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
    let (tip, _) = capture(&pair.worker, true)?;
    let partial = pair.dir.path().join("cut.bundle");
    put(&partial, b"invalid");
    assert!(publish(&pair.main, &tip, Some(&partial), true).is_err());
    assert_eq!(pair.public(), old);
    pair.sync(true)?;
    let blob = git(&pair.worker.store, &["rev-parse", "refs/lvk/tip:beta/file"]);
    let path = pair
        .worker
        .store
        .join("objects")
        .join(&blob[..2])
        .join(&blob[2..]);
    fs::remove_file(&path)?;
    put(&path, "broken");
    assert!(capture(&pair.worker, false).is_err());
    pair.sync(true)?;
    fs::remove_file(pair.worker.store.join(TIP))?;
    assert!(capture(&pair.worker, false).is_err());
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
