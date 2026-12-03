use db::models::integration::{IntegrationPayload, IntegrationSelection, IntegrationSource};

use super::*;

async fn fixture() -> anyhow::Result<(tempfile::TempDir, sqlx::SqlitePool, IntegrationRun)> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    for args in [
        vec!["init", "-b", "candidate"],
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
    // Task-owned SQLite receipt fixture: no running service, provider, or live DB.
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await?;
    sqlx::query("CREATE TABLE integration_runs(id BLOB PRIMARY KEY,status TEXT,workspace_id BLOB,session_id BLOB,agent_run_id BLOB,payload TEXT,error TEXT,updated_at TEXT)").execute(&pool).await?;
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
    sqlx::query("INSERT INTO integration_runs(id) VALUES(?)")
        .bind(run.id)
        .execute(&pool)
        .await?;
    run.save(&pool).await?;
    Ok((dir, pool, run))
}

#[tokio::test]
async fn archive_exact_body_retry_and_git_receipt_recovery() -> anyhow::Result<()> {
    let (dir, pool, mut run) = fixture().await?;
    let root = dir.path();
    let git = git::GitService::new();
    let parent = run.payload.observed_target.clone();
    let request = Uuid::new_v4();
    assert!(verify(&run, root, &parent).is_err()); // publication is blocked until prepared
    let commit = prepare(&pool, &git, &mut run, root, request, &parent).await?;
    let (path, content) = document(
        run.payload.sources[0].issue_snapshot.as_ref().unwrap(),
        &Projection::new(&run),
    )?;
    assert!(path.starts_with("docs/changes/2026-11-16-LOCAL-399-"));
    assert_eq!(std::fs::read(root.join(&path))?, content.as_bytes());
    assert!(!content.contains("DO NOT ARCHIVE"));
    assert!(!content.contains("compatibility field"));
    assert!(content.ends_with(&run.payload.sources[0].issue_snapshot.as_ref().unwrap().body));
    assert_eq!(support::git(root, &["rev-list", "--count", "HEAD"])?, "2");
    let log = support::git(root, &["log", "-1", "--format=%B"])?;
    assert!(log.contains("LVK-Issue: LOCAL-399"));
    assert!(log.contains(&format!(
        "LVK-Issue-UUID: {}",
        run.payload.sources[0].selection.card_id
    )));
    // Later Issue edits/settings are absent from this serialized adopted payload.
    let saved = serde_json::to_string(&run)?;
    run = serde_json::from_str(&saved)?;
    assert_eq!(
        prepare(&pool, &git, &mut run, root, request, &parent).await?,
        commit
    );
    // Git succeeded but the DB receipt did not. A follow-up Run may use a new
    // request ID; it still recovers only the saved parent/tree/message.
    run.payload.archive_publication.as_mut().unwrap().commit = None;
    assert_eq!(
        prepare(&pool, &git, &mut run, root, Uuid::new_v4(), &parent).await?,
        commit
    );
    assert_eq!(support::git(root, &["rev-list", "--count", "HEAD"])?, "2");
    verify(&run, root, &commit)?;
    assert!(support::git(root, &["status", "--porcelain"])?.is_empty());
    // A later commit must not silently edit the archive before publication.
    std::fs::write(root.join(&path), "changed")?;
    support::git(root, &["add", "-f", "--", &path])?;
    support::git(root, &["commit", "-m", "tampered archive"])?;
    assert!(verify(&run, root, &support::git(root, &["rev-parse", "HEAD"])?).is_err());
    Ok(())
}

#[tokio::test]
async fn archive_off_wrong_selection_collision_and_other_repo() -> anyhow::Result<()> {
    let (dir, pool, mut run) = fixture().await?;
    let root = dir.path();
    let git = git::GitService::new();
    let parent = run.payload.observed_target.clone();
    run.payload.issue_archive_enabled = false;
    assert!(
        prepare(&pool, &git, &mut run, root, Uuid::new_v4(), &parent)
            .await
            .is_err()
    );
    verify(&run, root, &parent)?;
    assert!(!root.join("docs").exists());
    run.payload.issue_archive_enabled = true;
    let original_id = run.payload.sources[0].selection.card_id;
    run.payload.sources[0].selection.card_id = Uuid::new_v4();
    assert!(
        prepare(&pool, &git, &mut run, root, Uuid::new_v4(), &parent)
            .await
            .is_err()
    );
    run.payload.sources[0].selection.card_id = original_id;
    let other = tempfile::tempdir()?;
    std::fs::write(other.path().join("keep"), "other repository")?;
    let (path, _) = document(
        run.payload.sources[0].issue_snapshot.as_ref().unwrap(),
        &Projection::new(&run),
    )?;
    std::fs::create_dir_all(root.join("docs/changes"))?;
    std::fs::write(root.join(&path), "existing content")?;
    assert!(
        prepare(&pool, &git, &mut run, root, Uuid::new_v4(), &parent)
            .await
            .is_err()
    );
    assert_eq!(
        std::fs::read_to_string(root.join(&path))?,
        "existing content"
    );
    assert_eq!(support::git(root, &["rev-parse", "HEAD"])?, parent);
    assert!(verify(&run, root, &parent).is_err());
    assert!(!other.path().join("docs").exists());
    assert_eq!(
        std::fs::read_to_string(other.path().join("keep"))?,
        "other repository"
    );
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn archive_refuses_symlink_and_unrelated_index() -> anyhow::Result<()> {
    for symlink in [false, true] {
        let (dir, pool, mut run) = fixture().await?;
        let root = dir.path();
        let outside = tempfile::tempdir()?;
        if symlink {
            std::os::unix::fs::symlink(outside.path(), root.join("docs"))?;
        } else {
            std::fs::write(root.join("unrelated"), "not archive")?;
            support::git(root, &["add", "unrelated"])?;
        }
        let parent = run.payload.observed_target.clone();
        assert!(
            prepare(
                &pool,
                &git::GitService::new(),
                &mut run,
                root,
                Uuid::new_v4(),
                &parent
            )
            .await
            .is_err()
        );
        assert_eq!(std::fs::read_dir(outside.path())?.count(), 0);
        assert_eq!(support::git(root, &["rev-parse", "HEAD"])?, parent);
    }
    Ok(())
}

#[tokio::test]
async fn archive_multiple_issues_once_and_skip_unchanged() -> anyhow::Result<()> {
    let (dir, pool, mut run) = fixture().await?;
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
    let commit = prepare(
        &pool,
        &git::GitService::new(),
        &mut run,
        root,
        Uuid::new_v4(),
        &parent,
    )
    .await?;
    let files = documents(&run, &Projection::new(&run))?;
    assert_eq!(files.len(), 2);
    assert!(
        files
            .keys()
            .all(|p| p.starts_with("docs/changes/2026-11-16-"))
    );
    let trailers = support::git(root, &["log", "-1", "--format=%B"])?;
    assert!(trailers.contains("LVK-Issue: LOCAL-399"));
    assert!(trailers.contains("LVK-Issue: LOCAL-400"));
    assert_eq!(support::git(root, &["rev-list", "--count", "HEAD"])?, "2");
    // A new Integration/day with unchanged bodies reuses the existing archives.
    run.payload.archive_publication = None;
    for source in &mut run.payload.sources {
        source.issue_snapshot.as_mut().unwrap().frozen_at = "2026-11-18T00:00:00Z".into();
    }
    assert!(
        prepare(
            &pool,
            &git::GitService::new(),
            &mut run,
            root,
            Uuid::new_v4(),
            &commit
        )
        .await?
            == commit
    );
    assert_eq!(std::fs::read_dir(root.join("docs/changes"))?.count(), 2);
    assert_eq!(support::git(root, &["rev-parse", "HEAD"])?, commit);
    verify(&run, root, &commit)?;
    // One unchanged Issue and one changed Issue share a single preparation.
    run.payload.archive_publication = None;
    run.payload.sources[1]
        .issue_snapshot
        .as_mut()
        .unwrap()
        .body
        .push_str("updated");
    let updated = prepare(
        &pool,
        &git::GitService::new(),
        &mut run,
        root,
        Uuid::new_v4(),
        &commit,
    )
    .await?;
    assert_ne!(updated, commit);
    assert_eq!(std::fs::read_dir(root.join("docs/changes"))?.count(), 3);
    verify(&run, root, &updated)?;
    Ok(())
}

#[tokio::test]
async fn archive_multiple_issues_and_one_archive_per_issue() -> anyhow::Result<()> {
    let (dir, pool, mut run) = fixture().await?;
    let mut second = run.payload.sources[0].clone();
    second.selection.card_id = Uuid::new_v4();
    second.issue_snapshot.as_mut().unwrap().issue_id = second.selection.card_id;
    // Same instance-local display number, different UUID: no filename collision.
    run.payload.sources.push(second);
    let parent = run.payload.observed_target.clone();
    let commit = prepare(
        &pool,
        &git::GitService::new(),
        &mut run,
        dir.path(),
        Uuid::new_v4(),
        &parent,
    )
    .await?;
    assert_eq!(
        std::fs::read_dir(dir.path().join("docs/changes"))?.count(),
        2
    );
    let log = support::git(dir.path(), &["log", "-1", "--format=%B"])?;
    assert_eq!(log.matches("LVK-Issue: LOCAL-399").count(), 2);
    assert_eq!(log.matches("LVK-Issue-UUID:").count(), 2);
    // A separate admission of unchanged bodies needs no new commit.
    run.payload.archive_publication = None;
    for source in &mut run.payload.sources {
        source.issue_snapshot.as_mut().unwrap().frozen_at = "2026-11-17T00:00:01Z".into();
    }
    assert!(
        prepare(
            &pool,
            &git::GitService::new(),
            &mut run,
            dir.path(),
            Uuid::new_v4(),
            &commit
        )
        .await?
            == commit
    );
    assert_eq!(
        std::fs::read_dir(dir.path().join("docs/changes"))?.count(),
        2
    );
    assert_eq!(support::git(dir.path(), &["rev-parse", "HEAD"])?, commit);
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn archive_commit_failure_retries_only_saved_tree() -> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let (dir, pool, mut run) = fixture().await?;
    let root = dir.path();
    let hook = root.join(".git/hooks/pre-commit");
    std::fs::write(&hook, "#!/bin/sh\nexit 1\n")?;
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755))?;
    let parent = run.payload.observed_target.clone();
    let request = Uuid::new_v4();
    assert!(
        prepare(
            &pool,
            &git::GitService::new(),
            &mut run,
            root,
            request,
            &parent
        )
        .await
        .is_err()
    );
    assert!(
        run.payload
            .archive_publication
            .as_ref()
            .unwrap()
            .tree
            .is_some()
    );
    assert!(
        run.payload
            .archive_publication
            .as_ref()
            .unwrap()
            .commit
            .is_none()
    );
    assert!(verify(&run, root, &parent).is_err());
    std::fs::remove_file(hook)?;
    let commit = prepare(
        &pool,
        &git::GitService::new(),
        &mut run,
        root,
        request,
        &parent,
    )
    .await?;
    verify(&run, root, &commit)?;
    assert_eq!(support::git(root, &["rev-list", "--count", "HEAD"])?, "2");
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

#[tokio::test]
async fn archive_body_mentions_do_not_claim_another_issue_identity() -> anyhow::Result<()> {
    let (dir, pool, mut run) = fixture().await?;
    let first = run.payload.sources[0].selection.card_id;
    let second = Uuid::new_v4();
    run.payload.sources[0].issue_snapshot.as_mut().unwrap().body =
        format!("Example only:\nissue_id: {second}\n");
    let parent = run.payload.observed_target.clone();
    let commit = prepare(
        &pool,
        &git::GitService::new(),
        &mut run,
        dir.path(),
        Uuid::new_v4(),
        &parent,
    )
    .await?;
    run.payload.archive_publication = None;
    run.payload.sources[0].selection.card_id = second;
    let snapshot = run.payload.sources[0].issue_snapshot.as_mut().unwrap();
    snapshot.issue_id = second;
    snapshot.body = format!("References first Issue {first}");
    let second_commit = prepare(
        &pool,
        &git::GitService::new(),
        &mut run,
        dir.path(),
        Uuid::new_v4(),
        &commit,
    )
    .await?;
    assert_ne!(second_commit, commit);
    assert_eq!(
        std::fs::read_dir(dir.path().join("docs/changes"))?.count(),
        2
    );
    Ok(())
}

#[tokio::test]
async fn archive_remerge_latest_body_same_day_revert_and_metadata() -> anyhow::Result<()> {
    let (dir, pool, mut run) = fixture().await?;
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
        sqlx::query("INSERT INTO integration_runs(id) VALUES(?)")
            .bind(run.id)
            .execute(&pool)
            .await?;
        run.payload.archive_publication = None;
        let snapshot = run.payload.sources[0].issue_snapshot.as_mut().unwrap();
        snapshot.body = body;
        snapshot.title.push_str(" changed metadata");
        snapshot.version_id = Uuid::new_v4();
        snapshot.version_revision += 1;
        let commit = prepare(&pool, &git, &mut run, root, Uuid::new_v4(), &parent).await?;
        verify(&run, root, &commit)?;
        assert_eq!(std::fs::read_dir(root.join("docs/changes"))?.count(), count);
        // DB receipt serialization and a fresh operation ID cannot duplicate the commit.
        run = serde_json::from_str(&serde_json::to_string(&run)?)?;
        assert_eq!(
            prepare(&pool, &git, &mut run, root, Uuid::new_v4(), &parent).await?,
            commit
        );
        for entry in std::fs::read_dir(root.join("docs/changes"))? {
            let path = entry?.path();
            let bytes = std::fs::read(&path)?;
            if let Some(old) = preserved.insert(path, bytes.clone()) {
                assert_eq!(old, bytes);
            }
        }
        parent = commit;
    }
    assert_eq!(support::git(root, &["rev-list", "--count", "HEAD"])?, "4");
    Ok(())
}

#[tokio::test]
async fn archive_quoted_uuid_and_unchanged_blob_are_verified() -> anyhow::Result<()> {
    let (dir, pool, mut run) = fixture().await?;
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
    let commit = prepare(
        &pool,
        &git::GitService::new(),
        &mut run,
        root,
        Uuid::new_v4(),
        &parent,
    )
    .await?;
    assert_eq!(commit, parent);
    std::fs::write(root.join(&path), "tampered")?;
    support::git(root, &["add", "-f", "--", &path])?;
    support::git(root, &["commit", "-m", "tamper"])?;
    assert!(verify(&run, root, &support::git(root, &["rev-parse", "HEAD"])?).is_err());
    Ok(())
}

#[tokio::test]
async fn archive_changed_body_refuses_tracked_revision_path_collision() -> anyhow::Result<()> {
    let (dir, pool, mut run) = fixture().await?;
    let root = dir.path();
    let git = git::GitService::new();
    let parent = run.payload.observed_target.clone();
    prepare(&pool, &git, &mut run, root, Uuid::new_v4(), &parent).await?;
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
    assert!(
        prepare(&pool, &git, &mut run, root, Uuid::new_v4(), &parent)
            .await
            .is_err()
    );
    assert_eq!(
        std::fs::read_to_string(root.join(path))?,
        "tracked collision"
    );
    assert_eq!(support::git(root, &["rev-parse", "HEAD"])?, parent);
    Ok(())
}

#[tokio::test]
async fn archive_latest_follows_history_through_merge() -> anyhow::Result<()> {
    let (dir, pool, mut run) = fixture().await?;
    let root = dir.path();
    let git = git::GitService::new();
    let base = run.payload.observed_target.clone();
    let first = prepare(&pool, &git, &mut run, root, Uuid::new_v4(), &base).await?;
    run.payload.archive_publication = None;
    run.payload.sources[0].issue_snapshot.as_mut().unwrap().body = "latest intent".into();
    prepare(&pool, &git, &mut run, root, Uuid::new_v4(), &first).await?;
    support::git(root, &["checkout", "-b", "other-target", &base])?;
    std::fs::write(root.join("other-code"), "independent change")?;
    support::git(root, &["add", "other-code"])?;
    support::git(root, &["commit", "-m", "other target"])?;
    support::git(root, &["merge", "--no-edit", "candidate"])?;
    let merged = support::git(root, &["rev-parse", "HEAD"])?;
    run.payload.archive_publication = None;
    let result = prepare(&pool, &git, &mut run, root, Uuid::new_v4(), &merged).await?;
    assert_eq!(result, merged);
    verify(&run, root, &result)?;
    assert_eq!(std::fs::read_dir(root.join("docs/changes"))?.count(), 2);
    Ok(())
}

#[tokio::test]
async fn archive_unchanged_still_refuses_git_conflict() -> anyhow::Result<()> {
    let (dir, pool, mut run) = fixture().await?;
    let root = dir.path();
    let git = git::GitService::new();
    let base = run.payload.observed_target.clone();
    prepare(&pool, &git, &mut run, root, Uuid::new_v4(), &base).await?;
    support::git(root, &["checkout", "-b", "conflicting"])?;
    std::fs::write(root.join("code"), "branch change")?;
    support::git(root, &["commit", "-am", "branch"])?;
    support::git(root, &["checkout", "candidate"])?;
    std::fs::write(root.join("code"), "candidate change")?;
    support::git(root, &["commit", "-am", "candidate"])?;
    let parent = support::git(root, &["rev-parse", "HEAD"])?;
    assert!(support::git(root, &["merge", "--no-edit", "conflicting"]).is_err());
    run.payload.archive_publication = None;
    assert!(
        prepare(&pool, &git, &mut run, root, Uuid::new_v4(), &parent)
            .await
            .is_err()
    );
    assert!(git2::Repository::open(root)?.index()?.has_conflicts());
    assert_eq!(support::git(root, &["rev-parse", "HEAD"])?, parent);
    Ok(())
}

#[tokio::test]
async fn archive_projects_only_git_blob_with_frozen_origin_and_repository_roots()
-> anyhow::Result<()> {
    let (dir, pool, mut run) = fixture().await?;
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
    let commit = prepare(&pool, &git, &mut run, dir.path(), Uuid::new_v4(), &parent).await?;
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
    run.payload.archive_publication.as_mut().unwrap().commit = None;
    assert_eq!(
        prepare(&pool, &git, &mut run, dir.path(), Uuid::new_v4(), &parent).await?,
        commit
    );
    assert_eq!(
        run.payload.sources[0].issue_snapshot.as_ref().unwrap().body,
        original
    );
    verify(&run, dir.path(), &commit)?;
    Ok(())
}

#[tokio::test]
async fn archive_legacy_projection_equivalence_preserves_blobs_and_changed_body_appends()
-> anyhow::Result<()> {
    let (dir, pool, mut run) = fixture().await?;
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
    assert_eq!(
        prepare(&pool, &git, &mut run, root, request, &parent).await?,
        parent
    );
    verify(&run, root, &parent)?;
    assert_eq!(std::fs::read_dir(root.join("docs/changes"))?.count(), 1);
    run = serde_json::from_str(&serde_json::to_string(&run)?)?;
    assert_eq!(
        prepare(&pool, &git, &mut run, root, request, &parent).await?,
        parent
    );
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
    let changed = prepare(&pool, &git, &mut run, root, Uuid::new_v4(), &parent).await?;
    assert_ne!(changed, parent);
    verify(&run, root, &changed)?;
    let repo = git2::Repository::open(root)?;
    let old_tree = repo.find_commit(git2::Oid::from_str(&parent)?)?.tree()?;
    let new_tree = repo.find_commit(git2::Oid::from_str(&changed)?)?.tree()?;
    assert_eq!(
        old_tree.get_path(Path::new(&path))?.id(),
        new_tree.get_path(Path::new(&path))?.id()
    );
    let files = planned_documents(&run, root, &parent)?;
    for (new_path, expected) in files {
        assert_ne!(new_path, path);
        let blob = repo.find_blob(new_tree.get_path(Path::new(&new_path))?.id())?;
        assert_eq!(blob.content(), expected.as_bytes());
        assert!(expected.ends_with("目的\nLVK 内部リンク\nsrc/main.rs\n追加の意図\n"));
    }
    assert_eq!(std::fs::read_dir(root.join("docs/changes"))?.count(), 2);
    Ok(())
}
