use super::*;

fn git(root: &Path, args: &[&str]) -> String {
    GitCli::new().git(root, args).unwrap().trim().to_string()
}

fn source(root: &Path, name: &str) -> Repository {
    let path = root.join(name);
    fs::create_dir_all(&path).unwrap();
    git(&path, &["init", "-b", "main"]);
    git(&path, &["config", "user.name", "author"]);
    git(&path, &["config", "user.email", "author@example.test"]);
    fs::write(path.join(".gitignore"), ".env.server\n").unwrap();
    fs::write(path.join("file"), name).unwrap();
    git(&path, &["add", "."]);
    git(&path, &["commit", "-m", "base"]);
    let start = git(&path, &["rev-parse", "HEAD"]);
    git(&path, &["checkout", "-b", "unrelated"]);
    git(&path, &["commit", "--allow-empty", "-m", "unrelated"]);
    git(&path, &["checkout", "-b", "vk/one", &start]);
    Repository {
        id: Uuid::new_v4(),
        worktree_name: name.into(),
        start,
    }
}

fn placement(repos: Vec<Repository>) -> Placement {
    Placement {
        workspace: Uuid::new_v4(),
        generation: 1,
        project: Some(Uuid::new_v4()),
        repos,
    }
}

fn prepare(
    main: &Path,
    p: &Placement,
    worker: &Worker,
    bundles: &Path,
    archive: &Path,
) -> Vec<bool> {
    pack(p, main, archive).unwrap();
    p.repos
        .iter()
        .map(|repo| {
            let have = worker.offer(repo).unwrap();
            let file = bundles.join(repo.id.to_string());
            bundle::create(&main.join(&repo.worktree_name), &repo.start, &have, &file).unwrap()
        })
        .collect()
}

#[tokio::test]
async fn shared_bare_masks_incomplete_main_identity_for_all_linked_worktrees() {
    let tmp = tempfile::tempdir().unwrap();
    let main = tmp.path().join("main");
    let worker = Worker {
        storage: tmp.path().join("worker"),
    };
    let mut p = placement(vec![source(&main, "alpha")]);
    let id = p.repos[0].id;
    let archive = tmp.path().join("initial.tar");
    let mut paths = vec![];
    for _ in 0..2 {
        p.workspace = Uuid::new_v4();
        prepare(&main, &p, &worker, tmp.path(), &archive);
        worker.place(&p, tmp.path(), &archive).await.unwrap();
        paths.push(worker.root(&p).join("alpha"));
    }
    let mut identity = GitIdentity::read(&main.join("alpha")).unwrap();
    worker.apply_git_identity(id, &identity).await.unwrap();
    for path in &paths {
        assert_eq!(GitIdentity::read(path).unwrap(), identity);
    }
    identity.email.clear();
    worker.apply_git_identity(id, &identity).await.unwrap();
    for path in &paths {
        assert_eq!(GitIdentity::read(path).unwrap(), GitIdentity::default());
    }
}

#[tokio::test]
async fn shared_bare_isolated_branches_initial_content_and_archive() {
    let tmp = tempfile::tempdir().unwrap();
    let main = tmp.path().join("main");
    let worker = Worker {
        storage: tmp.path().join("worker"),
    };
    let p = placement(vec![source(&main, "alpha"), source(&main, "beta-renamed")]);
    let alpha = &p.repos[0];
    let archive = tmp.path().join("initial.tar");
    let outside = tmp.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("sentinel"), "outside").unwrap();
    fs::write(main.join("AGENTS.md"), "instructions").unwrap();
    fs::write(main.join("not-in-archive"), "root").unwrap();
    fs::create_dir_all(main.join(".lvk/attachments")).unwrap();
    fs::create_dir_all(main.join(".lvk/local")).unwrap();
    fs::write(main.join(".lvk/attachments/example"), "attachment").unwrap();
    fs::write(main.join(".lvk/local/note"), "note").unwrap();
    symlink(&outside, main.join(".lvk/shared")).unwrap();
    symlink("../..//outside", main.join("alpha/link")).unwrap();
    let long_link = format!("..{}target", "/".repeat(120));
    symlink(&long_link, main.join("alpha/long-link")).unwrap();
    fs::write(main.join("alpha/.env.server"), "dummy").unwrap();
    fs::remove_file(main.join("beta-renamed/file")).unwrap();
    assert_eq!(
        prepare(&main, &p, &worker, tmp.path(), &archive),
        [true, true]
    );
    worker.place(&p, tmp.path(), &archive).await.unwrap();
    let root = worker.root(&p);
    let a = root.join("alpha");
    let bare = worker.bare(alpha.id);
    assert_eq!(
        fs::read_link(a.join("long-link")).unwrap().as_os_str(),
        long_link.as_str()
    );
    assert!(!worker.absent(&p).unwrap());
    assert_eq!(bundle::head(&a, &p.branch()).unwrap(), alpha.start);
    assert!(WorktreeManager::owned_worktree_or_absent(&bare, &a).unwrap());
    assert!(
        !fs::read_to_string(a.join(".git"))
            .unwrap()
            .contains(main.to_str().unwrap())
    );
    assert!(!bundle::healthy(
        &bare,
        &git(&main.join("alpha"), &["rev-parse", "unrelated"])
    ));
    assert!(!has_branch(&bare, "main").unwrap() && !has_branch(&bare, "unrelated").unwrap());
    for (rel, content) in [
        ("AGENTS.md", "instructions"),
        ("alpha/.env.server", "dummy"),
        (".lvk/attachments/example", "attachment"),
        (".lvk/local/note", "note"),
    ] {
        assert_eq!(fs::read_to_string(root.join(rel)).unwrap(), content);
    }
    assert_eq!(
        fs::read_link(a.join("link")).unwrap().as_os_str(),
        "../..//outside"
    );
    assert!(!root.join("not-in-archive").exists() && root.join("beta-renamed/file").exists());
    let cache = root.join(".lvk/shared/cache");
    assert!(cache.canonicalize().unwrap().starts_with(&worker.storage));
    fs::write(cache.join("worker-only"), "retained").unwrap();

    // A lost placement response cannot overwrite Worker files on retry.
    fs::write(a.join(".env.server"), "worker").unwrap();
    fs::write(a.join("file"), "one").unwrap();
    assert!(worker.place(&p, tmp.path(), &archive).await.is_err());
    assert_eq!(fs::read_to_string(a.join(".env.server")).unwrap(), "worker");

    let mut second = p.clone();
    second.workspace = Uuid::new_v4();
    second.repos.truncate(1);
    assert_eq!(
        prepare(&main, &second, &worker, tmp.path(), &archive),
        [false]
    );
    worker.place(&second, tmp.path(), &archive).await.unwrap();
    let second_root = worker.root(&second);
    let b = second_root.join("alpha");
    assert_eq!(bundle::head(&b, &second.branch()).unwrap(), alpha.start);
    assert_eq!(fs::read_to_string(a.join("file")).unwrap(), "one");
    assert_eq!(fs::read_to_string(b.join("file")).unwrap(), "alpha");
    fs::create_dir_all(worker.store(&p)).unwrap();
    worker.remove(&p).await.unwrap();
    assert!(worker.absent(&p).unwrap());
    assert!(!worker.store(&p).exists() && !root.exists());
    assert_eq!(
        fs::read_to_string(second_root.join(".lvk/shared/cache/worker-only")).unwrap(),
        "retained"
    );
    assert_eq!(
        fs::read_to_string(outside.join("sentinel")).unwrap(),
        "outside"
    );
    assert_eq!(bundle::head(&b, &second.branch()).unwrap(), alpha.start);
    worker.remove(&second).await.unwrap();
    assert_eq!(git(&bare, &["for-each-ref", "--format=%(refname)"]), CACHE);
    assert_eq!(worker.offer(alpha).unwrap(), vec![alpha.start.clone()]);
    assert_eq!(
        bundle::head(&main.join("alpha"), "vk/one").unwrap(),
        alpha.start
    );
}

#[tokio::test]
async fn incremental_placement_and_fallback_after_cache_loss() {
    let tmp = tempfile::tempdir().unwrap();
    let main = tmp.path().join("main");
    let worker = Worker {
        storage: tmp.path().join("worker"),
    };
    let mut p = placement(vec![source(&main, "a")]);
    let archive = tmp.path().join("initial.tar");
    prepare(&main, &p, &worker, tmp.path(), &archive);
    worker.place(&p, tmp.path(), &archive).await.unwrap();
    worker.remove(&p).await.unwrap();

    let path = main.join("a");
    let repo = &mut p.repos[0];
    let old = repo.start.clone();
    fs::write(path.join("file"), "changed").unwrap();
    git(&path, &["commit", "-am", "second"]);
    repo.start = git(&path, &["rev-parse", "HEAD"]);
    let file = tmp.path().join(repo.id.to_string());
    assert_eq!(prepare(&main, &p, &worker, tmp.path(), &archive), [true]);
    let empty = tmp.path().join("empty");
    fs::create_dir(&empty).unwrap();
    git(&empty, &["init", "--bare"]);
    assert!(bundle::import(&empty, &p.repos[0].start, &file).is_err());
    assert!(bundle::import(&empty, &old, &file).is_err());
    worker.place(&p, tmp.path(), &archive).await.unwrap();
    assert_eq!(
        bundle::head(&worker.root(&p).join("a"), &p.branch()).unwrap(),
        p.repos[0].start
    );
    worker.remove(&p).await.unwrap();

    // No surviving cache ref or objects after losing the shared bare.
    fs::remove_dir_all(worker.bare(p.repos[0].id)).unwrap();
    assert_eq!(prepare(&main, &p, &worker, tmp.path(), &archive), [true]);
    bundle::import(&empty, &p.repos[0].start, &file).unwrap();
    assert!(bundle::healthy(&empty, &old));
    worker.place(&p, tmp.path(), &archive).await.unwrap();
}

#[test]
fn archive_and_storage_refuse_foreign_destinations() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("workspace");
    let mut p = placement(vec![source(&root, "src")]);
    let archive = tmp.path().join("archive");
    let outside = tmp.path().join("outside");
    fs::create_dir(&outside).unwrap();
    symlink(&outside, root.join("src/dir")).unwrap();
    for name in [
        "src/.git/config",
        "src/dir/escape",
        ".lvk/shared/cache/user",
        "unexpected",
    ] {
        let mut tar = tar::Builder::new(File::create(&archive).unwrap());
        let mut header = tar::Header::new_gnu();
        header.set_size(3);
        header.set_mode(0o600);
        tar.append_data(&mut header, name, &b"bad"[..]).unwrap();
        tar.finish().unwrap();
        assert_eq!(
            unpack_extras(&p, &root, &archive).is_ok(),
            name == "src/dir/escape"
        );
        assert!(!outside.join("escape").exists());
        assert_eq!(
            bundle::head(&root.join("src"), "vk/one").unwrap(),
            p.repos[0].start
        );
    }
    p.repos[0].worktree_name = "../outside".into();
    assert!(pack(&p, &root, &archive).is_err());
}

#[tokio::test]
async fn collect_rewritten_history_preserving_main_target_and_index() {
    let tmp = tempfile::tempdir().unwrap();
    let main = tmp.path().join("main");
    let worker = Worker {
        storage: tmp.path().join("worker"),
    };
    let p = placement(vec![source(&main, "repo")]);
    let archive = tmp.path().join("initial.tar");
    prepare(&main, &p, &worker, tmp.path(), &archive);
    worker.place(&p, tmp.path(), &archive).await.unwrap();
    let src = worker.root(&p).join("repo");
    let dst = main.join("repo");
    let file = tmp.path().join("collect");
    let branch = "vk/one";
    git(&src, &["config", "user.name", "worker"]);
    git(&src, &["config", "user.email", "worker@example.test"]);
    fs::write(src.join("file"), "worker1").unwrap();
    git(&src, &["commit", "-am", "one"]);
    git(&dst, &["checkout", "main"]);
    fs::write(dst.join("file"), "uncommitted").unwrap();
    let collect = || {
        let tip = worker.heads(&p).unwrap()[&p.repos[0].id].clone();
        let have = bundle::offer(&dst, &["refs/heads/vk/one"], &tip).unwrap();
        if worker
            .development_bundle(&p, p.repos[0].id, &tip, &have, &file)
            .unwrap()
        {
            bundle::import(&dst, &tip, &file).unwrap();
        }
        assert!(bundle::accept_head(&dst, "main", &tip).is_err());
        bundle::accept_head(&dst, branch, &tip).unwrap();
        assert_eq!(tip, git(&dst, &["rev-parse", branch]));
        assert_eq!(
            git(&dst, &["write-tree"]),
            git(&dst, &["rev-parse", "main^{tree}"])
        );
        assert_eq!(fs::read_to_string(dst.join("file")).unwrap(), "uncommitted");
        assert_eq!(git(&dst, &["rev-parse", "main"]), p.repos[0].start);
        tip
    };
    let one = collect();
    fs::write(src.join("file"), "worker2").unwrap();
    git(&src, &["commit", "--amend", "-am", "two"]);
    let two = collect();
    assert_ne!(one, two);
    git(&src, &["reset", "--mixed", "HEAD~"]);
    assert_eq!(collect(), p.repos[0].start);

    // A surviving ref is insufficient when a reachable blob goes missing.
    let blob = git(&dst, &["rev-parse", "HEAD:file"]);
    fs::remove_file(dst.join(".git/objects").join(&blob[..2]).join(&blob[2..])).unwrap();
    assert!(!bundle::healthy(&dst, &p.repos[0].start));
    assert!(
        bundle::offer(&dst, &["refs/heads/vk/one"], &p.repos[0].start)
            .unwrap()
            .is_empty()
    );
    assert_eq!(collect(), p.repos[0].start);
}

#[tokio::test]
async fn concurrent_first_install_and_interrupted_archive_do_not_reset_a_peer() {
    let tmp = tempfile::tempdir().unwrap();
    let main = tmp.path().join("main");
    let worker = Worker {
        storage: tmp.path().join("worker"),
    };
    let p = placement(vec![source(&main, "repo")]);
    let mut q = p.clone();
    q.workspace = Uuid::new_v4();
    let archive = tmp.path().join("initial.tar");
    prepare(&main, &p, &worker, tmp.path(), &archive);
    let cut = tmp.path().join("cut.tar");
    let size = fs::copy(&archive, &cut).unwrap();
    File::options()
        .write(true)
        .open(&cut)
        .unwrap()
        .set_len(size - 1024)
        .unwrap();
    let (one, two) = tokio::join!(
        worker.place(&p, tmp.path(), &cut),
        worker.place(&q, tmp.path(), &archive)
    );
    assert!(one.is_err());
    two.unwrap();
    let other = worker.root(&q).join("repo/file");
    fs::write(&other, "keep").unwrap();
    let leftover = worker.root(&p).join("repo/partial");
    fs::write(&leftover, "partial archive").unwrap();
    let mut retry = p.clone();
    retry.generation += 1;
    worker.place(&retry, tmp.path(), &archive).await.unwrap();
    assert_eq!(fs::read_to_string(&leftover).unwrap(), "partial archive");
    assert!(!worker.root(&retry).join("repo/partial").exists());
    assert_eq!(fs::read_to_string(other).unwrap(), "keep");
    let (one, two) = tokio::join!(worker.remove(&p), worker.remove(&q));
    one.unwrap();
    two.unwrap();
    assert!(worker.absent(&p).unwrap() && worker.absent(&q).unwrap());
    assert_eq!(
        worker.heads(&retry).unwrap()[&p.repos[0].id],
        p.repos[0].start
    );
}

#[tokio::test]
async fn placement_refuses_foreign_root_and_branch() {
    let tmp = tempfile::tempdir().unwrap();
    let main = tmp.path().join("main");
    let worker = Worker {
        storage: tmp.path().join("worker"),
    };
    let p = placement(vec![source(&main, "repo")]);
    let archive = tmp.path().join("initial.tar");
    prepare(&main, &p, &worker, tmp.path(), &archive);
    let path = worker.root(&p).join("repo");
    fs::create_dir_all(&path).unwrap();
    let foreign = path.join("foreign");
    fs::write(&foreign, "keep").unwrap();
    assert!(worker.place(&p, tmp.path(), &archive).await.is_err());
    assert!(foreign.exists());
    fs::remove_dir_all(worker.root(&p)).unwrap();

    let bare = worker.bare(p.repos[0].id);
    fs::create_dir_all(&bare).unwrap();
    git(&bare, &["init", "--bare"]);
    let repo = &p.repos[0];
    bundle::import(&bare, &repo.start, &tmp.path().join(repo.id.to_string())).unwrap();
    git(&bare, &["branch", &p.branch(), &repo.start]);
    assert!(worker.place(&p, tmp.path(), &archive).await.is_err());
    assert!(worker.remove(&p).await.is_err());
    assert!(has_branch(&bare, &p.branch()).unwrap());
}

#[tokio::test]
async fn independent_base_refresh_and_move_overlay_before_copies() -> Result<()> {
    use git::workspace_snapshot as snapshot;
    let tmp = tempfile::tempdir()?;
    let main = tmp.path().join("main");
    let worker = Worker {
        storage: tmp.path().join("worker"),
    };
    let p = placement(vec![source(&main, "a")]);
    let repo = &p.repos[0];
    let path = main.join("a");
    let extras = tmp.path().join("extras");
    fs::create_dir_all(extras.join("a"))?;
    fs::write(extras.join("a/file"), "skip existing tracked")?;
    fs::write(extras.join("a/new"), "copy")?;
    let archive = tmp.path().join("extras.tar");
    pack(&p, &extras, &archive)?;
    let bundle = tmp.path().join(repo.id.to_string());
    bundle::create(&path, &repo.start, &[], &bundle)?;
    worker.place(&p, tmp.path(), &archive).await?;
    let checkout = worker.root(&p).join("a");
    assert_eq!(fs::read(checkout.join("file"))?, b"a");
    fs::write(checkout.join("new"), "uncommitted")?;
    fs::remove_file(checkout.join("file"))?;
    fs::write(worker.root(&p).join(".lvk/local/note"), "retain")?;
    let exported = tmp.path().join("move.bundle");
    let layout = worker.layout(&p)?;
    let (tip, _) = snapshot::capture(&layout, false)?;
    let tip = snapshot::move_bundle(&layout.store, &tip, &exported)?;
    let mut moved = p.clone();
    moved.generation += 1;
    bundle::exclude_checkout_files(&path, &repo.start, &extras.join("a"))?;
    assert!(!extras.join("a/file").exists());
    assert!(extras.join("a/new").exists());
    pack(&moved, &extras, &archive)?;
    worker
        .place_with_snapshot(&moved, tmp.path(), &archive, Some((&exported, &tip)))
        .await?;
    let destination = worker.root(&moved);
    assert_eq!(fs::read(destination.join("a/new"))?, b"uncommitted");
    assert!(!destination.join("a/file").exists());
    assert_eq!(fs::read(destination.join(".lvk/local/note"))?, b"retain");
    let mut refresh = repo.clone();
    refresh.start = git(&path, &["rev-parse", "unrelated"]);
    bundle::create(&path, &refresh.start, &worker.offer(&refresh)?, &bundle)?;
    worker.update_base(&p, &refresh, &bundle).await?;
    let bare = worker.bare(repo.id);
    assert_eq!(git(&bare, &["rev-parse", &p.base_ref()]), refresh.start);
    assert_eq!(git(&bare, &["rev-parse", &moved.base_ref()]), repo.start);
    assert_eq!(git(&checkout, &["rev-parse", "HEAD"]), repo.start);
    git(&checkout, &["checkout", "--detach"]);
    worker.remove(&p).await?;
    worker.remove(&p).await?;
    assert!(worker.absent(&p)? && !worker.absent(&moved)?);
    assert!(worker.store(&moved).exists());
    assert_eq!(git(&bare, &["rev-parse", &moved.base_ref()]), repo.start);
    Ok(())
}
