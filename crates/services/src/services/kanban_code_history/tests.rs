use std::{path::Path, process::Command};

use serde_json::json;
use sqlx::{SqlitePool, sqlite::SqlitePoolOptions};

use super::*;

fn git(root: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(root)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES")
        .arg("-c")
        .arg("user.name=Code history fixture")
        .arg("-c")
        .arg("user.email=fixture@example.invalid")
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "Git fixture: {:?}: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

fn commit(root: &Path, subject: &str, text: &str) -> String {
    std::fs::write(root.join("file.txt"), text).unwrap();
    git(root, &["add", "file.txt"]);
    git(root, &["commit", "--quiet", "-m", subject]);
    git(root, &["rev-parse", "HEAD"])
}

async fn fixture_schema() -> SqlitePool {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    sqlx::raw_sql(
        "CREATE TABLE repos(id BLOB PRIMARY KEY,path TEXT,name TEXT);
         CREATE TABLE kanban_code_history_imports(project_id BLOB PRIMARY KEY,evidence TEXT);
         CREATE TABLE integration_runs(repository_id BLOB,target_ref TEXT,payload TEXT,project_id BLOB,status TEXT);
         CREATE TABLE merges(repo_id BLOB,workspace_id BLOB,target_branch_name TEXT,merge_commit TEXT,created_at TEXT,merge_type TEXT);
         CREATE TABLE pull_requests(repo_id BLOB,workspace_id BLOB,target_branch_name TEXT,merge_commit_sha TEXT,merged_at TEXT,updated_at TEXT,pr_status TEXT);
         CREATE TABLE workspaces(id BLOB PRIMARY KEY,branch TEXT,container_ref TEXT);
         CREATE TABLE workspace_repos(workspace_id BLOB,repo_id BLOB,target_branch TEXT,worktree_name TEXT);
         CREATE TABLE local_workspace_links(issue_id BLOB,workspace_id BLOB,project_id BLOB);
         CREATE TABLE local_issues(id BLOB PRIMARY KEY,project_id BLOB);
         CREATE TABLE repository_change_manifests(repository_id BLOB,workspace_id BLOB,id BLOB,payload TEXT);",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::raw_sql(include_str!(
        "../../../../db/migrations/20261130030000_kanban_code_history_cache.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    pool
}

struct Attribution {
    issue: Uuid,
    workspace: Uuid,
}

async fn workspace(
    pool: &SqlitePool,
    project: Uuid,
    repository: Uuid,
    branch: &str,
) -> Attribution {
    let issue = Uuid::new_v4();
    let workspace = Uuid::new_v4();
    sqlx::query("INSERT INTO local_issues VALUES(?,?)")
        .bind(issue)
        .bind(project)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO workspaces VALUES(?,?,NULL)")
        .bind(workspace)
        .bind(branch)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO workspace_repos VALUES(?,?,'main',NULL)")
        .bind(workspace)
        .bind(repository)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO local_workspace_links VALUES(?,?,?)")
        .bind(issue)
        .bind(workspace)
        .bind(project)
        .execute(pool)
        .await
        .unwrap();
    Attribution { issue, workspace }
}

async fn published(
    pool: &SqlitePool,
    project: Uuid,
    repo: Uuid,
    owner: &Attribution,
    base: &str,
    source: &str,
) {
    sqlx::query("INSERT INTO integration_runs VALUES(?,'refs/heads/main',?,?,'succeeded')")
        .bind(repo)
        .bind(
            json!({
                "published": true,
                "base_commit": base,
                "result_commit": source,
                "sources": [{
                    "commit": source,
                    "selection": { "card_id": owner.issue, "workspace_id": owner.workspace }
                }]
            })
            .to_string(),
        )
        .bind(project)
        .execute(pool)
        .await
        .unwrap();
}

async fn compute(
    pool: &SqlitePool,
    project: Uuid,
    issues: impl IntoIterator<Item = Uuid>,
) -> CodeHistorySnapshot {
    let eligible = issues.into_iter().collect();
    let inputs = resolve(pool, project, &eligible).await.unwrap();
    calculate(pool.clone(), eligible, inputs).await.unwrap()
}

#[tokio::test]
async fn first_and_incremental_git_generation_reuse_fixed_facts() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    git(root, &["init", "--quiet", "-b", "main"]);
    let baseline = commit(root, "initial", "start\ninitial\nend\n");
    git(root, &["branch", "a-work"]);
    git(root, &["checkout", "--quiet", "a-work"]);
    let revision_a = commit(root, "write A", "start\nA\nend\n");
    git(root, &["update-ref", "refs/heads/main", &revision_a]);
    git(root, &["checkout", "--quiet", "-b", "b-work", &revision_a]);
    let revision_b = commit(root, "write B", "start\nB\nend\n");

    let pool = fixture_schema().await;
    let project = Uuid::new_v4();
    let repository = Uuid::new_v4();
    sqlx::query("INSERT INTO repos VALUES(?,?,'fixture')")
        .bind(repository)
        .bind(root.to_str().unwrap())
        .execute(&pool)
        .await
        .unwrap();
    let a = workspace(&pool, project, repository, "a-work").await;
    published(&pool, project, repository, &a, &baseline, &revision_a).await;
    let first = compute(&pool, project, [a.issue]).await;
    eprintln!("Initial code-history generation: {:?}", first.coverage);
    assert_eq!(first.coverage.diff_reads, 1);
    assert_eq!(first.coverage.blame_reads, 2);
    assert_eq!(first.coverage.comparison_units, 1);
    assert!(first.edges.is_empty());

    let b = workspace(&pool, project, repository, "b-work").await;
    let second = compute(&pool, project, [a.issue, b.issue]).await;
    eprintln!("After one additional source: {:?}", second.coverage);
    assert_eq!(second.coverage.diff_reads, 1);
    assert_eq!(second.coverage.diff_hits, 1);
    assert_eq!(second.coverage.blame_reads, 1);
    assert_eq!(second.coverage.blame_hits, 2);
    assert!(second.edges[0].evidence.iter().any(|evidence| matches!(
        evidence, CodeHistoryEvidence::Blame { source, target, lines: 1, target_lines: 1, .. }
            if *source == a.issue && *target == b.issue
    )));

    git(root, &["checkout", "--quiet", "-b", "c-work", &revision_a]);
    commit(root, "parallel C", "start\nC\nend\n");
    let c = workspace(&pool, project, repository, "c-work").await;
    git(root, &["update-ref", "refs/heads/main", &revision_b]);
    published(&pool, project, repository, &b, &revision_a, &revision_b).await;
    let third = compute(&pool, project, [a.issue, b.issue, c.issue]).await;
    eprintln!(
        "After publication and a parallel source: {:?}",
        third.coverage
    );
    assert_eq!(third.coverage.comparison_units, 3);
    assert_eq!(third.coverage.diff_reads, 1);
    assert_eq!(third.coverage.diff_hits, 2);
    assert_eq!(third.coverage.blame_reads, 1);
    assert_eq!(third.coverage.blame_hits, 3);
    assert!(third.edges.iter().any(|edge| {
        BTreeSet::from([edge.source, edge.target]) == BTreeSet::from([b.issue, c.issue])
            && edge.evidence.iter().any(|evidence| {
                matches!(
                    evidence,
                    CodeHistoryEvidence::Overlap {
                        lines: 1,
                        source_lines: 1,
                        target_lines: 1,
                        ..
                    }
                )
            })
    }));
    assert!(
        third
            .edges
            .iter()
            .any(|edge| edge.evidence.iter().any(|evidence| matches!(
                evidence, CodeHistoryEvidence::Blame { source, target, .. }
                    if *source == a.issue && *target == b.issue
            )))
    );
}

#[tokio::test]
async fn single_parent_publication_requires_a_known_matching_tree_and_does_not_recount_adopted_work()
 {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    git(root, &["init", "--quiet", "-b", "main"]);
    let original = commit(root, "initial", "before\nbase\n");
    git(root, &["checkout", "--quiet", "-b", "workspace"]);
    let first_source = commit(root, "source patch", "before\nA\n");
    git(root, &["checkout", "--quiet", "main"]);
    let publication = commit(root, "known squash publication", "before\nA\n");
    assert_ne!(first_source, publication);
    git(root, &["checkout", "--quiet", "workspace"]);
    let next_source = commit(root, "next patch", "before\nB\n");

    let pool = fixture_schema().await;
    let project = Uuid::new_v4();
    let repository = Uuid::new_v4();
    sqlx::query("INSERT INTO repos VALUES(?,?,'fixture')")
        .bind(repository)
        .bind(root.to_str().unwrap())
        .execute(&pool)
        .await
        .unwrap();
    let owner = workspace(&pool, project, repository, "workspace").await;
    sqlx::query(
        "INSERT INTO pull_requests VALUES(?,?,'main',?,'2026-01-02 00:00:00.1','2026-01-02 00:00:00.1','merged')",
    )
    .bind(repository)
    .bind(owner.workspace)
    .bind(&publication)
    .execute(&pool)
    .await
    .unwrap();
    let eligible = BTreeSet::from([owner.issue]);
    let unresolved = resolve(&pool, project, &eligible).await.unwrap();
    assert!(unresolved.unavailable.contains(&owner.issue));
    assert!(
        unresolved
            .units
            .iter()
            .all(|unit| unit.publication.is_none())
    );

    sqlx::query("INSERT INTO repository_change_manifests VALUES(?,?,?,?)")
        .bind(repository)
        .bind(owner.workspace)
        .bind(Uuid::new_v4())
        .bind(
            json!({
                "task_id": owner.issue,
                "base_commit": original,
                "source_commit": first_source,
                "changed_paths": ["file.txt"],
                "created_at": "2026-01-01T00:00:00Z",
            })
            .to_string(),
        )
        .execute(&pool)
        .await
        .unwrap();
    let proven = resolve(&pool, project, &eligible).await.unwrap();
    assert!(proven.unavailable.is_empty());
    assert_eq!(proven.units.len(), 2);
    assert!(proven.units.iter().any(|unit| {
        unit.publication.as_deref() == Some(publication.as_str())
            && unit.comparison.base == original
            && unit.comparison.source == first_source
    }));
    assert!(proven.units.iter().any(|unit| {
        unit.publication.is_none()
            && unit.comparison.base == first_source
            && unit.comparison.source == next_source
    }));
}

#[tokio::test]
async fn history_import_preserves_formal_attribution_without_execution_rows() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    git(root, &["init", "--quiet", "-b", "main"]);
    let before = commit(root, "before", "old\n");
    let result = commit(root, "source and confirmed result", "changed\n");
    let pool = fixture_schema().await;
    let project = Uuid::new_v4();
    let issue = Uuid::new_v4();
    let repository = Uuid::new_v4();
    sqlx::query("INSERT INTO repos VALUES (?,?,'history only')")
        .bind(repository)
        .bind(root.to_str().unwrap())
        .execute(&pool)
        .await
        .unwrap();
    let evidence = json!({
        "formal": [{
            "repository_id": repository, "repository_path": root,
            "target": "main", "target_before": before, "result": result,
            "source": result, "issue": issue, "workspace": Uuid::new_v4()
        }],
        "workspaces": [], "manifests": [], "manual": []
    });
    sqlx::query("INSERT INTO kanban_code_history_imports VALUES (?,?)")
        .bind(project)
        .bind(evidence.to_string())
        .execute(&pool)
        .await
        .unwrap();

    let history = compute(&pool, project, [issue]).await;
    assert_eq!(history.coverage.observed_issues, 1);
    assert_eq!(history.coverage.comparison_units, 1);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM integration_runs")
            .fetch_one(&pool)
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn blame_batches_disjoint_edits_at_the_same_fixed_revision() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    git(root, &["init", "--quiet", "-b", "main"]);
    let before = commit(root, "base", "first\nkeep-1\nkeep-2\nkeep-3\nlast\n");
    let after = commit(
        root,
        "edit both ends",
        "FIRST\nkeep-1\nkeep-2\nkeep-3\nLAST\n",
    );
    let pool = fixture_schema().await;
    let project = Uuid::new_v4();
    let repository = Uuid::new_v4();
    sqlx::query("INSERT INTO repos VALUES (?,?,'history batch')")
        .bind(repository)
        .bind(root.to_str().unwrap())
        .execute(&pool)
        .await
        .unwrap();
    git(root, &["branch", "fixture"]);
    let a = workspace(&pool, project, repository, "fixture").await;
    published(&pool, project, repository, &a, &before, &after).await;

    let cold = compute(&pool, project, [a.issue]).await;
    assert_eq!(cold.coverage.blame_reads, 2);
    let warm = compute(&pool, project, [a.issue]).await;
    assert_eq!(warm.coverage.blame_reads, 0);
    assert_eq!(warm.coverage.blame_hits, 2);
    assert_eq!(cold.revision, warm.revision);
}
