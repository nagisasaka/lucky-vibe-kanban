use db::models::integration::{IntegrationPayload, IntegrationSelection, IntegrationSource};

use super::{super::support, *};

fn fixture() -> anyhow::Result<(tempfile::TempDir, IntegrationRun)> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    for args in [
        vec!["init", "-b", "candidate"],
        vec!["config", "commit.gpgSign", "false"],
        vec!["config", "user.name", "Fixture"],
        vec!["config", "user.email", "fixture@example.invalid"],
    ] {
        support::git(root, &args)?;
    }
    std::fs::write(root.join("code"), "adopted code")?;
    std::fs::write(root.join(".gitignore"), "docs/changes/\n")?;
    support::git(root, &["add", "."])?;
    support::git(root, &["commit", "-m", "source"])?;
    let head = support::git(root, &["rev-parse", "HEAD"])?;
    let issue_id = Uuid::new_v4();
    let snapshot = IntegrationIssueSnapshot {
        issue_id,
        simple_id: "LOCAL-399".into(),
        title: "Intent: \"keep\"\nthis".into(),
        version_id: Uuid::new_v4(),
        version_revision: 7,
        body: "## 人間の意図\n原文を残す。\n\n進行メモも原文。\n".into(),
        acceptance_criteria: None,
        acceptance_result: None,
        frozen_at: "2026-11-16T23:59:59+00:00".into(),
    };
    let run = IntegrationRun {
        id: Uuid::new_v4(),
        request_key: "archive-fixture".into(),
        project_id: Uuid::new_v4(),
        repository_id: Uuid::new_v4(),
        storage_identity: root.display().to_string(),
        target_ref: "refs/heads/main".into(),
        status: "integrating".into(),
        workspace_id: None,
        session_id: None,
        agent_run_id: None,
        payload: sqlx::types::Json(IntegrationPayload {
            issue_archive_enabled: true,
            observed_target: head.clone(),
            sources: vec![IntegrationSource {
                selection: IntegrationSelection {
                    card_id: issue_id,
                    workspace_id: Uuid::new_v4(),
                    expected_commit: head.clone(),
                },
                branch: "source".into(),
                commit: head,
                title: snapshot.title.clone(),
                description: Some("compatibility field is not the archive source".into()),
                issue_snapshot: Some(snapshot),
                retry_context: Some("DO NOT ARCHIVE: retry context".into()),
                status_id: Uuid::new_v4(),
                requirements_revision: 1,
                event_ids: vec![],
                related_workspaces: vec![],
                done_result: None,
            }],
            ..Default::default()
        }),
        cancel_requested: false,
        error: None,
        created_at: String::new(),
        updated_at: String::new(),
    };
    Ok((dir, run))
}

fn archives(root: &Path, commit: &str) -> anyhow::Result<BTreeMap<String, git2::Oid>> {
    let repo = git2::Repository::open(root)?;
    let tree = repo.find_commit(git2::Oid::from_str(commit)?)?.tree()?;
    let dir = repo.find_tree(tree.get_path(Path::new("docs/changes"))?.id())?;
    Ok(dir
        .iter()
        .map(|e| (e.name().unwrap().to_owned(), e.id()))
        .collect())
}

#[test]
fn archive_projects_onto_wiki_without_touching_writer_and_replays_receipt() -> anyhow::Result<()> {
    let (dir, mut run) = fixture()?;
    let root = dir.path();
    let git = git::GitService::new();
    let base = run.payload.observed_target.clone();
    let request = Uuid::new_v4();
    std::fs::create_dir(root.join("openwiki"))?;
    std::fs::write(root.join("openwiki/index.md"), "published Wiki")?;
    std::fs::write(root.join("openwiki/INSTRUCTIONS.md"), "private setup")?;
    std::fs::write(root.join("AGENTS.md"), "private setup")?;
    support::git(root, &["add", "."])?;
    support::git(root, &["commit", "-m", "worker"])?;
    let writer = support::git(root, &["rev-parse", "HEAD"])?;
    let parent = git.project_wiki_commit(root, &base, Some(&writer), "wiki")?;
    assert_ne!(parent, writer);
    assert_ne!(parent, base);
    let (path, content) = document(
        run.payload.sources[0].issue_snapshot.as_ref().unwrap(),
        &Projection::new(&run),
    )?;
    // Unrelated staged, dirty and ignored worker files remain private.
    std::fs::write(root.join("code"), "unrelated staged")?;
    support::git(root, &["add", "code"])?;
    std::fs::write(root.join("code"), "unrelated dirty")?;
    std::fs::create_dir_all(root.join("docs/changes"))?;
    std::fs::write(root.join(&path), "ignored worker file")?;
    let index = std::fs::read(root.join(".git/index"))?;
    let refs = support::git(root, &["show-ref"])?;
    let commit = project(&git, &mut run, root, request, &parent)?;
    let repo = git2::Repository::open(root)?;
    let object = repo.find_commit(git2::Oid::from_str(&commit)?)?;
    assert_eq!(object.parent_count(), 1);
    assert_eq!(object.parent_id(0)?.to_string(), parent);
    let tree = object.tree()?;
    let entry = tree.get_path(Path::new(&path))?;
    assert_eq!(entry.filemode(), 0o100644);
    assert_eq!(repo.find_blob(entry.id())?.content(), content.as_bytes());
    assert_eq!(
        support::git(root, &["diff", "--name-only", &parent, &commit])?,
        path
    );
    assert_eq!(
        support::git(root, &["show", &format!("{commit}:openwiki/index.md")])?,
        "published Wiki"
    );
    assert!(tree.get_path(Path::new("AGENTS.md")).is_err());
    assert!(
        tree.get_path(Path::new("openwiki/INSTRUCTIONS.md"))
            .is_err()
    );
    assert!(path.starts_with("docs/changes/2026-11-16-LOCAL-399-"));
    assert!(!content.contains("DO NOT ARCHIVE"));
    assert!(!content.contains("compatibility field"));
    assert!(content.ends_with(&run.payload.sources[0].issue_snapshot.as_ref().unwrap().body));
    let log = object.message().unwrap();
    assert!(log.contains("LVK-Issue: LOCAL-399"));
    assert!(log.contains(&format!(
        "LVK-Issue-UUID: {}",
        run.payload.sources[0].selection.card_id
    )));
    run = serde_json::from_str(&serde_json::to_string(&run)?)?;
    let receipt = run.payload.archive_publication.as_ref().unwrap();
    assert_eq!(receipt.request_id, request);
    assert_eq!(receipt.parent_commit, parent);
    assert_eq!(receipt.tree, Some(object.tree_id().to_string()));
    assert_eq!(receipt.commit.as_deref(), Some(commit.as_str()));
    assert_eq!(project(&git, &mut run, root, request, &parent)?, commit);
    assert!(project(&git, &mut run, root, request, &writer).is_err());
    assert!(project(&git, &mut run, root, Uuid::new_v4(), &parent).is_err());
    assert_eq!(std::fs::read(root.join(".git/index"))?, index);
    assert_eq!(support::git(root, &["show-ref"])?, refs);
    assert_eq!(support::git(root, &["rev-parse", "HEAD"])?, writer);
    assert_eq!(
        std::fs::read_to_string(root.join("code"))?,
        "unrelated dirty"
    );
    assert_eq!(
        std::fs::read_to_string(root.join(path))?,
        "ignored worker file"
    );
    Ok(())
}

#[test]
fn archive_off_wrong_selection_and_tracked_collision() -> anyhow::Result<()> {
    let (dir, mut run) = fixture()?;
    let root = dir.path();
    let git = git::GitService::new();
    let parent = run.payload.observed_target.clone();
    run.payload.issue_archive_enabled = false;
    assert_eq!(
        project(&git, &mut run, root, Uuid::new_v4(), &parent)?,
        parent
    );
    assert!(run.payload.archive_publication.is_none());
    assert!(!root.join("docs").exists());
    run.payload.issue_archive_enabled = true;
    let original_id = run.payload.sources[0].selection.card_id;
    run.payload.sources[0].selection.card_id = Uuid::new_v4();
    assert!(project(&git, &mut run, root, Uuid::new_v4(), &parent).is_err());
    run.payload.sources[0].selection.card_id = original_id;
    let duplicate = run.payload.sources[0].clone();
    run.payload.sources.push(duplicate);
    assert!(project(&git, &mut run, root, Uuid::new_v4(), &parent).is_err());
    run.payload.sources.pop();
    let (path, _) = document(
        run.payload.sources[0].issue_snapshot.as_ref().unwrap(),
        &Projection::new(&run),
    )?;
    std::fs::create_dir_all(root.join("docs/changes"))?;
    std::fs::write(root.join(&path), "existing content")?;
    support::git(root, &["add", "-f", "--", &path])?;
    support::git(root, &["commit", "-m", "user file"])?;
    let parent = support::git(root, &["rev-parse", "HEAD"])?;
    assert!(project(&git, &mut run, root, Uuid::new_v4(), &parent).is_err());
    assert!(run.payload.archive_publication.is_none());
    assert_eq!(
        std::fs::read_to_string(root.join(&path))?,
        "existing content"
    );
    assert_eq!(support::git(root, &["rev-parse", "HEAD"])?, parent);
    Ok(())
}

#[cfg(unix)]
#[test]
fn archive_refuses_committed_symlink_ancestors() -> anyhow::Result<()> {
    for path in ["docs", "docs/changes"] {
        let (dir, mut run) = fixture()?;
        let root = dir.path();
        let outside = tempfile::tempdir()?;
        std::fs::create_dir_all(root.join(path).parent().unwrap())?;
        std::os::unix::fs::symlink(outside.path(), root.join(path))?;
        support::git(root, &["add", "-f", "--", path])?;
        support::git(root, &["commit", "-m", "user symlink"])?;
        let parent = support::git(root, &["rev-parse", "HEAD"])?;
        assert!(
            project(
                &git::GitService::new(),
                &mut run,
                root,
                Uuid::new_v4(),
                &parent
            )
            .is_err()
        );
        assert!(run.payload.archive_publication.is_none());
        assert_eq!(std::fs::read_dir(outside.path())?.count(), 0);
        assert_eq!(support::git(root, &["rev-parse", "HEAD"])?, parent);
    }
    Ok(())
}

#[test]
fn archive_multiple_issues_once_and_skip_unchanged() -> anyhow::Result<()> {
    let (dir, mut run) = fixture()?;
    let root = dir.path();
    let mut second = run.payload.sources[0].clone();
    second.selection.card_id = Uuid::new_v4();
    let snapshot = second.issue_snapshot.as_mut().unwrap();
    snapshot.issue_id = second.selection.card_id;
    snapshot.simple_id = "LOCAL-400".into();
    // The UTC day, not the local offset or the retry wall clock, names the file.
    snapshot.frozen_at = "2026-11-17T00:30:00+01:00".into();
    run.payload.sources.push(second);
    let parent = run.payload.observed_target.clone();
    let commit = project(
        &git::GitService::new(),
        &mut run,
        root,
        Uuid::new_v4(),
        &parent,
    )?;
    let files = planned_documents(&run, &git2::Repository::open(root)?, &parent)?;
    assert_eq!(files.len(), 2);
    assert!(
        files
            .keys()
            .all(|p| p.starts_with("docs/changes/2026-11-16-"))
    );
    let trailers = support::git(root, &["log", "-1", "--format=%B", &commit])?;
    assert!(trailers.contains("LVK-Issue: LOCAL-399"));
    assert!(trailers.contains("LVK-Issue: LOCAL-400"));
    assert_eq!(support::git(root, &["rev-list", "--count", &commit])?, "2");
    // A new Integration/day with unchanged bodies reuses the existing archives.
    run.payload.archive_publication = None;
    for source in &mut run.payload.sources {
        source.issue_snapshot.as_mut().unwrap().frozen_at = "2026-11-18T00:00:00Z".into();
    }
    assert!(
        project(
            &git::GitService::new(),
            &mut run,
            root,
            Uuid::new_v4(),
            &commit
        )? == commit
    );
    assert_eq!(archives(root, &commit)?.len(), 2);
    assert_eq!(support::git(root, &["rev-parse", "HEAD"])?, parent);
    // One unchanged Issue and one changed Issue share a single projection.
    run.payload.archive_publication = None;
    run.payload.sources[1]
        .issue_snapshot
        .as_mut()
        .unwrap()
        .body
        .push_str("updated");
    let updated = project(
        &git::GitService::new(),
        &mut run,
        root,
        Uuid::new_v4(),
        &commit,
    )?;
    assert_ne!(updated, commit);
    assert_eq!(archives(root, &updated)?.len(), 3);
    Ok(())
}

#[test]
fn archive_multiple_issues_and_one_archive_per_issue() -> anyhow::Result<()> {
    let (dir, mut run) = fixture()?;
    let mut second = run.payload.sources[0].clone();
    second.selection.card_id = Uuid::new_v4();
    second.issue_snapshot.as_mut().unwrap().issue_id = second.selection.card_id;
    // Same instance-local display number, different UUID: no filename collision.
    run.payload.sources.push(second);
    let parent = run.payload.observed_target.clone();
    let commit = project(
        &git::GitService::new(),
        &mut run,
        dir.path(),
        Uuid::new_v4(),
        &parent,
    )?;
    assert_eq!(archives(dir.path(), &commit)?.len(), 2);
    let log = support::git(dir.path(), &["log", "-1", "--format=%B", &commit])?;
    assert_eq!(log.matches("LVK-Issue: LOCAL-399").count(), 2);
    assert_eq!(log.matches("LVK-Issue-UUID:").count(), 2);
    // A separate admission of unchanged bodies needs no new commit.
    run.payload.archive_publication = None;
    for source in &mut run.payload.sources {
        source.issue_snapshot.as_mut().unwrap().frozen_at = "2026-11-17T00:00:01Z".into();
    }
    assert!(
        project(
            &git::GitService::new(),
            &mut run,
            dir.path(),
            Uuid::new_v4(),
            &commit
        )? == commit
    );
    assert_eq!(archives(dir.path(), &commit)?.len(), 2);
    assert_eq!(support::git(dir.path(), &["rev-parse", "HEAD"])?, parent);
    Ok(())
}

#[test]
fn archive_signing_failure_leaves_writer_and_receipt_untouched() -> anyhow::Result<()> {
    let (dir, mut run) = fixture()?;
    let root = dir.path();
    let parent = run.payload.observed_target.clone();
    let git = git::GitService::new();
    support::git(root, &["config", "commit.gpgSign", "true"])?;
    support::git(root, &["config", "gpg.format", "ssh"])?;
    support::git(root, &["config", "user.signingKey", "missing-key"])?;
    let index = std::fs::read(root.join(".git/index"))?;
    let request = Uuid::new_v4();
    assert!(project(&git, &mut run, root, request, &parent).is_err());
    assert_eq!(std::fs::read(root.join(".git/index"))?, index);
    assert!(run.payload.archive_publication.is_none());
    assert!(!root.join("docs").exists());
    assert_eq!(support::git(root, &["rev-parse", "HEAD"])?, parent);
    support::git(root, &["config", "commit.gpgSign", "false"])?;
    let commit = project(&git, &mut run, root, request, &parent)?;
    assert_ne!(commit, parent);
    assert_eq!(support::git(root, &["rev-list", "--count", &commit])?, "2");
    Ok(())
}

#[test]
fn archive_headings_survive_unclosed_fences_in_preceding_fields() {
    use pulldown_cmark::{Event, Parser, Tag};

    let mut snapshot = IntegrationIssueSnapshot {
        issue_id: Uuid::new_v4(),
        version_id: Uuid::new_v4(),
        version_revision: 0,
        simple_id: "LOCAL-1".into(),
        title: "Code example".into(),
        body: "本文\n\n````rust\nexample();\n```".into(),
        acceptance_criteria: Some("条件\n\n~~~text\nexpected".into()),
        acceptance_result: Some("根拠".into()),
        frozen_at: "2026-12-03T00:00:00Z".into(),
    };
    let projection = Projection {
        origin: None,
        paths: GitRecordPaths::default(),
    };
    let document = projection.issue_body(&snapshot);
    let headings: Vec<_> = Parser::new(&document)
        .into_offset_iter()
        .filter_map(|(event, range)| {
            matches!(event, Event::Start(Tag::Heading { .. }))
                .then(|| document[range].trim().to_owned())
        })
        .collect();
    assert_eq!(headings, ["## Acceptance Criteria", "## Acceptance Result"]);
    assert!(document.starts_with(&snapshot.body));
    assert!(document.contains(snapshot.acceptance_criteria.as_deref().unwrap()));

    snapshot.body = "```text\nclosed\n```".into();
    snapshot.acceptance_criteria = Some("conditions".into());
    assert_eq!(
        projection.issue_body(&snapshot),
        "```text\nclosed\n```\n\n## Acceptance Criteria\n\nconditions\n\n## Acceptance Result\n\n根拠"
    );
}

#[test]
fn archive_headings_survive_unclosed_html_blocks_in_preceding_fields() {
    use pulldown_cmark::{Event, Parser, Tag};

    let mut snapshot = IntegrationIssueSnapshot {
        issue_id: Uuid::new_v4(),
        version_id: Uuid::new_v4(),
        version_revision: 0,
        simple_id: "LOCAL-1".into(),
        title: "HTML examples".into(),
        body: String::new(),
        acceptance_criteria: None,
        acceptance_result: Some("検証結果".into()),
        frozen_at: "2026-12-03T00:00:00Z".into(),
    };
    let projection = Projection::default();
    for html in [
        "<!-- 作業メモ",
        "<?processing instruction",
        "<![CDATA[raw",
        "<!DECLARATION",
        "<PRE class=example>plain text",
        "<script>example",
        "<style>example",
        "<textarea>example",
    ] {
        snapshot.body = format!("本文\n\n{html}");
        snapshot.acceptance_criteria = Some(format!("条件\n\n{html}"));
        let document = projection.issue_body(&snapshot);
        let headings: Vec<_> = Parser::new(&document)
            .into_offset_iter()
            .filter_map(|(event, range)| {
                matches!(event, Event::Start(Tag::Heading { .. }))
                    .then(|| document[range].trim().to_owned())
            })
            .collect();
        assert_eq!(
            headings,
            ["## Acceptance Criteria", "## Acceptance Result"],
            "{html}"
        );
        assert!(document.starts_with(&snapshot.body));
        assert!(document.contains(snapshot.acceptance_criteria.as_deref().unwrap()));
        assert!(document.ends_with("検証結果"));
    }

    snapshot.body = "<!-- completed -->\n\n<div>block".into();
    snapshot.acceptance_criteria = Some("条件".into());
    assert_eq!(
        projection.issue_body(&snapshot),
        "<!-- completed -->\n\n<div>block\n\n## Acceptance Criteria\n\n条件\n\n## Acceptance Result\n\n検証結果"
    );
}

#[test]
fn archive_date_uses_frozen_utc_day() {
    let snapshot = IntegrationIssueSnapshot {
        issue_id: Uuid::new_v4(),
        simple_id: "LOCAL-399".into(),
        title: "UTC day".into(),
        version_id: Uuid::new_v4(),
        version_revision: 0,
        body: String::new(),
        acceptance_criteria: None,
        acceptance_result: None,
        frozen_at: "2026-11-17T00:30:00+01:00".into(),
    };
    assert!(
        document(&snapshot, &Projection::default())
            .unwrap()
            .0
            .starts_with("docs/changes/2026-11-16-")
    );
    // Rendering has no current-time or settings input, including after midnight.
    assert_eq!(
        document(&snapshot, &Projection::default()).unwrap(),
        document(
            &serde_json::from_str(&serde_json::to_string(&snapshot).unwrap()).unwrap(),
            &Projection::default()
        )
        .unwrap()
    );
}

#[test]
fn archive_body_mentions_do_not_claim_another_issue_identity() -> anyhow::Result<()> {
    let (dir, mut run) = fixture()?;
    let first = run.payload.sources[0].selection.card_id;
    let second = Uuid::new_v4();
    run.payload.sources[0].issue_snapshot.as_mut().unwrap().body =
        format!("Example only:\nissue_id: {second}\n");
    let parent = run.payload.observed_target.clone();
    let commit = project(
        &git::GitService::new(),
        &mut run,
        dir.path(),
        Uuid::new_v4(),
        &parent,
    )?;
    run.payload.archive_publication = None;
    run.payload.sources[0].selection.card_id = second;
    let snapshot = run.payload.sources[0].issue_snapshot.as_mut().unwrap();
    snapshot.issue_id = second;
    snapshot.body = format!("References first Issue {first}");
    let second_commit = project(
        &git::GitService::new(),
        &mut run,
        dir.path(),
        Uuid::new_v4(),
        &commit,
    )?;
    assert_ne!(second_commit, commit);
    assert_eq!(archives(dir.path(), &second_commit)?.len(), 2);
    Ok(())
}

#[test]
fn archive_remerge_latest_body_same_day_revert_and_metadata() -> anyhow::Result<()> {
    let (dir, mut run) = fixture()?;
    let root = dir.path();
    let git = git::GitService::new();
    let mut parent = run.payload.observed_target.clone();
    let original = run.payload.sources[0]
        .issue_snapshot
        .as_ref()
        .unwrap()
        .body
        .clone();
    let mut preserved = BTreeMap::new();
    for (body, count) in [
        (original.clone(), 1),
        (original.clone(), 1),
        ("updated\n".into(), 2),
        (original, 3),
    ] {
        run.id = Uuid::new_v4();
        run.payload.archive_publication = None;
        let snapshot = run.payload.sources[0].issue_snapshot.as_mut().unwrap();
        snapshot.body = body;
        snapshot.title.push_str(" changed metadata");
        snapshot.version_id = Uuid::new_v4();
        snapshot.version_revision += 1;
        let commit = project(&git, &mut run, root, Uuid::new_v4(), &parent)?;
        let files = archives(root, &commit)?;
        assert_eq!(files.len(), count);
        for (path, oid) in files {
            if let Some(old) = preserved.insert(path, oid) {
                assert_eq!(old, oid);
            }
        }
        parent = commit;
    }
    assert_eq!(support::git(root, &["rev-list", "--count", &parent])?, "4");
    Ok(())
}

#[test]
fn archive_quoted_uuid_and_unchanged_blob_are_verified() -> anyhow::Result<()> {
    let (dir, mut run) = fixture()?;
    let root = dir.path();
    let snapshot = run.payload.sources[0].issue_snapshot.as_ref().unwrap();
    let (path, content) = document(snapshot, &Projection::default())?;
    let content = content.replace(
        &format!("issue_id: {}", snapshot.issue_id),
        &format!("issue_id: '{}'", snapshot.issue_id),
    );
    std::fs::create_dir_all(root.join("docs/changes"))?;
    std::fs::write(root.join(&path), content)?;
    support::git(root, &["add", "-f", "--", &path])?;
    support::git(root, &["commit", "-m", "legacy archive"])?;
    let parent = support::git(root, &["rev-parse", "HEAD"])?;
    let commit = project(
        &git::GitService::new(),
        &mut run,
        root,
        Uuid::new_v4(),
        &parent,
    )?;
    assert_eq!(commit, parent);
    assert_eq!(archives(root, &commit)?, archives(root, &parent)?);
    Ok(())
}

#[test]
fn archive_changed_body_refuses_tracked_revision_path_collision() -> anyhow::Result<()> {
    let (dir, mut run) = fixture()?;
    let root = dir.path();
    let git = git::GitService::new();
    let parent = run.payload.observed_target.clone();
    let first = project(&git, &mut run, root, Uuid::new_v4(), &parent)?;
    support::git(root, &["merge", "--ff-only", &first])?;
    run.id = Uuid::new_v4();
    run.payload.archive_publication = None;
    let snapshot = run.payload.sources[0].issue_snapshot.as_mut().unwrap();
    snapshot.body = "changed body".into();
    let (path, _) = document(snapshot, &Projection::default())?;
    let path = format!("{}-{}.md", path.trim_end_matches(".md"), run.id);
    std::fs::write(root.join(&path), "tracked collision")?;
    support::git(root, &["add", "-f", "--", &path])?;
    support::git(root, &["commit", "-m", "collision"])?;
    let parent = support::git(root, &["rev-parse", "HEAD"])?;
    assert!(project(&git, &mut run, root, Uuid::new_v4(), &parent).is_err());
    assert_eq!(
        std::fs::read_to_string(root.join(path))?,
        "tracked collision"
    );
    assert_eq!(support::git(root, &["rev-parse", "HEAD"])?, parent);
    Ok(())
}

#[test]
fn archive_latest_follows_history_through_merge() -> anyhow::Result<()> {
    let (dir, mut run) = fixture()?;
    let root = dir.path();
    let git = git::GitService::new();
    let base = run.payload.observed_target.clone();
    let first = project(&git, &mut run, root, Uuid::new_v4(), &base)?;
    run.payload.archive_publication = None;
    run.payload.sources[0].issue_snapshot.as_mut().unwrap().body = "latest intent".into();
    let latest = project(&git, &mut run, root, Uuid::new_v4(), &first)?;
    support::git(root, &["checkout", "-b", "other-target", &base])?;
    std::fs::write(root.join("other-code"), "independent change")?;
    support::git(root, &["add", "other-code"])?;
    support::git(root, &["commit", "-m", "other target"])?;
    support::git(root, &["merge", "--no-edit", &latest])?;
    let merged = support::git(root, &["rev-parse", "HEAD"])?;
    run.payload.archive_publication = None;
    let result = project(&git, &mut run, root, Uuid::new_v4(), &merged)?;
    assert_eq!(result, merged);
    assert_eq!(archives(root, &merged)?.len(), 2);
    Ok(())
}

#[test]
fn archive_unchanged_still_refuses_git_conflict() -> anyhow::Result<()> {
    let (dir, mut run) = fixture()?;
    let root = dir.path();
    let git = git::GitService::new();
    let base = run.payload.observed_target.clone();
    let commit = project(&git, &mut run, root, Uuid::new_v4(), &base)?;
    support::git(root, &["merge", "--ff-only", &commit])?;
    support::git(root, &["checkout", "-b", "conflicting"])?;
    std::fs::write(root.join("code"), "branch change")?;
    support::git(root, &["commit", "-am", "branch"])?;
    support::git(root, &["checkout", "candidate"])?;
    std::fs::write(root.join("code"), "candidate change")?;
    support::git(root, &["commit", "-am", "candidate"])?;
    let parent = support::git(root, &["rev-parse", "HEAD"])?;
    assert!(support::git(root, &["merge", "--no-edit", "conflicting"]).is_err());
    run.payload.archive_publication = None;
    assert!(project(&git, &mut run, root, Uuid::new_v4(), &parent).is_err());
    assert!(git2::Repository::open(root)?.index()?.has_conflicts());
    assert_eq!(support::git(root, &["rev-parse", "HEAD"])?, parent);
    Ok(())
}

#[test]
fn archive_projects_only_git_blob_with_frozen_origin_and_repository_roots() -> anyhow::Result<()> {
    let (dir, mut run) = fixture()?;
    let peer = Uuid::new_v4();
    run.payload.issue_archive_repository_roots = [
        (run.repository_id, "/dummy/repos/repo".into()),
        (peer, "/dummy/repos/repo/nested".into()),
    ]
    .into();
    let title = "Intent for /dummy/repos/repo/src/main.rs";
    let original = "## Intent
/dummy/repos/repo/src/main.rs `/dummy/repos/repo/src/lib.rs`
[**/dummy/repos/repo/docs/guide.md**](https://outside.test/hidden) ![alt](https://lvk.example.test/embed)
[ref][r]

[r]: https://outside.test/ref

```sh
cd /dummy/repos/repo
cat /dummy/repos/repo/nested/README.md
```

/dummy/runtime/old/repo/untouched /dummy/repos/repo-other/file
https://lvk.example.test/issue/1 <https://outside.test/dummy/repos/repo/visible>
";
    let snapshot = run.payload.sources[0].issue_snapshot.as_mut().unwrap();
    snapshot.title = title.into();
    snapshot.body = original.into();
    let criteria = "Check /dummy/repos/repo/tests/case.rs";
    let result = "See https://lvk.example.test/review and `/dummy/repos/repo/src/lib.rs`.";
    snapshot.acceptance_criteria = Some(criteria.into());
    snapshot.acceptance_result = Some(result.into());
    run.payload.issue_archive_public_origin = public_origin(Some("https://lvk.example.test/base"));
    let parent = run.payload.observed_target.clone();
    let git = git::GitService::new();
    let commit = project(&git, &mut run, dir.path(), Uuid::new_v4(), &parent)?;
    let snapshot = run.payload.sources[0].issue_snapshot.as_ref().unwrap();
    let (path, expected) = document(snapshot, &Projection::new(&run))?;
    let repo = git2::Repository::open(dir.path())?;
    let tree = repo.find_commit(git2::Oid::from_str(&commit)?)?.tree()?;
    let entry = tree.get_path(Path::new(&path))?;
    let blob = repo.find_blob(entry.id())?;
    assert_eq!(blob.content(), expected.as_bytes());
    assert!(expected.contains("title: \"Intent for src/main.rs\""));
    assert!(expected.contains("src/main.rs `src/lib.rs`"));
    assert!(expected.contains("**docs/guide.md** alt"));
    assert!(expected.contains(&format!("```sh\ncd .\ncat [repo:{peer}]/README.md\n```")));
    assert!(expected.contains("/dummy/runtime/old/repo/untouched /dummy/repos/repo-other/file"));
    assert!(expected.contains("LVK 内部リンク <https://outside.test/dummy/repos/repo/visible>\n"));
    assert!(expected.contains("## Acceptance Criteria\n\nCheck tests/case.rs"));
    assert!(expected.ends_with("## Acceptance Result\n\nSee LVK 内部リンク and `src/lib.rs`."));
    assert!(!expected.contains("lvk.example.test"));
    assert!(!expected.contains("outside.test/hidden"));
    assert!(!expected.contains("outside.test/ref"));
    assert_eq!(snapshot.body, original);
    assert_eq!(snapshot.title, title);
    assert_eq!(snapshot.acceptance_criteria.as_deref(), Some(criteria));
    assert_eq!(snapshot.acceptance_result.as_deref(), Some(result));
    // The dummy roots never existed on disk. Recovery uses the admitted payload.
    run = serde_json::from_str(&serde_json::to_string(&run)?)?;
    let request = run.payload.archive_publication.as_ref().unwrap().request_id;
    assert_eq!(
        project(&git, &mut run, dir.path(), request, &parent)?,
        commit
    );
    assert_eq!(
        run.payload.sources[0].issue_snapshot.as_ref().unwrap().body,
        original
    );
    Ok(())
}

#[test]
fn archive_legacy_projection_equivalence_preserves_blobs_and_changed_body_appends()
-> anyhow::Result<()> {
    let (dir, mut run) = fixture()?;
    let root = dir.path();
    let git = git::GitService::new();
    let legacy = "[目的](https://lvk.example.test/old)\nhttps://lvk.example.test/issue/1\n/dummy/repo/src/main.rs\n";
    let snapshot = run.payload.sources[0].issue_snapshot.as_mut().unwrap();
    snapshot.body = legacy.into();
    let (path, content) = document(snapshot, &Projection::default())?;
    // Model an actual pre-projection archive, including its original envelope.
    let content = content.replace(&body::project(legacy, None), legacy);
    std::fs::create_dir_all(root.join("docs/changes"))?;
    std::fs::write(root.join(&path), &content)?;
    support::git(root, &["add", "-f", "--", &path])?;
    support::git(root, &["commit", "-m", "legacy unformatted archive"])?;
    let parent = support::git(root, &["rev-parse", "HEAD"])?;
    run.payload.issue_archive_public_origin = public_origin(Some("https://lvk.example.test/base"));
    run.payload
        .issue_archive_repository_roots
        .insert(run.repository_id, "/dummy/repo".into());
    let adopted =
        "[目的](https://outside.test/new)\nhttps://lvk.example.test/issue/2\nsrc/main.rs\n";
    run.payload.sources[0].issue_snapshot.as_mut().unwrap().body = adopted.into();
    let request = Uuid::new_v4();
    assert_eq!(project(&git, &mut run, root, request, &parent)?, parent);
    assert_eq!(std::fs::read_dir(root.join("docs/changes"))?.count(), 1);
    run = serde_json::from_str(&serde_json::to_string(&run)?)?;
    assert_eq!(project(&git, &mut run, root, request, &parent)?, parent);
    assert_eq!(
        run.payload.sources[0].issue_snapshot.as_ref().unwrap().body,
        adopted
    );
    run.payload.archive_publication = None;
    run.payload.sources[0]
        .issue_snapshot
        .as_mut()
        .unwrap()
        .body
        .push_str("追加の意図\n");
    let changed = project(&git, &mut run, root, Uuid::new_v4(), &parent)?;
    assert_ne!(changed, parent);
    let repo = git2::Repository::open(root)?;
    let old_tree = repo.find_commit(git2::Oid::from_str(&parent)?)?.tree()?;
    let new_tree = repo.find_commit(git2::Oid::from_str(&changed)?)?.tree()?;
    assert_eq!(
        old_tree.get_path(Path::new(&path))?.id(),
        new_tree.get_path(Path::new(&path))?.id()
    );
    let files = planned_documents(&run, &repo, &parent)?;
    for (new_path, expected) in files {
        assert_ne!(new_path, path);
        let blob = repo.find_blob(new_tree.get_path(Path::new(&new_path))?.id())?;
        assert_eq!(blob.content(), expected.as_bytes());
        assert!(expected.ends_with("目的\nLVK 内部リンク\nsrc/main.rs\n追加の意図\n"));
    }
    assert_eq!(archives(root, &changed)?.len(), 2);
    Ok(())
}
