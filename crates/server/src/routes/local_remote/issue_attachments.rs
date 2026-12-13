//! Project- and Issue-scoped access to Issue originals.
use axum::{
    Router,
    extract::{DefaultBodyLimit, Multipart, Path, State},
    response::{Json, Response},
    routing::get,
};
use db::models::file::File;
use deployment::Deployment;
use sqlx::SqlitePool;
use utils::response::ApiResponse;
use uuid::Uuid;

use crate::{
    DeploymentImpl,
    error::ApiError,
    routes::attachments::{AttachmentResponse, read_upload, serve_file_record},
};

pub(crate) async fn require_issue(
    pool: &SqlitePool,
    project: Uuid,
    issue: Uuid,
) -> Result<(), ApiError> {
    let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM local_issues i JOIN projects p ON p.id=i.project_id WHERE i.id=? AND i.project_id=?)")
        .bind(issue).bind(project).fetch_one(pool).await?;
    if !exists {
        return Err(ApiError::BadRequest(
            "Issue not found in this Project".into(),
        ));
    }
    Ok(())
}

pub(crate) async fn files(
    pool: &SqlitePool,
    project: Uuid,
    issue: Uuid,
    after: Option<Uuid>,
    limit: i64,
) -> Result<Vec<File>, ApiError> {
    require_issue(pool, project, issue).await?;
    let sequence: Option<i64> = match after {
        Some(id) => Some(find(pool, project, issue, id).await?.sequence),
        None => None,
    };
    Ok(sqlx::query_as(
        "SELECT a.*, EXISTS(SELECT 1 FROM attachment_cleanup c WHERE c.id=a.id) AS deletion_pending
         FROM attachments a JOIN local_issues i ON i.id=a.issue_id
         WHERE a.issue_id=? AND i.project_id=? AND a.sequence>?
         ORDER BY a.sequence LIMIT ?",
    )
    .bind(issue)
    .bind(project)
    .bind(sequence.unwrap_or(0))
    .bind(limit)
    .fetch_all(pool)
    .await?)
}

pub(crate) async fn find(
    pool: &SqlitePool,
    project: Uuid,
    issue: Uuid,
    attachment: Uuid,
) -> Result<File, ApiError> {
    require_issue(pool, project, issue).await?;
    sqlx::query_as(
        "SELECT a.*, EXISTS(SELECT 1 FROM attachment_cleanup c WHERE c.id=a.id) AS deletion_pending
         FROM attachments a JOIN local_issues i ON i.id=a.issue_id
         WHERE a.issue_id=? AND a.id=? AND i.project_id=?",
    )
    .bind(issue)
    .bind(attachment)
    .bind(project)
    .fetch_optional(pool)
    .await?
    .ok_or_else(|| ApiError::BadRequest("Attachment not found in this Issue".into()))
}

async fn list(
    State(d): State<DeploymentImpl>,
    Path((project, issue)): Path<(Uuid, Uuid)>,
) -> Result<Json<ApiResponse<Vec<AttachmentResponse>>>, ApiError> {
    Ok(Json(ApiResponse::success(
        files(&d.db().pool, project, issue, None, -1)
            .await?
            .into_iter()
            .map(AttachmentResponse::from_file)
            .collect(),
    )))
}
async fn upload(
    State(d): State<DeploymentImpl>,
    Path((project, issue)): Path<(Uuid, Uuid)>,
    multipart: Multipart,
) -> Result<Json<ApiResponse<AttachmentResponse>>, ApiError> {
    let (name, data) = read_upload(multipart).await?;
    let file = d
        .file()
        .store_issue_file(&data, &name, project, issue)
        .await?;
    Ok(Json(ApiResponse::success(AttachmentResponse::from_file(
        file,
    ))))
}

async fn download(
    State(d): State<DeploymentImpl>,
    Path((project, issue, attachment)): Path<(Uuid, Uuid, Uuid)>,
) -> Result<Response, ApiError> {
    let record = find(&d.db().pool, project, issue, attachment).await?;
    serve_file_record(&d, record)
}
pub(crate) fn router() -> Router<DeploymentImpl> {
    Router::new()
        .route(
            "/projects/{project_id}/issues/{issue_id}/attachments",
            get(list)
                .post(upload)
                .layer(DefaultBodyLimit::max(20 * 1024 * 1024)),
        )
        .route(
            "/projects/{project_id}/issues/{issue_id}/attachments/{attachment_id}/file",
            get(download),
        )
}

#[cfg(test)]
#[tokio::test]
#[ignore = "run alone in a fresh lvk-issue-attachments-* local instance"]
async fn isolated_issue_attachment_http() -> anyhow::Result<()> {
    use anyhow::ensure;
    use axum::{
        body::{Body, to_bytes},
        http::{Request, StatusCode},
    };
    use tower::ServiceExt;
    let instance = std::path::PathBuf::from(std::env::var("LVK_INSTANCE_DIR")?);
    ensure!(
        instance.is_absolute()
            && instance
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("lvk-issue-attachments-")
    );
    ensure!(!instance.join("data/db.v2.sqlite").exists());
    ensure!(std::env::var("LVK_ACCESS_DEPLOYMENT").as_deref() == Ok("local"));
    ensure!(std::env::var("LVK_AUTH_MODE").as_deref() == Ok("local"));
    ensure!(
        std::env::var("LVK_PUBLIC_URL")
            .unwrap_or_default()
            .is_empty()
    );
    let shutdown = tokio_util::sync::CancellationToken::new();
    let d = DeploymentImpl::new(shutdown.clone()).await?;
    let result = async {
        let pool=&d.db().pool;
        let project=Uuid::new_v4(); let other_project=Uuid::new_v4(); let issue=Uuid::new_v4(); let other_issue=Uuid::new_v4(); let status=Uuid::new_v4();
        for (id,key) in [(project,"ATT"),(other_project,"OTHER")] {
            sqlx::query("INSERT INTO projects(id,name,key) VALUES(?,'attachment fixture',?)").bind(id).bind(key).execute(pool).await?;
        }
        sqlx::query("INSERT INTO local_project_statuses(id,project_id,name,color,sort_order) VALUES(?,?,'Todo','blue',0)").bind(status).bind(project).execute(pool).await?;
        for (id,number) in [(issue,1),(other_issue,2)] {
            sqlx::query("INSERT INTO local_issues(id,project_id,issue_number,simple_id,status_id,title,sort_order) VALUES(?,?,?,?,?,'attachment fixture',0)").bind(id).bind(project).bind(number).bind(format!("ATT-{number}")).bind(status).execute(pool).await?;
        }
        let workspace = Uuid::new_v4();
        let unrelated = Uuid::new_v4();
        let root = instance.join("test-workspace");
        std::fs::create_dir(&root)?;
        for id in [workspace, unrelated] {
            sqlx::query("INSERT INTO workspaces(id,branch,container_ref) VALUES(?,'fixture',?)")
                .bind(id).bind(if id == workspace { root.to_str() } else { None }).execute(pool).await?;
        }
        let session = Uuid::new_v4();
        let unrelated_session = Uuid::new_v4();
        for (id, ws) in [(session, workspace), (unrelated_session, unrelated)] {
            sqlx::query("INSERT INTO sessions(id,workspace_id,executor) VALUES(?,?,'CODEX')")
                .bind(id).bind(ws).execute(pool).await?;
        }
        let orphan = d.file().store_workspace_file(b"local", "local.txt", workspace, &root).await?;
        sqlx::query("INSERT INTO local_workspace_links(workspace_id,project_id,issue_id) VALUES(?,?,?)")
            .bind(workspace).bind(project).bind(issue).execute(pool).await?;
        let app = Router::new().merge(router())
            .nest("/workspaces/{id}/attachments", crate::routes::workspaces::attachments::router(&d))
            .with_state(d.clone());
        let base=format!("/projects/{project}/issues/{issue}/attachments");
        let multipart="--fixture\r\nContent-Disposition: form-data; name=\"image\"; filename=\"evidence.txt\"\r\nContent-Type: text/plain\r\n\r\nissue evidence\r\n--fixture--\r\n";
        let response=app.clone().oneshot(Request::post(&base).header("content-type","multipart/form-data; boundary=fixture").body(Body::from(multipart))?).await?;
        ensure!(response.status()==StatusCode::OK);
        let payload:serde_json::Value=serde_json::from_slice(&to_bytes(response.into_body(),1024*1024).await?)?;
        let attachment = payload["data"]["id"].as_str().unwrap();
        let direct_path = payload["data"]["file_path"].as_str().unwrap();
        ensure!(!root.join(direct_path).exists());
        let workspace_base = format!("/workspaces/{workspace}/attachments");
        let response = app.clone().oneshot(Request::post(format!("{workspace_base}/upload"))
            .header("content-type","multipart/form-data; boundary=fixture")
            .body(Body::from(multipart))?).await?;
        ensure!(response.status() == StatusCode::OK);
        let chat: serde_json::Value = serde_json::from_slice(&to_bytes(response.into_body(),1024*1024).await?)?;
        let chat_id = chat["data"]["id"].as_str().unwrap();
        let chat_path = chat["data"]["file_path"].as_str().unwrap();
        ensure!(chat_id != attachment);
        ensure!(chat["data"]["issue_id"] == issue.to_string());
        ensure!(std::fs::read(root.join(chat_path))? == b"issue evidence");
        ensure!(!root.join(direct_path).exists());
        let list = app.clone().oneshot(Request::get(&base).body(Body::empty())?).await?;
        let listed: serde_json::Value = serde_json::from_slice(&to_bytes(list.into_body(),1024*1024).await?)?;
        ensure!(listed["data"].as_array().unwrap().len() == 2);

        std::fs::remove_dir_all(&root)?;
        let metadata_url = format!("{workspace_base}/metadata?session_id={session}&path={chat_path}");
        let response = app.clone().oneshot(Request::get(&metadata_url).body(Body::empty())?).await?;
        let metadata: serde_json::Value = serde_json::from_slice(&to_bytes(response.into_body(),1024*1024).await?)?;
        ensure!(metadata["data"]["exists"] == true);
        let proxy = metadata["data"]["proxy_url"].as_str().unwrap().strip_prefix("/api").unwrap();
        let response = app.clone().oneshot(Request::get(proxy).body(Body::empty())?).await?;
        ensure!(response.status() == StatusCode::OK);
        ensure!(to_bytes(response.into_body(),1024).await?.as_ref() == b"issue evidence");
        ensure!(!root.exists(), "history must not recreate the worktree");
        let wrong = proxy.replace(&session.to_string(), &unrelated_session.to_string());
        let response = app.clone().oneshot(Request::get(wrong).body(Body::empty())?).await?;
        ensure!(response.status() == StatusCode::NOT_FOUND);
        for uri in [format!("{base}/{attachment}/file"),base.clone()] {
            let response=app.clone().oneshot(Request::get(uri).body(Body::empty())?).await?;
            ensure!(response.status()==StatusCode::OK);
            let bytes=to_bytes(response.into_body(),1024*1024).await?;
            ensure!(!bytes.is_empty());
        }
        let response=app.clone().oneshot(Request::get(format!("{base}/{attachment}/file")).body(Body::empty())?).await?;
        ensure!(response.headers()["cache-control"]=="private, no-store");
        ensure!(to_bytes(response.into_body(),1024).await?.as_ref()==b"issue evidence");
        for uri in [format!("/projects/{project}/issues/{other_issue}/attachments/{attachment}/file"),format!("/projects/{other_project}/issues/{issue}/attachments/{attachment}/file"),format!("/attachments/{attachment}/file")] {
            let response=app.clone().oneshot(Request::get(uri).body(Body::empty())?).await?;
            ensure!(!response.status().is_success());
        }
        let response=app.clone().oneshot(Request::get(format!("/projects/{project}/issues/{other_issue}/attachments")).body(Body::empty())?).await?;
        let payload:serde_json::Value=serde_json::from_slice(&to_bytes(response.into_body(),1024).await?)?;
        ensure!(payload["data"].as_array().unwrap().is_empty());
        // Unlink so the Issue archive checkbox has zero worktree targets.
        sqlx::query("DELETE FROM local_workspace_links WHERE workspace_id=?")
            .bind(workspace).execute(pool).await?;
        use super::issue_archive::{Confirm, Prepare, archive_scoped, prepare_scoped, unarchive};
        use crate::routes::workspaces::archive::ConfirmationScope;
        let originals = instance.join("data/attachments").join(issue.to_string());
        let blocked = originals.join(std::path::Path::new(direct_path).file_name().unwrap());
        let owner = db::models::file::AttachmentOwner::Issue(issue);
        let pet = instance.join("data/pets/fixture.png");
        std::fs::create_dir_all(pet.parent().unwrap())?;
        std::fs::write(&pet, b"pet")?;
        for archive_workspaces in [false, true] {
            let prepared = prepare_scoped(pool, issue, Prepare { project_id: project, archive_workspaces },
                ConfirmationScope::Local, |_| async { Ok(true) }).await?;
            let confirmation_token = serde_json::from_value(prepared["confirmation_token"].clone())?;
            let confirmed = archive_scoped(pool, issue, &Confirm { project_id: project, confirmation_token, request_id: Uuid::new_v4() },
                ConfirmationScope::Local, |_| async { Ok(true) }).await?;
            ensure!(confirmed["workspaces"] == serde_json::json!([]));
            ensure!(confirmed.get("attachment_cleanup_completed").is_none());
            let list = app.clone().oneshot(Request::get(&base).body(Body::empty())?).await?;
            let archived: serde_json::Value = serde_json::from_slice(&to_bytes(list.into_body(),1024*1024).await?)?;
            ensure!(archived["data"] == listed["data"]);
            ensure!(std::fs::read(&blocked)? == b"issue evidence");
            let response = app.clone().oneshot(Request::get(proxy).body(Body::empty())?).await?;
            ensure!(to_bytes(response.into_body(),1024).await?.as_ref() == b"issue evidence");
            ensure!(!root.exists());
            ensure!(d.file().store_issue_file(b"new", "new.txt", project, issue).await.is_err());
            unarchive(pool, project, issue, None).await?;
        }

        // Model individually committed deletions, one blocked and one complete.
        std::fs::remove_file(&blocked)?;
        std::fs::create_dir(&blocked)?;
        for id in [attachment, chat_id] {
            sqlx::query("UPDATE attachments SET deleted_at=datetime('now','subsec') WHERE id=?")
                .bind(Uuid::parse_str(id)?).execute(pool).await?;
            ensure!(d.file().cleanup_originals(Some(owner)).await.is_err());
        }
        // Make the pending deletion possible. Archiving must not run the retry.
        std::fs::remove_dir(&blocked)?;
        std::fs::write(&blocked, b"issue evidence")?;
        let prepared = prepare_scoped(pool, issue, Prepare { project_id: project, archive_workspaces: true },
            ConfirmationScope::Local, |_| async { Ok(true) }).await?;
        let confirmation_token = serde_json::from_value(prepared["confirmation_token"].clone())?;
        archive_scoped(pool, issue, &Confirm { project_id: project, confirmation_token, request_id: Uuid::new_v4() },
            ConfirmationScope::Local, |_| async { Ok(true) }).await?;
        unarchive(pool, project, issue, None).await?;
        let list = app.clone().oneshot(Request::get(&base).body(Body::empty())?).await?;
        let listed: serde_json::Value = serde_json::from_slice(&to_bytes(list.into_body(),1024*1024).await?)?;
        let rows = listed["data"].as_array().unwrap();
        ensure!(rows.iter().all(|row| row["deleted_at"].is_string()));
        ensure!(rows.iter().find(|row| row["id"] == attachment).unwrap()["deletion_pending"] == true);
        ensure!(rows.iter().find(|row| row["id"] == chat_id).unwrap()["deletion_pending"] == false);
        ensure!(blocked.is_file());
        d.file().cleanup_originals(Some(owner)).await?;
        let list = app.clone().oneshot(Request::get(&base).body(Body::empty())?).await?;
        let listed: serde_json::Value = serde_json::from_slice(&to_bytes(list.into_body(),1024*1024).await?)?;
        ensure!(listed["data"].as_array().unwrap().iter().all(|row| row["deletion_pending"] == false));
        let response = app.clone().oneshot(Request::get(proxy).body(Body::empty())?).await?;
        ensure!(response.status() == StatusCode::GONE);
        let response = app.oneshot(Request::get(&metadata_url).body(Body::empty())?).await?;
        let metadata: serde_json::Value = serde_json::from_slice(&to_bytes(response.into_body(),1024*1024).await?)?;
        ensure!(metadata["data"]["exists"] == false);
        ensure!(!originals.exists() || std::fs::read_dir(originals)?.next().is_none());
        ensure!(d.file().read_original(&orphan)? == b"local");
        let retained = d.file().store_issue_file(b"keep", "keep.txt", project, issue).await?;
        sqlx::query("INSERT INTO local_workspace_links(workspace_id,project_id,issue_id) VALUES(?,?,?)")
            .bind(workspace).bind(project).bind(issue).execute(pool).await?;
        let deletion = crate::routes::workspaces::core::delete_workspace_and_start_cleanup(&d, workspace, false, None).await?;
        ensure!(deletion.originals_removed);
        deletion.cleanup.await?;
        ensure!(d.file().read_original(&orphan).is_err());
        ensure!(d.file().read_original(&retained)? == b"keep");
        ensure!(std::fs::read(pet)? == b"pet");
        anyhow::Ok(())
    }.await;
    shutdown.cancel();
    result
}
