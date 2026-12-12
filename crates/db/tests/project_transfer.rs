//! Project transfer uses only task-owned SQLite databases and Git fixtures.
use std::{collections::BTreeMap, path::Path};

use db::project_transfer::{export_project, import_project, inspect_package};
use sqlite_test_init as _;
use sqlx::{
    SqlitePool,
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous},
};
use uuid::{Uuid, uuid};

async fn database(path: &Path) -> SqlitePool {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(path)
                .create_if_missing(true)
                .journal_mode(SqliteJournalMode::Wal)
                .synchronous(SqliteSynchronous::Full)
                .foreign_keys(true),
        )
        .await
        .unwrap();
    sqlx::migrate!("./migrations").run(&pool).await.unwrap();
    pool
}
// Callers supply only fixed fixture table names; no package data becomes SQL.
async fn count(pool: &SqlitePool, table: &str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT count(*) FROM {table}")))
        .fetch_one(pool)
        .await
        .unwrap()
}
async fn project(pool: &SqlitePool, key: &str, title: &str) -> (Uuid, Uuid, Uuid) {
    let p = Uuid::new_v4();
    let s = Uuid::new_v4();
    let i = Uuid::new_v4();
    sqlx::query("INSERT INTO projects(id,name,key,issue_number_high_water) VALUES(?,?,?,2)")
        .bind(p)
        .bind(title)
        .bind(key)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO local_project_statuses(id,project_id,name,color,sort_order) VALUES(?,?,'Todo','blue',0)").bind(s).bind(p).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO local_issues(id,project_id,issue_number,simple_id,status_id,title,description,sort_order,extension_metadata) VALUES(?,?,1,?,?,?,'portable body',0,'{\"fixture_only_private_metadata\":true}')")
        .bind(i).bind(p).bind(format!("{key}-1")).bind(s).bind(title).execute(pool).await.unwrap();
    (p, s, i)
}
async fn repo(pool: &SqlitePool, path: &Path) -> Uuid {
    let r = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO repos(id,path,name,display_name) VALUES(?,?,'fixture','fixture repo')",
    )
    .bind(r)
    .bind(path.to_str().unwrap())
    .execute(pool)
    .await
    .unwrap();
    r
}
async fn link(pool: &SqlitePool, p: Uuid, r: Uuid) {
    sqlx::query("INSERT INTO project_repos(id,project_id,repo_id) VALUES(?,?,?)")
        .bind(Uuid::new_v4())
        .bind(p)
        .bind(r)
        .execute(pool)
        .await
        .unwrap();
}

#[tokio::test]
async fn portable_roundtrip_reopens_without_old_root_and_preserves_owned_closure() {
    let source_dir = tempfile::tempdir().unwrap();
    let dest_dir = tempfile::tempdir().unwrap();
    let git = source_dir.path().join("git");
    std::fs::create_dir(&git).unwrap();
    assert!(
        std::process::Command::new("git")
            .args(["init", "--quiet"])
            .arg(&git)
            .status()
            .unwrap()
            .success()
    );
    std::fs::write(git.join("uncommitted.txt"), "git fixture excluded").unwrap();
    let source = database(&source_dir.path().join("source.sqlite")).await;
    let (p, s, i) = project(&source, "SRC", "target project").await;
    let (other, _, foreign) = project(&source, "OTHER", "other project excluded").await;
    let shared = repo(&source, &git).await;
    link(&source, p, shared).await;
    link(&source, other, shared).await;
    let second = Uuid::new_v4();
    sqlx::query("INSERT INTO local_issues(id,project_id,issue_number,simple_id,status_id,title,sort_order,parent_issue_id) VALUES(?,?,2,'SRC-2',?,'child',1,?)").bind(second).bind(p).bind(s).bind(i).execute(&source).await.unwrap();
    sqlx::query("INSERT INTO issue_versions(id,issue_id,version_number,description) VALUES(?,?,2,'reviewed body')").bind(Uuid::new_v4()).bind(i).execute(&source).await.unwrap();
    sqlx::query("UPDATE issue_versions SET revision=7 WHERE issue_id=? AND version_number=2")
        .bind(i)
        .execute(&source)
        .await
        .unwrap();
    sqlx::query("UPDATE local_issues SET description='reviewed body',current_version_id=(SELECT id FROM issue_versions WHERE issue_id=? AND version_number=2) WHERE id=?").bind(i).bind(i).execute(&source).await.unwrap();
    let parent = Uuid::new_v4();
    for (id, parent_id, text) in [
        (parent, None, "comment"),
        (Uuid::new_v4(), Some(parent), "reply"),
    ] {
        sqlx::query(
            "INSERT INTO local_issue_comments(id,issue_id,parent_id,message) VALUES(?,?,?,?)",
        )
        .bind(id)
        .bind(i)
        .bind(parent_id)
        .bind(text)
        .execute(&source)
        .await
        .unwrap();
    }
    for related in [second, foreign] {
        sqlx::query("INSERT INTO local_issue_relationships(id,issue_id,related_issue_id,relationship_type) VALUES(?,?,?,'related')").bind(Uuid::new_v4()).bind(i).bind(related).execute(&source).await.unwrap();
    }
    let tag = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO local_tags(id,project_id,name,color) VALUES(?,?,'portable tag','blue')",
    )
    .bind(tag)
    .bind(p)
    .execute(&source)
    .await
    .unwrap();
    sqlx::query("INSERT INTO local_issue_tags(id,issue_id,tag_id) VALUES(?,?,?)")
        .bind(Uuid::new_v4())
        .bind(i)
        .bind(tag)
        .execute(&source)
        .await
        .unwrap();
    let attachment = Uuid::new_v4();
    let attachment_path = source_dir.path().join("private-attachment.txt");
    std::fs::write(&attachment_path, "attachment bytes excluded").unwrap();
    sqlx::query("INSERT INTO attachments(id,issue_id,file_path,original_name,size_bytes,hash) VALUES(?,?,?,'issue-only.txt',25,'fixture-hash')").bind(attachment).bind(i).bind(attachment_path.to_str().unwrap()).execute(&source).await.unwrap();
    let package = dest_dir.path().join("package.sqlite");
    let export_id = export_project(&source, p, &package).await.unwrap();
    assert!(
        export_project(&source, p, &package).await.is_err(),
        "export must not overwrite"
    );
    let bytes = std::fs::read(&package).unwrap();
    let text = String::from_utf8_lossy(&bytes);
    for excluded in [
        "other project excluded",
        "fixture_only_private_metadata",
        "git fixture excluded",
        "attachment bytes excluded",
        "issue-only.txt",
        source_dir.path().to_str().unwrap(),
        "fixture-hash",
    ] {
        assert!(
            !text.contains(excluded),
            "unexpected package content: {excluded}"
        );
    }
    let second_package = dest_dir.path().join("same-content.sqlite");
    export_project(&source, p, &second_package).await.unwrap();
    assert_eq!(count(&source, "projects").await, 2);
    source.close().await;
    source_dir.close().unwrap();
    let db_path = dest_dir.path().join("destination.sqlite");
    let dest = database(&db_path).await;
    let (existing, _, _) = project(&dest, "TAKEN", "existing destination").await;
    let prepared_repo = dest_dir.path().join("prepared-repo");
    std::fs::create_dir(&prepared_repo).unwrap();
    assert!(
        std::process::Command::new("git")
            .args(["init", "--quiet"])
            .arg(&prepared_repo)
            .status()
            .unwrap()
            .success()
    );
    std::fs::write(
        prepared_repo.join("keep.txt"),
        "destination Git stays unchanged",
    )
    .unwrap();
    let git_head = std::fs::read(prepared_repo.join(".git/HEAD")).unwrap();
    let destination_repo = repo(&dest, &prepared_repo).await;
    let mapping = BTreeMap::from([(shared, destination_repo)]);
    assert!(
        import_project(&dest, &package, "TAKEN", &mapping)
            .await
            .is_err()
    );
    assert!(
        import_project(&dest, &package, "NEW", &BTreeMap::new())
            .await
            .is_err()
    );
    let report = import_project(&dest, &package, "NEW", &mapping)
        .await
        .unwrap();
    assert_eq!(report.export_id, export_id);
    assert_ne!(report.project_id, p);
    assert_eq!(report.external_reference_count, 1);
    assert!(report.missing_attachments.is_empty());
    assert_eq!(count(&dest, "issue_search_fts").await, 2);
    let matched: String = sqlx::query_scalar(
        "SELECT i.simple_id FROM issue_search_fts
         JOIN issue_search_keys k ON k.key=issue_search_fts.rowid
         JOIN local_issues i ON i.id=k.issue_id
         WHERE issue_search_fts MATCH ?",
    )
    .bind(db::issue_search::keyword_match(&["reviewed body".into()], false).unwrap())
    .fetch_one(&dest)
    .await
    .unwrap();
    assert_eq!(matched, "NEW-1");
    assert!(
        import_project(&dest, &package, "DUP", &mapping)
            .await
            .is_err()
    );
    assert!(
        import_project(&dest, &second_package, "DUP", &mapping)
            .await
            .is_err()
    );
    dest.close().await;
    let dest = database(&db_path).await;
    assert_eq!(count(&dest, "projects").await, 2);
    assert_eq!(count(&dest, "local_issues").await, 3);
    assert_eq!(count(&dest, "local_issue_comments").await, 2);
    assert_eq!(count(&dest, "local_issue_relationships").await, 1);
    assert_eq!(count(&dest, "local_tags").await, 1);
    assert_eq!(count(&dest, "local_issue_tags").await, 1);
    assert_eq!(count(&dest, "issue_versions").await, 4);
    assert_eq!(count(&dest, "attachments").await, 0);
    assert_eq!(count(&dest, "workspaces").await, 0);
    assert_eq!(count(&dest, "agent_runs").await, 0);
    assert_eq!(
        std::fs::read(prepared_repo.join(".git/HEAD")).unwrap(),
        git_head
    );
    assert_eq!(
        std::fs::read_to_string(prepared_repo.join("keep.txt")).unwrap(),
        "destination Git stays unchanged"
    );
    let repo_path: String = sqlx::query_scalar("SELECT path FROM repos WHERE id=?")
        .bind(destination_repo)
        .fetch_one(&dest)
        .await
        .unwrap();
    assert_eq!(repo_path, prepared_repo.to_str().unwrap());
    let old_ids: i64 = sqlx::query_scalar("SELECT count(*) FROM local_issues WHERE id IN (?,?)")
        .bind(i)
        .bind(second)
        .fetch_one(&dest)
        .await
        .unwrap();
    assert_eq!(old_ids, 0);
    let child_parent:(String,String)=sqlx::query_as("SELECT c.simple_id,p.simple_id FROM local_issues c JOIN local_issues p ON p.id=c.parent_issue_id").fetch_one(&dest).await.unwrap();
    assert_eq!(child_parent, ("NEW-2".into(), "NEW-1".into()));
    let original: String = sqlx::query_scalar("SELECT name FROM projects WHERE id=?")
        .bind(existing)
        .fetch_one(&dest)
        .await
        .unwrap();
    assert_eq!(original, "existing destination");
    let version: (String, i64, i64) = sqlx::query_as("SELECT v.description,v.revision,v.version_number FROM local_issues i JOIN issue_versions v ON v.id=i.current_version_id WHERE i.simple_id='NEW-1'").fetch_one(&dest).await.unwrap();
    assert_eq!(version, ("reviewed body".into(), 7, 2));
    let persisted_report: String =
        sqlx::query_scalar("SELECT report FROM project_transfer_receipts WHERE project_id=?")
            .bind(report.project_id)
            .fetch_one(&dest)
            .await
            .unwrap();
    let persisted: serde_json::Value = serde_json::from_str(&persisted_report).unwrap();
    assert_eq!(persisted["missing_attachments"], serde_json::json!([]));
    let violations = sqlx::query("PRAGMA foreign_key_check")
        .fetch_all(&dest)
        .await
        .unwrap();
    assert!(violations.is_empty());
    dest.close().await;
}

#[tokio::test]
async fn invalid_packages_and_mid_transaction_failure_leave_destination_unchanged() {
    let temp = tempfile::tempdir().unwrap();
    let source = database(&temp.path().join("src.sqlite")).await;
    let (p, _, _) = project(&source, "SRC", "portable").await;
    let package = temp.path().join("package.sqlite");
    export_project(&source, p, &package).await.unwrap();
    let dest = database(&temp.path().join("dst.sqlite")).await;
    // Fail after Project, status and Issue insertion; prove all are rolled back.
    sqlx::query("CREATE TRIGGER reject_comments BEFORE INSERT ON local_issue_comments BEGIN SELECT RAISE(ABORT,'fixture failure'); END").execute(&dest).await.unwrap();
    sqlx::query("CREATE TRIGGER reject_versions BEFORE INSERT ON issue_versions WHEN NEW.version_number=1 BEGIN SELECT RAISE(ABORT,'fixture failure'); END").execute(&dest).await.unwrap();
    assert!(
        import_project(&dest, &package, "NEW", &BTreeMap::new())
            .await
            .is_err()
    );
    for table in [
        "projects",
        "local_project_statuses",
        "local_issues",
        "issue_versions",
        "project_transfer_receipts",
    ] {
        assert_eq!(count(&dest, table).await, 0, "partial write in {table}");
    }
    sqlx::query("DROP TRIGGER reject_versions")
        .execute(&dest)
        .await
        .unwrap();
    import_project(&dest, &package, "NEW", &BTreeMap::new())
        .await
        .unwrap();
    let broken = temp.path().join("broken.sqlite");
    std::fs::write(&broken, b"not a sqlite package").unwrap();
    assert!(
        import_project(&dest, &broken, "BAD", &BTreeMap::new())
            .await
            .is_err()
    );
    let tampered = temp.path().join("tampered.sqlite");
    std::fs::copy(&package, &tampered).unwrap();
    let tampered_pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(SqliteConnectOptions::new().filename(&tampered))
        .await
        .unwrap();
    sqlx::query("UPDATE package SET payload=json_set(payload,'$.data.issues[0].status_id',?)")
        .bind(Uuid::new_v4().to_string())
        .execute(&tampered_pool)
        .await
        .unwrap();
    tampered_pool.close().await;
    assert!(
        import_project(&dest, &tampered, "BAD", &BTreeMap::new())
            .await
            .is_err()
    );
    let hostile = temp.path().join("hostile.sqlite");
    let hostile_db = database(&hostile).await;
    hostile_db.close().await;
    assert!(
        import_project(&dest, &hostile, "BAD", &BTreeMap::new())
            .await
            .is_err()
    );
    assert_eq!(count(&dest, "projects").await, 1);
    source.close().await;
    dest.close().await;
}

#[tokio::test]
async fn rejects_unknown_envelopes_executable_schema_and_invalid_identity() {
    let temp = tempfile::tempdir().unwrap();
    let source = database(&temp.path().join("source.sqlite")).await;
    let (project, _, issue) = project(&source, "SRC", "portable").await;
    sqlx::query("INSERT INTO issue_versions(id,issue_id,version_number,description) VALUES(?,?,2,'alternative body')").bind(Uuid::new_v4()).bind(issue).execute(&source).await.unwrap();
    sqlx::query("UPDATE local_issues SET description='alternative body',current_version_id=(SELECT id FROM issue_versions WHERE issue_id=? AND version_number=2) WHERE id=?")
        .bind(issue).bind(issue).execute(&source).await.unwrap();
    let package = temp.path().join("package.sqlite");
    export_project(&source, project, &package).await.unwrap();
    let dest = database(&temp.path().join("destination.sqlite")).await;
    for (index, mutation) in [
        "UPDATE package SET payload=json_set(payload,'$.format','unknown')",
        "UPDATE package SET payload=json_set(payload,'$.version',999)",
        "UPDATE package SET payload=json_set(payload,'$.data.issues[0].created_at','invalid timestamp')",
        "UPDATE package SET payload=json_set(payload,'$.data.versions[0].version_number',9)",
        "UPDATE package SET payload=json_remove(payload,'$.data.versions[0].version_number')",
        "UPDATE package SET payload=json_set(payload,'$.data.versions[0].name','obsolete')",
        "UPDATE package SET payload=json_set(payload,'$.unknown_field',1)",
        "UPDATE package SET payload=json_set(payload,'$.data.issues[0].current_version_id','00000000-0000-0000-0000-000000000000')",
        "CREATE VIEW executable AS SELECT * FROM package",
        "CREATE TRIGGER executable AFTER UPDATE ON package BEGIN DELETE FROM package; END",
    ].iter().enumerate() {
        let path=temp.path().join(format!("invalid-{index}.sqlite"));
        std::fs::copy(&package,&path).unwrap();
        let edit=SqlitePoolOptions::new().max_connections(1).connect_with(SqliteConnectOptions::new().filename(&path)).await.unwrap();
        sqlx::query(*mutation).execute(&edit).await.unwrap(); edit.close().await;
        assert!(import_project(&dest,&path,"NEW",&BTreeMap::new()).await.is_err(),"accepted mutation {index}");
    }
    assert_eq!(count(&dest, "projects").await, 0);
    import_project(&dest, &package, "NEW", &BTreeMap::new())
        .await
        .unwrap();
    let reordered = temp.path().join("reordered.sqlite");
    std::fs::copy(&package, &reordered).unwrap();
    let edit = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(SqliteConnectOptions::new().filename(&reordered))
        .await
        .unwrap();
    let payload: String = sqlx::query_scalar("SELECT payload FROM package")
        .fetch_one(&edit)
        .await
        .unwrap();
    let mut envelope: serde_json::Value = serde_json::from_str(&payload).unwrap();
    envelope["export_id"] = serde_json::json!(Uuid::new_v4());
    for field in [
        "issues",
        "versions",
        "statuses",
        "comments",
        "relationships",
        "tags",
        "issue_tags",
        "repositories",
        "missing_attachments",
    ] {
        envelope["data"][field].as_array_mut().unwrap().reverse();
    }
    sqlx::query("UPDATE package SET payload=?")
        .bind(serde_json::to_string(&envelope).unwrap())
        .execute(&edit)
        .await
        .unwrap();
    edit.close().await;
    assert!(
        import_project(&dest, &reordered, "DUP", &BTreeMap::new())
            .await
            .is_err()
    );
    // A former-format envelope fails before looking at its obsolete data layout.
    let prior = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO project_transfer_receipts VALUES(?,'prior-format-fingerprint',?,'{}')",
    )
    .bind(prior)
    .bind(Uuid::new_v4())
    .execute(&dest)
    .await
    .unwrap();
    for old in 1..=3 {
        let legacy = temp.path().join(format!("unsupported-{old}.sqlite"));
        std::fs::copy(&package, &legacy).unwrap();
        let edit = SqlitePoolOptions::new()
            .connect_with(SqliteConnectOptions::new().filename(&legacy))
            .await
            .unwrap();
        sqlx::query("UPDATE package SET payload=json_set(payload,'$.version',?,'$.data.versions[0].name','old name')")
            .bind(old).execute(&edit).await.unwrap();
        edit.close().await;
        let preview = inspect_package(&legacy).await.unwrap_err();
        let import = import_project(&dest, &legacy, "OLD", &BTreeMap::new())
            .await
            .unwrap_err();
        for error in [preview, import] {
            assert!(error.to_string().contains("only v4 is supported"));
        }
    }
    assert_eq!(count(&dest, "projects").await, 1);
    assert_eq!(count(&dest, "project_transfer_receipts").await, 2);
    assert_eq!(
        sqlx::query_scalar::<_, String>(
            "SELECT content_hash FROM project_transfer_receipts WHERE export_id=?"
        )
        .bind(prior)
        .fetch_one(&dest)
        .await
        .unwrap(),
        "prior-format-fingerprint"
    );

    // The original identity is rejected even if its content has changed.
    let changed_identity = temp.path().join("changed-identity.sqlite");
    std::fs::copy(&package, &changed_identity).unwrap();
    let edit = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(SqliteConnectOptions::new().filename(&changed_identity))
        .await
        .unwrap();
    sqlx::query(
        "UPDATE package SET payload=json_set(payload,'$.data.project.name','identity changed')",
    )
    .execute(&edit)
    .await
    .unwrap();
    edit.close().await;
    assert!(
        import_project(&dest, &changed_identity, "DUP", &BTreeMap::new())
            .await
            .is_err()
    );
    // A changed snapshot adds another Project without altering the first import.
    sqlx::query("UPDATE projects SET name='changed snapshot' WHERE id=?")
        .bind(project)
        .execute(&source)
        .await
        .unwrap();
    let changed = temp.path().join("changed.sqlite");
    export_project(&source, project, &changed).await.unwrap();
    import_project(&dest, &changed, "NEXT", &BTreeMap::new())
        .await
        .unwrap();
    let names: Vec<String> = sqlx::query_scalar("SELECT name FROM projects ORDER BY key")
        .fetch_all(&dest)
        .await
        .unwrap();
    assert_eq!(names, vec!["portable", "changed snapshot"]);
    source.close().await;
    dest.close().await;
}

async fn completed_run(
    pool: &SqlitePool,
    project: Uuid,
    issue: Uuid,
    repo: Uuid,
    status: &str,
) -> (Uuid, Uuid, Uuid) {
    let w = Uuid::new_v4();
    sqlx::query("INSERT INTO workspaces(id,branch) VALUES(?,'fixture')")
        .bind(w)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO local_workspace_links(workspace_id,project_id,issue_id) VALUES(?,?,?)",
    )
    .bind(w)
    .bind(project)
    .bind(issue)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO workspace_repos(id,workspace_id,repo_id,target_branch) VALUES(?,?,?,'main')",
    )
    .bind(Uuid::new_v4())
    .bind(w)
    .bind(repo)
    .execute(pool)
    .await
    .unwrap();
    let (r, s) = record_run(pool, w, issue, repo, status).await;
    (r, w, s)
}

async fn record_run(
    pool: &SqlitePool,
    w: Uuid,
    issue: Uuid,
    repo: Uuid,
    status: &str,
) -> (Uuid, Uuid) {
    let s = Uuid::new_v4();
    let r = Uuid::new_v4();
    let t = Uuid::new_v4();
    let a = Uuid::new_v4();
    sqlx::query("INSERT INTO sessions(id,workspace_id) VALUES(?,?)")
        .bind(s)
        .bind(w)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO agent_runs(id,session_id,workspace_id,request_id,idempotency_key,correlation_id,schema_version,payload_version,runtime_profile_id,provider_id,workspace_mode,workspace_path,status,request_envelope) VALUES(?,?,?,?,?,?,1,1,'fixture','fixture','shared_workspace','/old/unavailable',?,'{\"auth\":\"fixture-auth-excluded\",\"input\":{\"content\":\"fixture-injected-input-excluded\"}}')").bind(r).bind(s).bind(w).bind(Uuid::new_v4()).bind(r.to_string()).bind(Uuid::new_v4()).bind(status).execute(pool).await.unwrap();
    // The workflow retirement test seeds a database before the runtime cutover.
    let before_cutover: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('agent_turns') WHERE name='input_message')",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    sqlx::query(if before_cutover {
        "INSERT INTO agent_turns(id,agent_run_id,request_id,intent,input_message)
         SELECT ?,id,?,'initial',json_extract(request_envelope,'$.input') FROM agent_runs WHERE id=?"
    } else {
        "INSERT INTO agent_turns(id,request_id,intent,agent_run_id) VALUES(?,?,'initial',?)"
    })
    .bind(t)
    .bind(Uuid::new_v4())
    .bind(r)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO agent_run_attempts(id,agent_run_id,turn_id,request_id,idempotency_key,attempt_number,mode,transport,schema_version,payload_version,capability_snapshot,request_envelope) VALUES(?,?,?,?,?,1,'launch','in_process',1,1,'{}','{}')").bind(a).bind(r).bind(t).bind(Uuid::new_v4()).bind(a.to_string()).execute(pool).await.unwrap();
    sqlx::query("UPDATE agent_run_attempts SET status=? WHERE id=?")
        .bind(status)
        .bind(a)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO agent_run_state(agent_run_id,state_schema_version,reducer_version,last_run_attempt_id,last_run_attempt_number,last_event_sequence,status,state_json) VALUES(?,1,1,?,1,1,?,'{}')").bind(r).bind(a).bind(status).execute(pool).await.unwrap();
    use executors::runtime::*;
    let mut last_event = None;
    let mut last_sequence = 0;
    for (seq, payload) in [
        AgentEventPayload::Message {
            message: CanonicalMessage {
                message_id: Uuid::new_v4(),
                role: AgentRuntimeMessageRole::User,
                content: "completed user body".into(),
            },
            final_output: false,
        },
        AgentEventPayload::Message {
            message: CanonicalMessage {
                message_id: Uuid::new_v4(),
                role: AgentRuntimeMessageRole::Assistant,
                content: "completed final body /old/unavailable".into(),
            },
            final_output: true,
        },
        AgentEventPayload::Message {
            message: CanonicalMessage {
                message_id: Uuid::new_v4(),
                role: AgentRuntimeMessageRole::Assistant,
                content: "fixture-provider-commentary-excluded".into(),
            },
            final_output: false,
        },
        AgentEventPayload::Thinking {
            content: "fixture-thinking-excluded".into(),
        },
        AgentEventPayload::ToolCall {
            tool_call_id: None,
            tool_name: "fixture-tool".into(),
            status: AgentRuntimeToolStatus::Succeeded,
            arguments: Some(serde_json::json!({"auth":"fixture-tool-input-excluded"})),
            result: Some(serde_json::json!({"output":"fixture-tool-output-excluded"})),
        },
        AgentEventPayload::ProviderExtension {
            provider_namespace: "fixture".into(),
            provider_event: "raw".into(),
            payload: serde_json::json!({"auth":"fixture-provider-raw-excluded"}),
        },
    ]
    .into_iter()
    .enumerate()
    {
        let e = AgentEventEnvelope {
            schema_version: AGENT_EVENT_SCHEMA_VERSION,
            payload_version: AGENT_EVENT_PAYLOAD_VERSION,
            event_id: Uuid::new_v4(),
            session_id: s,
            agent_run_id: r,
            turn_id: t,
            run_attempt_id: a,
            run_attempt_number: 1,
            sequence: seq as u64 + 1,
            correlation_id: Uuid::new_v4(),
            timestamp: chrono::Utc::now(),
            native_refs: Vec::new(),
            payload,
        };
        last_event = Some(e.event_id);
        last_sequence = e.sequence;
        sqlx::query("INSERT INTO agent_events(event_id,session_id,agent_run_id,turn_id,run_attempt_id,run_attempt_number,sequence,correlation_id,schema_version,payload_version,event_envelope) VALUES(?,?,?,?,?,1,?,?,1,1,?)").bind(e.event_id).bind(s).bind(r).bind(t).bind(a).bind(e.sequence as i64).bind(e.correlation_id).bind(serde_json::to_string(&e).unwrap()).execute(pool).await.unwrap();
    }

    let state = RunState {
        state_schema_version: RUN_STATE_SCHEMA_VERSION,
        reducer_version: RUN_STATE_REDUCER_VERSION,
        session_id: s,
        agent_run_id: r,
        turn_id: t,
        status: serde_json::from_value(serde_json::json!(status)).unwrap(),
        projection_status: ProjectionStatus::Current,
        last_run_attempt_id: Some(a),
        last_run_attempt_number: 1,
        last_event_sequence: last_sequence,
        last_event_id: last_event,
        provider_session: None,
        terminal_output: None,
        last_error: None,
        goal: None,
        unknown_event_count: 0,
        updated_at: chrono::Utc::now(),
    };
    sqlx::query("UPDATE agent_run_state SET state_json=?,last_event_sequence=?,last_event_id=? WHERE agent_run_id=?").bind(serde_json::to_string(&state).unwrap()).bind(last_sequence as i64).bind(last_event).bind(r).execute(pool).await.unwrap();
    let manifest = utils::repository_memory::ChangeManifest {
        version: 1,
        event_id: r,
        repository_id: repo,
        workspace_id: w,
        task_id: Some(issue),
        created_at: chrono::Utc::now(),
        base_commit: "a".repeat(40),
        source_commit: "b".repeat(40),
        target_branch: Some("main".into()),
        changed_paths: vec!["src/example.rs".into()],
        semantics: utils::repository_memory::SemanticChanges {
            goal: "portable goal".into(),
            summary: "portable semantic Manifest".into(),
            ..Default::default()
        },
    };
    sqlx::query("INSERT INTO repository_change_manifests(repository_id,id,workspace_id,payload) VALUES(?,?,?,?)").bind(repo).bind(r).bind(w).bind(serde_json::to_string(&manifest).unwrap()).execute(pool).await.unwrap();
    (r, s)
}

#[tokio::test]
async fn completed_display_history_is_opt_in_read_only_and_reopens_without_old_root() {
    use db::project_transfer::{
        export_project_with_options, inspect_package, list_imported_history,
    };
    let source_dir = tempfile::tempdir().unwrap();
    let dest_dir = tempfile::tempdir().unwrap();
    let source = database(&source_dir.path().join("source.sqlite")).await;
    let (p, _, issue) = project(&source, "HISTORY", "history source").await;
    let (other, _, other_issue) = project(&source, "OTHER", "foreign project").await;
    let rp = repo(&source, &source_dir.path().join("git")).await;
    link(&source, p, rp).await;
    link(&source, other, rp).await;
    let (run, workspace, session) = completed_run(&source, p, issue, rp, "succeeded").await;
    let (_, running_workspace, _) = completed_run(&source, p, issue, rp, "running").await;
    let (_, foreign_workspace, _) =
        completed_run(&source, other, other_issue, rp, "succeeded").await;
    // Existing Workspace ownership survives removal from the Project preset.
    sqlx::query("DELETE FROM project_repos WHERE project_id=? AND repo_id=?")
        .bind(p)
        .bind(rp)
        .execute(&source)
        .await
        .unwrap();
    let mut private_paths = Vec::new();
    for (owner, name) in [
        (workspace, "workspace-only.txt"),
        (running_workspace, "running-workspace.txt"),
        (foreign_workspace, "foreign-workspace.txt"),
    ] {
        let attachment = Uuid::new_v4();
        let private_path = source_dir.path().join(format!("{attachment}_private.txt"));
        std::fs::write(&private_path, b"fixture workspace attachment bytes").unwrap();
        sqlx::query(
            "INSERT INTO attachments(id,workspace_id,file_path,original_name,size_bytes,hash)
             VALUES(?,?,?,?,42,'fixture-workspace-attachment-hash')",
        )
        .bind(attachment)
        .bind(owner)
        .bind(private_path.to_str().unwrap())
        .bind(name)
        .execute(&source)
        .await
        .unwrap();
        private_paths.push(private_path);
    }
    let package = dest_dir.path().join("history.sqlite");
    export_project_with_options(&source, p, &package, true)
        .await
        .unwrap();
    let preview = inspect_package(&package).await.unwrap();
    assert!(preview.history_included);
    assert_eq!(preview.history_count, 1);
    assert_eq!(preview.manifest_count, 1);
    assert_eq!(preview.repositories[0].source_id, rp);
    assert_eq!(preview.missing_attachments.len(), 1);
    assert_eq!(preview.missing_attachments[0].name, "workspace-only.txt");
    assert_eq!(preview.missing_attachments[0].size_bytes, Some(42));
    let package_bytes = std::fs::read(&package).unwrap();
    let raw = String::from_utf8_lossy(&package_bytes);
    for path in private_paths {
        assert!(!raw.contains(path.to_str().unwrap()));
    }
    assert!(!raw.contains("fixture workspace attachment bytes"));
    assert!(!raw.contains("fixture-workspace-attachment-hash"));
    let opt_out = dest_dir.path().join("without-conversations.sqlite");
    export_project(&source, p, &opt_out).await.unwrap();
    let excluded_preview = inspect_package(&opt_out).await.unwrap();
    assert!(!excluded_preview.history_included);
    assert_eq!(excluded_preview.missing_attachments.len(), 1);
    assert_eq!(
        excluded_preview.missing_attachments[0].name,
        "workspace-only.txt"
    );
    // Ledger terminal alone is insufficient when latest attempt is still active.
    sqlx::query("UPDATE agent_run_attempts SET status='running' WHERE agent_run_id=?")
        .bind(run)
        .execute(&source)
        .await
        .unwrap();
    let inconsistent = dest_dir.path().join("inconsistent.sqlite");
    export_project_with_options(&source, p, &inconsistent, true)
        .await
        .unwrap();
    assert_eq!(
        inspect_package(&inconsistent).await.unwrap().history_count,
        0
    );
    sqlx::query("UPDATE agent_run_attempts SET status='succeeded' WHERE agent_run_id=?")
        .bind(run)
        .execute(&source)
        .await
        .unwrap();

    for (index,mutation) in [
        "UPDATE agent_run_state SET state_json=json_set(state_json,'$.status','running') WHERE agent_run_id=?",
        "UPDATE agent_run_state SET state_json='{}' WHERE agent_run_id=?",
    ].into_iter().enumerate(){
        let before:String=sqlx::query_scalar("SELECT state_json FROM agent_run_state WHERE agent_run_id=?").bind(run).fetch_one(&source).await.unwrap();
        sqlx::query(mutation).bind(run).execute(&source).await.unwrap();
        let path=dest_dir.path().join(format!("broken-state-{index}.sqlite"));export_project_with_options(&source,p,&path,true).await.unwrap();let preview=inspect_package(&path).await.unwrap();assert_eq!(preview.history_count,0);assert_eq!(preview.manifest_count,0);
        sqlx::query("UPDATE agent_run_state SET state_json=? WHERE agent_run_id=?").bind(before).bind(run).execute(&source).await.unwrap();
    }
    let destination_path = dest_dir.path().join("destination.sqlite");
    let destination = database(&destination_path).await;
    let dest_repo = repo(&destination, &dest_dir.path().join("git")).await;
    let mapping = BTreeMap::from([(rp, dest_repo)]);
    let imported = import_project(&destination, &package, "PORT", &mapping)
        .await
        .unwrap();
    let excluded = import_project(&destination, &opt_out, "NOCHAT", &mapping)
        .await
        .unwrap();
    assert_eq!(count(&destination, "agent_runs").await, 0);
    assert_eq!(count(&destination, "agent_process_registry").await, 0);
    source.close().await;
    source_dir.close().unwrap();
    destination.close().await;
    let destination = database(&destination_path).await;
    let history = list_imported_history(&destination, imported.project_id)
        .await
        .unwrap();
    assert_eq!(history.len(), 1);
    let h = &history[0];
    assert_ne!(h.run_id, run);
    assert_ne!(h.workspace_id, workspace);
    assert_ne!(h.session_id, session);
    assert_ne!(h.issue_id, issue);
    assert_eq!(h.messages.len(), 2);
    assert_eq!(
        h.messages[1].content,
        "completed final body /old/unavailable"
    );
    assert_eq!(h.manifests[0].id, h.run_id);
    assert_eq!(h.manifests[0].repo_id, dest_repo);
    assert_eq!(
        h.manifests[0].semantics.summary,
        "portable semantic Manifest"
    );
    let json = serde_json::to_string(&history).unwrap();
    for excluded in [
        "fixture-auth-excluded",
        "fixture-injected-input-excluded",
        "fixture-provider-commentary-excluded",
        "fixture-thinking-excluded",
        "fixture-tool-input-excluded",
        "fixture-tool-output-excluded",
        "fixture-provider-raw-excluded",
    ] {
        assert!(!json.contains(excluded));
    }
    let no_chat = list_imported_history(&destination, excluded.project_id)
        .await
        .unwrap();
    assert_eq!(no_chat.len(), 1);
    assert!(no_chat[0].messages.is_empty());
    assert_eq!(no_chat[0].manifests.len(), 1);
    // A re-export remains display-only and can be read without original sources.
    let reexport = dest_dir.path().join("reexport.sqlite");
    export_project_with_options(&destination, imported.project_id, &reexport, true)
        .await
        .unwrap();
    let reexport_preview = inspect_package(&reexport).await.unwrap();
    assert_eq!(reexport_preview.history_count, 1);
    assert_eq!(
        reexport_preview.missing_attachments[0].name,
        "workspace-only.txt"
    );
}

#[tokio::test]
async fn attachment_summaries_follow_selected_chat_origins_after_relink() {
    use db::project_transfer::{export_project_with_options, inspect_package};

    let temp = tempfile::tempdir().unwrap();
    let source = database(&temp.path().join("source.sqlite")).await;
    let (other_project, _, foreign_issue) = project(&source, "OTHER", "foreign source").await;
    let (project, status, first_issue) = project(&source, "SOURCE", "transfer source").await;
    let repository = repo(&source, &temp.path().join("git")).await;
    link(&source, project, repository).await;
    link(&source, other_project, repository).await;
    let (_, selected, _) =
        completed_run(&source, project, first_issue, repository, "succeeded").await;
    let (_, unselected, _) =
        completed_run(&source, project, first_issue, repository, "running").await;
    let (_, foreign, _) = completed_run(
        &source,
        other_project,
        foreign_issue,
        repository,
        "succeeded",
    )
    .await;
    let current_issue = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO local_issues(id,project_id,issue_number,simple_id,status_id,title,sort_order)
         VALUES(?,?,2,'SOURCE-2',?,'Current workspace issue',1)",
    )
    .bind(current_issue)
    .bind(project)
    .bind(status)
    .execute(&source)
    .await
    .unwrap();

    // Record the old chat origin before relinking the Workspace.
    for (issue, owner, chat_origin, name, size) in [
        (None, Some(selected), None, "workspace.txt", 14),
        (
            Some(first_issue),
            None,
            Some(selected),
            "earlier-chat.txt",
            31,
        ),
        (Some(first_issue), None, None, "direct-issue.txt", 48),
        (
            Some(first_issue),
            None,
            Some(unselected),
            "unselected-chat.txt",
            52,
        ),
        (
            Some(foreign_issue),
            None,
            Some(foreign),
            "foreign-chat.txt",
            67,
        ),
        // An inconsistent provenance row must still be checked against the
        // owner Issue's Project even when its chat Workspace is selected.
        (
            Some(foreign_issue),
            None,
            Some(selected),
            "foreign-owner.txt",
            81,
        ),
    ] {
        let id = Uuid::new_v4();
        let path = temp.path().join(format!("{id}-private-attachment-path"));
        std::fs::write(&path, "fixture-private-attachment-content").unwrap();
        sqlx::query(
            "INSERT INTO attachments(id,issue_id,workspace_id,chat_workspace_id,file_path,original_name,size_bytes,hash)
             VALUES(?,?,?,?,?,?,?,'fixture-private-attachment-hash')",
        )
        .bind(id)
        .bind(issue)
        .bind(owner)
        .bind(chat_origin)
        .bind(path.to_str().unwrap())
        .bind(name)
        .bind(size)
        .execute(&source)
        .await
        .unwrap();
    }
    sqlx::query("UPDATE local_workspace_links SET issue_id=? WHERE workspace_id=?")
        .bind(current_issue)
        .bind(selected)
        .execute(&source)
        .await
        .unwrap();
    // The earlier run carries a Manifest for the old Issue. Without
    // conversation text, only the two valid current-Issue Manifests select runs.
    for _ in 0..2 {
        record_run(&source, selected, current_issue, repository, "succeeded").await;
    }
    sqlx::query(
        "INSERT INTO attachments(id,issue_id,chat_workspace_id,file_path,original_name,size_bytes,hash)
         VALUES(?,?,?,'https://fixture.invalid/private-attachment-url','current-chat.txt',97,'fixture-private-attachment-hash')",
    )
    .bind(Uuid::new_v4())
    .bind(current_issue)
    .bind(selected)
    .execute(&source)
    .await
    .unwrap();

    for include_history in [false, true] {
        let package = temp
            .path()
            .join(format!("history-{include_history}.sqlite"));
        export_project_with_options(&source, project, &package, include_history)
            .await
            .unwrap();
        let preview = inspect_package(&package).await.unwrap();
        assert_eq!(preview.history_included, include_history);
        assert_eq!(preview.history_count, if include_history { 3 } else { 2 });
        let mut summaries: Vec<_> = preview
            .missing_attachments
            .iter()
            .map(|summary| (summary.name.as_str(), summary.size_bytes))
            .collect();
        summaries.sort_unstable();
        assert_eq!(
            summaries,
            [
                ("current-chat.txt", Some(97)),
                ("earlier-chat.txt", Some(31)),
                ("workspace.txt", Some(14)),
            ]
        );
        let bytes = std::fs::read(&package).unwrap();
        let raw = String::from_utf8_lossy(&bytes);
        for excluded in [
            "fixture-private-attachment-content",
            "private-attachment-path",
            "https://fixture.invalid/private-attachment-url",
            "fixture-private-attachment-hash",
        ] {
            assert!(!raw.contains(excluded), "export leaks {excluded}");
        }
    }
}

#[tokio::test]
async fn portable_history_rejects_untrusted_closure_and_rolls_back() {
    use db::project_transfer::export_project_with_options;
    let temp = tempfile::tempdir().unwrap();
    let source = database(&temp.path().join("source.sqlite")).await;
    let (p, _, issue) = project(&source, "SRC", "history source").await;
    let rp = repo(&source, &temp.path().join("git")).await;
    link(&source, p, rp).await;
    completed_run(&source, p, issue, rp, "succeeded").await;
    let package = temp.path().join("history.sqlite");
    export_project_with_options(&source, p, &package, true)
        .await
        .unwrap();
    let dest = database(&temp.path().join("destination.sqlite")).await;
    let dr = repo(&dest, &temp.path().join("dest-git")).await;
    let map = BTreeMap::from([(rp, dr)]);
    for (index,mutation) in [
        "UPDATE package SET payload=json_set(payload,'$.data.history[0].issue_id','00000000-0000-0000-0000-000000000001')",
        "UPDATE package SET payload=json_set(payload,'$.data.history[0].run_id',json_extract(payload,'$.data.issues[0].id'))",
        "UPDATE package SET payload=json_set(payload,'$.data.history[0].session_id',json_extract(payload,'$.data.history[0].workspace_id'))",
        "UPDATE package SET payload=json_set(payload,'$.data.history[0].status','running')",
        "UPDATE package SET payload=json_set(payload,'$.data.history[0].messages[0].role','tool')",
        "UPDATE package SET payload=json_set(payload,'$.data.history[0].messages[0].auth','fixture-unknown-auth')",
        "UPDATE package SET payload=json_set(payload,'$.data.history[0].manifests[0].repo_id','00000000-0000-0000-0000-000000000001')",
        "UPDATE package SET payload=json_set(payload,'$.data.history[0].manifests[0].semantics.auth','fixture-unknown-auth')",
        "UPDATE package SET payload=json_set(payload,'$.data.history[0].manifests[0].changed_paths[0]','../escape')",
    ].into_iter().enumerate(){let path=temp.path().join(format!("bad-history-{index}.sqlite"));std::fs::copy(&package,&path).unwrap();let edit=SqlitePoolOptions::new().max_connections(1).connect_with(SqliteConnectOptions::new().filename(&path)).await.unwrap();sqlx::query(mutation).execute(&edit).await.unwrap();edit.close().await;assert!(import_project(&dest,&path,"BAD",&map).await.is_err(),"accepted mutation {index}");assert_eq!(count(&dest,"projects").await,0);assert_eq!(count(&dest,"project_transfer_history").await,0);}
    // Failure after the normal Project/Issue inserts still rolls back everything.
    sqlx::query("CREATE TRIGGER fail_history BEFORE INSERT ON project_transfer_history BEGIN SELECT RAISE(ABORT,'fixture history failure'); END").execute(&dest).await.unwrap();
    assert!(import_project(&dest, &package, "BAD", &map).await.is_err());
    assert_eq!(count(&dest, "projects").await, 0);
    assert_eq!(count(&dest, "project_transfer_receipts").await, 0);
}

#[tokio::test]
async fn v4_package_adopts_confirmed_statuses_and_preserves_same_name_manual_column() {
    let temp = tempfile::tempdir().unwrap();
    let source = database(&temp.path().join("source.sqlite")).await;
    let destination = database(&temp.path().join("destination.sqlite")).await;
    let project = uuid!("2e066b19-db27-4b8a-943e-ea097aa601c3");
    sqlx::query("INSERT INTO projects(id,name,key) VALUES(?,'Legacy LVK','LVK')")
        .bind(project)
        .execute(&source)
        .await
        .unwrap();

    let manual = Uuid::new_v4();
    let columns = [
        (
            uuid!("a5c46ad0-8877-4a40-92b1-6cf0da2ca939"),
            "Not Started",
            "blue",
            false,
        ),
        (
            uuid!("a5e9a3f7-9ea5-45e1-a6a7-9ca39d0a5078"),
            "To Do",
            "orange",
            false,
        ),
        (
            uuid!("07ebedbd-0153-4745-8433-616c5612835e"),
            "Done",
            "recolored",
            false,
        ),
        (
            uuid!("e07a3c96-db2f-40e7-9c50-e8f671524573"),
            "Cancelled",
            "gray",
            true,
        ),
        (manual, "Done", "145 63% 42%", true),
    ];
    for (index, (status, name, color, hidden)) in columns.into_iter().enumerate() {
        sqlx::query("INSERT INTO local_project_statuses(id,project_id,name,color,sort_order,hidden) VALUES(?,?,?,?,?,?)")
            .bind(status).bind(project).bind(name).bind(color).bind(index as i32).bind(hidden)
            .execute(&source).await.unwrap();
        sqlx::query("INSERT INTO local_issues(id,project_id,issue_number,simple_id,status_id,title,description,priority,sort_order,archived) VALUES(?,?,?,?,?,?,'legacy body','low',0,?)")
            .bind(Uuid::new_v4()).bind(project).bind(index as i32 + 1)
            .bind(format!("LVK-{}", index + 1)).bind(status).bind(format!("Issue {index}"))
            .bind(status == manual).execute(&source).await.unwrap();
    }

    let package = temp.path().join("project-v4.sqlite");
    export_project(&source, project, &package).await.unwrap();

    let report = import_project(&destination, &package, "COPY", &BTreeMap::new())
        .await
        .unwrap();
    #[derive(sqlx::FromRow)]
    struct ImportedIssue {
        status_id: Uuid,
        kind: Option<String>,
        name: String,
        color: String,
        hidden: bool,
        description: String,
        priority: String,
        archived: bool,
    }
    let rows: Vec<ImportedIssue> = sqlx::query_as(
        "SELECT s.id AS status_id,s.kind,s.name,s.color,s.hidden,i.description,i.priority,i.archived
         FROM local_issues i JOIN local_project_statuses s ON s.id=i.status_id
         WHERE i.project_id=? ORDER BY i.issue_number",
    )
    .bind(report.project_id)
    .fetch_all(&destination)
    .await
    .unwrap();
    let manual_label = format!("Done (custom {})", manual.simple());
    for (row, ((source_status, _, color, hidden), (kind, name))) in
        rows.iter().zip(columns.into_iter().zip([
            (Some("ready"), "Ready"),
            (Some("todo"), "TODO"),
            (Some("done"), "Done"),
            (Some("cancelled"), "Cancelled"),
            (None, manual_label.as_str()),
        ]))
    {
        assert_ne!(row.status_id, source_status);
        assert_eq!(row.kind.as_deref(), kind);
        assert_eq!(
            (row.name.as_str(), row.color.as_str(), row.hidden),
            (name, color, hidden)
        );
        assert_eq!(
            (
                row.description.as_str(),
                row.priority.as_str(),
                row.archived
            ),
            ("legacy body", "low", source_status == manual)
        );
    }
    assert_eq!(rows.len(), columns.len());
    assert_eq!(count(&destination, "local_project_statuses").await, 7);
}

async fn acceptance_package_payload(path: &Path) -> serde_json::Value {
    let pool = SqlitePoolOptions::new()
        .connect_with(SqliteConnectOptions::new().filename(path).read_only(true))
        .await
        .unwrap();
    let payload: String = sqlx::query_scalar("SELECT payload FROM package")
        .fetch_one(&pool)
        .await
        .unwrap();
    pool.close().await;
    serde_json::from_str(&payload).unwrap()
}

#[tokio::test]
async fn numbered_transfer_preserves_adoption_and_result_timestamps() {
    let temp = tempfile::tempdir().unwrap();
    let source = database(&temp.path().join("source.sqlite")).await;
    let destination = database(&temp.path().join("destination.sqlite")).await;
    let (project, _, issue) = project(&source, "SRC", "transfer acceptance").await;
    let first: Uuid = sqlx::query_scalar("SELECT current_version_id FROM local_issues WHERE id=?")
        .bind(issue)
        .fetch_one(&source)
        .await
        .unwrap();
    let second = Uuid::from_u128(1);
    let third = Uuid::from_u128(2);
    let repos = BTreeMap::new();
    for (id, number, body) in [(second, 2, "earlier body"), (third, 3, "current body")] {
        sqlx::query(
            "INSERT INTO issue_versions(id,issue_id,version_number,description) VALUES(?,?,?,?)",
        )
        .bind(id)
        .bind(issue)
        .bind(number)
        .bind(body)
        .execute(&source)
        .await
        .unwrap();
    }
    sqlx::query("UPDATE issue_versions SET acceptance_criteria='expected',acceptance_result='reviewed judgment',acceptance_result_updated_at='2026-01-01T01:02:03.004Z', revision=4 WHERE id=?")
        .bind(second).execute(&source).await.unwrap();
    sqlx::query("UPDATE issue_versions SET acceptance_result_updated_at='2026-01-01T01:02:03.005Z' WHERE id=?")
        .bind(third).execute(&source).await.unwrap();
    sqlx::query(
        "UPDATE local_issues SET current_version_id=?,description='current body' WHERE id=?",
    )
    .bind(third)
    .bind(issue)
    .execute(&source)
    .await
    .unwrap();
    let v4 = temp.path().join("v4.sqlite");
    export_project(&source, project, &v4).await.unwrap();
    let payload = acceptance_package_payload(&v4).await;
    assert_eq!(payload["version"], 4);
    assert!(
        payload["data"]["versions"]
            .as_array()
            .unwrap()
            .iter()
            .all(|v| v.get("name").is_none())
    );
    let report = import_project(&destination, &v4, "V4", &repos)
        .await
        .unwrap();
    assert!(
        import_project(&destination, &v4, "RETRY", &repos)
            .await
            .is_err()
    );

    let rows = |project_id| {
        sqlx::query_as::<_, (i64, Option<String>, Option<String>, Option<String>, Option<String>, bool)>(
        "SELECT v.version_number,v.description,v.acceptance_criteria,v.acceptance_result,v.acceptance_result_updated_at,v.id=i.current_version_id
         FROM issue_versions v JOIN local_issues i ON i.id=v.issue_id WHERE i.project_id=? ORDER BY v.version_number",
    ).bind(project_id).fetch_all(&destination)
    };
    let normal = rows(report.project_id).await.unwrap();
    assert_eq!(normal.iter().map(|v| v.0).collect::<Vec<_>>(), [1, 2, 3]);
    assert_eq!(normal[1].1.as_deref(), Some("earlier body"));
    assert_eq!(normal[1].2.as_deref(), Some("expected"));
    assert_eq!(normal[1].3.as_deref(), Some("reviewed judgment"));
    assert_eq!(normal[1].4.as_deref(), Some("2026-01-01T01:02:03.004Z"));
    assert!(!normal[1].5);
    assert_eq!(normal[2].1.as_deref(), Some("current body"));
    assert_eq!(normal[2].3, None);
    assert_eq!(normal[2].4.as_deref(), Some("2026-01-01T01:02:03.005Z"));
    assert!(normal[2].5);
    assert!(
        sqlx::query("PRAGMA foreign_key_check")
            .fetch_all(&destination)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        sqlx::query_scalar::<_, Option<Uuid>>("SELECT id FROM issue_versions WHERE id=?")
            .bind(first)
            .fetch_optional(&destination)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn workflow_retirement_preserves_project_package_and_publication() {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    let all = sqlx::migrate!("./migrations");
    let mut previous = sqlx::migrate!("./migrations");
    previous.migrations = std::borrow::Cow::Owned(
        all.iter()
            .filter(|m| m.version < 20261210000000)
            .cloned()
            .collect(),
    );
    previous.run(&pool).await.unwrap();
    let paths = tempfile::tempdir().unwrap();
    let (project, _, issue) = project(&pool, "WIKI", "Retained issue").await;
    let repo = repo(&pool, paths.path()).await;
    link(&pool, project, repo).await;
    let (run, workspace, session) = completed_run(&pool, project, issue, repo, "succeeded").await;
    let parent = Uuid::new_v4();
    let definition = Uuid::new_v4();
    // Rows written by the retired dispatcher carry additional attribution.
    // Keep the original canonical event intact and readable after cutover.
    sqlx::query("UPDATE agent_events SET event_envelope=json_set(event_envelope,'$.orchestration_run_id',?,'$.orchestration_node_execution_id',?) WHERE agent_run_id=?")
        .bind(parent.to_string()).bind(Uuid::new_v4().to_string()).bind(run).execute(&pool).await.unwrap();
    sqlx::query(
        "INSERT INTO workflows(id,name,source,graph_json) VALUES (?,'old preset','system','{}')",
    )
    .bind(definition)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO workflow_runs(id,workspace_id,repository_id,workflow_id,trigger_source,input_text,status) VALUES(?,?,?,?,'openwiki_bootstrap','','running')")
        .bind(parent).bind(workspace).bind(repo).bind(definition).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO node_executions(id,run_id,node_id,node_type,status,agent_run_id) VALUES(?,?,'writer','agent','succeeded',?)")
        .bind(Uuid::new_v4()).bind(parent).bind(run).execute(&pool).await.unwrap();
    sqlx::query("UPDATE workspaces SET usage='execution_only',execution_owner=? WHERE id=?")
        .bind(
            serde_json::json!({"kind":"openwiki_bootstrap","repository_id":repo,"run_id":parent})
                .to_string(),
        )
        .bind(workspace)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO generated_issue_workspaces(workspace_id,issue_id,project_id,repository_id,owner_kind,owner_run_id) VALUES(?,?,?,?,'openwiki_bootstrap',?)")
        .bind(workspace).bind(issue).bind(project).bind(repo).bind(parent.to_string()).execute(&pool).await.unwrap();

    let assert_blocked = || async {
        let error = db::run_migrations(&pool).await.unwrap_err();
        assert!(
            error
                .to_string()
                .contains("finish_or_cancel_workflow_before_upgrade"),
            "{error}"
        );
    };
    assert_blocked().await;
    sqlx::query("UPDATE workflow_runs SET status='succeeded' WHERE id=?")
        .bind(parent)
        .execute(&pool)
        .await
        .unwrap();
    let publication = serde_json::json!({"run_id":parent,"target_branch":"main","source_commit":"a".repeat(40),"maintenance_commit":"b".repeat(40),"no_op":false}).to_string();
    sqlx::query("INSERT INTO repository_wiki_publications(repository_id,id,payload) VALUES(?,?,?)")
        .bind(repo)
        .bind(parent)
        .bind(&publication)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO repository_wiki_state(repository_id,payload) VALUES(?,?)")
        .bind(repo)
        .bind(serde_json::json!({"bootstrap":{"workflow_run_id":parent}}).to_string())
        .execute(&pool)
        .await
        .unwrap();
    assert_blocked().await;
    sqlx::query("UPDATE repository_wiki_state SET payload=json_remove(payload,'$.bootstrap')")
        .execute(&pool)
        .await
        .unwrap();

    let process = Uuid::new_v4();
    sqlx::query("INSERT INTO execution_processes(id,session_id,run_reason,status) VALUES(?,?,'setupscript','running')")
        .bind(process).bind(session).execute(&pool).await.unwrap();
    assert_blocked().await;
    sqlx::query("UPDATE execution_processes SET status='completed' WHERE id=?")
        .bind(process)
        .execute(&pool)
        .await
        .unwrap();

    // A parked preset with no writer can be discarded. A terminal Wiki
    // failure remains visible on its own Workspace without inventing an AgentRun.
    sqlx::query("INSERT INTO workflow_runs(id,workflow_id,issue_id,input_text,status) VALUES(?,?,?,'','awaiting_human')")
        .bind(Uuid::new_v4()).bind(definition).bind(issue).execute(&pool).await.unwrap();
    let failed_workspace = Uuid::new_v4();
    let failed_parent = Uuid::new_v4();
    sqlx::query("INSERT INTO workspaces(id,branch,usage,execution_owner) VALUES(?,'failed-wiki','execution_only',?)")
        .bind(failed_workspace).bind(serde_json::json!({"kind":"openwiki_bootstrap","repository_id":repo,"run_id":failed_parent}).to_string()).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO workflow_runs(id,workspace_id,repository_id,workflow_id,trigger_source,input_text,status,error_text) VALUES(?,?,?,?,'openwiki_bootstrap','','failed','source advanced')")
        .bind(failed_parent).bind(failed_workspace).bind(repo).bind(definition).execute(&pool).await.unwrap();
    let preparation_workspace = Uuid::new_v4();
    let saved_result = serde_json::json!({
        "status":"failed", "completed_at":"2026-10-01T00:00:00Z",
        "error":"setup interrupted", "wiki_commit":null, "no_op":false
    });
    sqlx::query("INSERT INTO workspaces(id,branch,execution_owner) VALUES(?,'preparation',?)")
        .bind(preparation_workspace).bind(serde_json::json!({"kind":"openwiki_bootstrap","repository_id":repo,"run_id":null,"result":saved_result}).to_string()).execute(&pool).await.unwrap();
    let package_data = |name: &'static str| {
        let path = paths.path().join(name);
        let pool = &pool;
        async move {
            db::project_transfer::export_project_with_options(pool, project, &path, true)
                .await
                .unwrap();
            acceptance_package_payload(&path).await["data"].clone()
        }
    };
    let before = package_data("before.sqlite").await;
    assert!(before.to_string().contains("completed final body"));
    assert!(before.to_string().contains("portable semantic Manifest"));
    db::run_migrations(&pool).await.unwrap();
    let failure = db::models::workspace::Workspace::find_by_id(&pool, failed_workspace)
        .await
        .unwrap()
        .unwrap();
    assert!(!failure.is_execution_only());
    let owner = failure.execution_owner.unwrap().0;
    assert_eq!(owner.kind, db::models::workspace_usage::OPENWIKI_SYNC);
    assert_eq!(owner.repository_id, Some(repo));
    assert!(owner.run_id.is_none());
    let result = owner.result.unwrap();
    assert_eq!(
        result.status,
        db::models::workspace_usage::WorkspaceExecutionTerminalStatus::Failed
    );
    assert_eq!(result.error.as_deref(), Some("source advanced"));
    let retained: sqlx::types::Json<serde_json::Value> = sqlx::query_scalar(
        "SELECT json_extract(execution_owner,'$.result') FROM workspaces WHERE id=?",
    )
    .bind(preparation_workspace)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(retained.0, saved_result);
    assert_eq!(package_data("after.sqlite").await, before);
    assert_eq!(
        sqlx::query_scalar::<_, String>(
            "SELECT payload FROM repository_wiki_publications WHERE id=?"
        )
        .bind(parent)
        .fetch_one(&pool)
        .await
        .unwrap(),
        publication
    );
    let state: (String, Option<String>) =
        sqlx::query_as("SELECT usage,execution_owner FROM workspaces WHERE id=?")
            .bind(workspace)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(state, ("interactive".into(), None));
    assert_eq!(count(&pool, "generated_issue_workspaces").await, 0);
    assert_eq!(count(&pool, "agent_runs").await, 1);
    assert!(
        sqlx::query("PRAGMA foreign_key_check")
            .fetch_all(&pool)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        sqlx::query_scalar::<_, String>("PRAGMA integrity_check")
            .fetch_one(&pool)
            .await
            .unwrap(),
        "ok"
    );
}
