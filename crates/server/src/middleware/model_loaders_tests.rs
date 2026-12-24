use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use axum::{Router, middleware::from_fn_with_state, routing::any};
use db::models::{
    session::CreateSession, workspace::CreateWorkspace, workspace_usage::WorkspaceExecutionOwner,
};

use super::*;

#[tokio::test]
async fn public_workspace_and_session_routes_reject_before_handler_side_effects() {
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    sqlx::migrate!("../db/migrations").run(&pool).await.unwrap();
    let ordinary = Workspace::create(
        &pool,
        &CreateWorkspace {
            name: None,
            branch: "normal".into(),
        },
        Uuid::new_v4(),
    )
    .await
    .unwrap();
    let internal = Workspace::create_with_owner(
        &pool,
        &CreateWorkspace {
            name: None,
            branch: "execution".into(),
        },
        Uuid::new_v4(),
        Some(&WorkspaceExecutionOwner::new(
            "future_owner",
            Uuid::new_v4(),
            None,
        )),
    )
    .await
    .unwrap();
    let session = Session::create(
        &pool,
        &CreateSession {
            name: None,
            executor: None,
        },
        Uuid::new_v4(),
        internal.id,
    )
    .await
    .unwrap();
    let effects = Arc::new(AtomicUsize::new(0));
    let handler = {
        let effects = effects.clone();
        move || {
            let effects = effects.clone();
            async move {
                effects.fetch_add(1, Ordering::SeqCst);
                StatusCode::NO_CONTENT
            }
        }
    };
    let workspace_paths = [
        "",
        "/git/rebase",
        "/git/push",
        "/repos",
        "/execution/start",
        "/execution/dev-server/start",
        "/managed-dev-server/start",
        "/managed-dev-server/stop",
        "/execution/setup",
        "/execution/cleanup",
        "/integration/editor/open",
        "/attachments",
        "/links",
        "/wiki/language",
        "/files/content",
        "/files/raw",
    ];
    let mut workspace_routes = Router::new();
    for suffix in workspace_paths.into_iter().chain([
        "/files/directory",
        "/seen",
        "/execution/stop",
        "/archive/prepare",
        "/archive/confirm",
    ]) {
        workspace_routes =
            workspace_routes.route(&format!("/workspaces/{{id}}{suffix}"), any(handler.clone()));
    }
    let mut session_routes = Router::new();
    for suffix in ["", "/follow-up", "/queue", "/setup"] {
        session_routes =
            session_routes.route(&format!("/sessions/{{id}}{suffix}"), any(handler.clone()));
    }
    let router = Router::new()
        .merge(workspace_routes.layer(from_fn_with_state(pool.clone(), load_workspace_from_pool)))
        .merge(session_routes.layer(from_fn_with_state(pool.clone(), load_session_from_pool)));
    let router = Router::new().nest("/api", router);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    let client = reqwest::Client::new();
    for suffix in workspace_paths {
        for method in [
            reqwest::Method::POST,
            reqwest::Method::PUT,
            reqwest::Method::DELETE,
        ] {
            let response = client.request(method, format!("http://{address}/api/workspaces/{}{suffix}", internal.id))
                .json(&serde_json::json!({ "internal": true, "owner_id": internal.execution_owner, "usage": "interactive" })).send().await.unwrap();
            assert_eq!(response.status(), StatusCode::CONFLICT, "{suffix}");
        }
    }
    for suffix in ["", "/follow-up", "/queue", "/setup"] {
        let response = client
            .post(format!(
                "http://{address}/api/sessions/{}{suffix}",
                session.id
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CONFLICT, "{suffix}");
    }
    assert_eq!(
        effects.load(Ordering::SeqCst),
        0,
        "Rejection must precede every downstream effect"
    );
    assert!(
        db::models::workspace_usage::require_interactive(&pool, internal.id)
            .await
            .is_err()
    );
    for (method, path) in [
        (
            reqwest::Method::GET,
            format!("workspaces/{}/files/directory", internal.id),
        ),
        (reqwest::Method::GET, format!("sessions/{}", session.id)),
        (
            reqwest::Method::PUT,
            format!("workspaces/{}/seen", internal.id),
        ),
        // This route is admitted only to the owner-specific controller, not a freeform dispatch.
        (
            reqwest::Method::POST,
            format!("workspaces/{}/execution/stop", internal.id),
        ),
        (
            reqwest::Method::POST,
            format!("workspaces/{}/git/push", ordinary.id),
        ),
    ] {
        assert_eq!(
            client
                .request(method, format!("http://{address}/api/{path}"))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::NO_CONTENT
        );
    }
    for suffix in ["prepare", "confirm"] {
        let url = format!(
            "http://{address}/api/workspaces/{}/archive/{suffix}",
            internal.id
        );
        for method in [reqwest::Method::PUT, reqwest::Method::DELETE] {
            assert_eq!(
                client.request(method, &url).send().await.unwrap().status(),
                StatusCode::CONFLICT
            );
        }
        assert_eq!(
            client.post(&url).send().await.unwrap().status(),
            StatusCode::NO_CONTENT
        );
    }
    db::models::workspace_assignment::Assignment::assign(
        &pool,
        ordinary.id,
        Uuid::new_v4(),
        Uuid::new_v4(),
    )
    .await
    .unwrap();
    for suffix in workspace_paths.into_iter().chain(["/execution/stop"]) {
        let response = client
            .post(format!(
                "http://{address}/api/workspaces/{}{suffix}",
                ordinary.id
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CONFLICT, "{suffix}");
    }
    assert_eq!(effects.load(Ordering::SeqCst), 7);
    assert!(
        Workspace::find_by_id(&pool, internal.id)
            .await
            .unwrap()
            .unwrap()
            .is_execution_only()
    );
    assert_eq!(
        Session::find_by_workspace_id(&pool, internal.id)
            .await
            .unwrap()
            .len(),
        1
    );
    for table in ["agent_runs", "execution_processes", "local_workspace_links"] {
        assert_eq!(
            sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(format!(
                "SELECT COUNT(*) FROM {table}"
            )))
            .fetch_one(&pool)
            .await
            .unwrap(),
            0
        );
    }
    server.abort();
}

#[tokio::test]
async fn single_workspace_membership_agrees_with_listing_and_event_scope() {
    use db::domain_events::{self, Detail};

    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    db::run_migrations(&pool).await.unwrap();
    let (_guard, _) = crate::outbound::observe(&pool);
    let mut db = pool.acquire().await.unwrap();
    let [project, other, repo, status, issue, workspace] = std::array::from_fn(|_| Uuid::new_v4());
    sqlx::query("INSERT INTO projects(id,name,key) VALUES(?,'Test','FIX'),(?,'Other','OTHER')")
        .bind(project)
        .bind(other)
        .execute(&mut *db)
        .await
        .unwrap();
    sqlx::query("INSERT INTO repos(id,path,name,display_name) VALUES(?,'/fixture/no-checkout','test','Test')")
        .bind(repo).execute(&mut *db).await.unwrap();
    sqlx::query("INSERT INTO local_project_statuses(id,project_id,name,color,sort_order) VALUES(?,?,'Todo','blue',0)")
        .bind(status).bind(project).execute(&mut *db).await.unwrap();
    sqlx::query("INSERT INTO local_issues(id,project_id,issue_number,simple_id,status_id,title,sort_order) VALUES(?,?,1,'FIX-1',?,'Issue',0)")
        .bind(issue).bind(project).bind(status).execute(&mut *db).await.unwrap();
    sqlx::query("INSERT INTO workspaces(id,branch) VALUES(?,'test')")
        .bind(workspace)
        .execute(&mut *db)
        .await
        .unwrap();

    let list = format!("{VISIBLE_WORKSPACES} SELECT project_id,issue_id FROM visible WHERE id=?2");
    let projects = BTreeSet::from([project, other]);
    let linked = Some((Some(project), Some(issue)));
    let history_only = Some((Some(project), None));
    // 'other' cannot own this Issue, even when its integration history agrees.
    for (link, history, expected) in [
        (None, vec![], Some((None, None))),
        (None, vec![project, project], history_only),
        (None, vec![project, other], None),
        (None, vec![other, project], None),
        (Some(project), vec![], linked),
        (Some(project), vec![project], linked),
        (Some(project), vec![other], None),
        (Some(other), vec![other], None),
    ] {
        if let Some(owner) = link {
            sqlx::query(
                "INSERT INTO local_workspace_links(workspace_id,project_id,issue_id) VALUES(?,?,?)",
            )
            .bind(workspace)
            .bind(owner)
            .bind(issue)
            .execute(&mut *db)
            .await
            .unwrap();
        }
        for owner in history {
            sqlx::query("INSERT INTO integration_runs(id,request_key,project_id,repository_id,storage_identity,target_ref,status,workspace_id,payload)
                VALUES(?,?,?,?, 'fixture','refs/heads/main','succeeded',?,'{}')")
                .bind(Uuid::new_v4()).bind(Uuid::new_v4().to_string()).bind(owner).bind(repo).bind(workspace).execute(&mut *db).await.unwrap();
        }
        for allowed in [BTreeSet::from([other]), projects.clone()] {
            let listed: Option<WorkspaceMembership> =
                sqlx::query_as(sqlx::AssertSqlSafe(list.as_str()))
                    .bind(visible_projects(&allowed))
                    .bind(workspace)
                    .fetch_optional(&mut *db)
                    .await
                    .unwrap();
            assert_eq!(
                listed,
                expected.filter(|(p, _)| p.is_none_or(|id| allowed.contains(&id)))
            );
            assert_eq!(
                workspace_membership(&mut db, workspace, &allowed)
                    .await
                    .unwrap(),
                listed
            );
        }
        let scope = domain_events::workspace_scope(&mut db, workspace)
            .await
            .unwrap();
        assert_eq!(
            scope.map(|s| (Some(s.project_id), s.issue.map(|i| i.issue_id))),
            expected.filter(|(p, _)| p.is_some())
        );
        // A conflicting Workspace in a joint archive cannot suppress the Issue itself.
        let events = domain_events::for_issue(
            &pool,
            &mut db,
            issue,
            [
                Detail::IssueArchived,
                Detail::WorkspaceArchived {
                    workspace_id: workspace,
                },
            ],
        )
        .await;
        assert_eq!(events[0].name(), "issue.archived");
        assert_eq!(events.len(), 1 + usize::from(expected == linked));
        sqlx::raw_sql("DELETE FROM integration_runs; DELETE FROM local_workspace_links")
            .execute(&mut *db)
            .await
            .unwrap();
    }
    sqlx::query("DELETE FROM workspaces")
        .execute(&mut *db)
        .await
        .unwrap();
    assert!(
        workspace_membership(&mut db, workspace, &projects)
            .await
            .unwrap()
            .is_none()
    );
}
