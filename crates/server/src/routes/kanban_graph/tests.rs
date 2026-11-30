use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use serde_json::{Value, json};
use sqlx::sqlite::SqlitePoolOptions;
use tower::ServiceExt;

use super::*;

async fn memory_pool() -> SqlitePool {
    SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap()
}

async fn project(pool: &SqlitePool, key: &str) -> (Uuid, Uuid) {
    let project = Uuid::new_v4();
    let status = Uuid::new_v4();
    sqlx::query("INSERT INTO projects(id,name,key) VALUES(?,'Graph test',?)")
        .bind(project)
        .bind(key)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO local_project_statuses(id,project_id,name,color,sort_order,hidden)
         VALUES(?,?,'Cancelled','0 0% 50%',0,1)",
    )
    .bind(status)
    .bind(project)
    .execute(pool)
    .await
    .unwrap();
    (project, status)
}

async fn issue(
    pool: &SqlitePool,
    (project, status): (Uuid, Uuid),
    id: u128,
    parent: Option<Uuid>,
    archived: bool,
) -> Uuid {
    let issue_id = Uuid::from_u128(id);
    sqlx::query(
        "INSERT INTO local_issues(
             id,project_id,status_id,issue_number,simple_id,title,description,sort_order,parent_issue_id,archived
         ) VALUES(?,?,?,?,?,'Graph title','Graph body',0,?,?)",
    )
    .bind(issue_id)
    .bind(project)
    .bind(status)
    .bind(id as i32)
    .bind(format!("FIX-{id}"))
    .bind(parent)
    .bind(archived)
    .execute(pool)
    .await
    .unwrap();
    issue_id
}

async fn insert_edge(pool: &SqlitePool, source: Uuid, target: Uuid, kind: &str) {
    sqlx::query(
        "INSERT INTO local_issue_relationships(id,issue_id,related_issue_id,relationship_type)
         VALUES(?,?,?,?)",
    )
    .bind(Uuid::new_v4())
    .bind(source)
    .bind(target)
    .bind(kind)
    .execute(pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn kanban_graph_revision_depends_only_on_population_dates_and_relationships() {
    let pool = memory_pool().await;
    db::run_migrations(&pool).await.unwrap();
    let board = project(&pool, "GRAPH").await;
    let other_board = project(&pool, "OTHER").await;
    let external = issue(&pool, other_board, 9, None, false).await;
    let root = issue(&pool, board, 1, Some(external), true).await;
    let child = issue(&pool, board, 2, Some(root), false).await;
    insert_edge(&pool, child, root, "blocking").await;
    insert_edge(&pool, root, external, "related").await;

    let (light_revision, ids, light) = snapshot(&pool, board.0, false).await.unwrap();
    let (full_revision, full_ids, full) = snapshot(&pool, board.0, true).await.unwrap();
    assert!(light.is_none());
    assert_eq!(ids, [root, child]);
    assert_eq!(ids, full_ids);
    assert_eq!(light_revision, full_revision);
    let input = full.unwrap();
    assert_eq!(input.issues[0].parent_issue_id, None);
    assert_eq!(input.issues[1].parent_issue_id, Some(root));
    assert_eq!(input.relationships.len(), 1);
    assert_eq!(input.relationships[0].source, child);
    assert_eq!(input.relationships[0].target, root);
    assert_eq!(input.relationships[0].kind, IssueRelationshipType::Blocking);

    sqlx::query("UPDATE local_issues SET title='Edit', description='Edit', archived=0 WHERE id=?")
        .bind(root)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        snapshot(&pool, board.0, false).await.unwrap().0,
        light_revision
    );

    insert_edge(&pool, child, root, "related").await;
    let edited = snapshot(&pool, board.0, false).await.unwrap().0;
    assert_ne!(edited, light_revision);
    sqlx::query("DELETE FROM local_issues WHERE id=?")
        .bind(child)
        .execute(&pool)
        .await
        .unwrap();
    let (revision, remaining, _) = snapshot(&pool, board.0, false).await.unwrap();
    assert_ne!(revision, edited);
    assert_eq!(remaining, [root]);
}

#[tokio::test]
async fn kanban_graph_http_requires_an_active_web_session_and_keeps_body_uncached() {
    let pool = memory_pool().await;
    db::run_migrations(&pool).await.unwrap();
    let main = project(&pool, "GRAPH").await;
    let first = issue(&pool, main, 1, None, false).await;
    let auth_pool = memory_pool().await;
    let dir = tempfile::tempdir().unwrap();
    let access = server_access::test_support::access(
        auth_pool.clone(),
        dir.path().to_owned(),
        json!({"keys": []}),
    )
    .await;
    let cookie = server_access::test_support::web_session(&access).await;
    let app = access.layer(Router::new().nest("/api", router(pool)));
    let request = |session: Option<&str>, project: Uuid| {
        let mut builder = Request::builder()
            .uri(format!(
                "/api/projects/{project}/kanban-graph?include_input=true"
            ))
            .header("host", "203.0.113.7:8443");
        if let Some(session) = session {
            builder = builder.header("cookie", session);
        }
        builder.body(Body::empty()).unwrap()
    };
    let response = app.clone().oneshot(request(None, main.0)).await.unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let response = app
        .clone()
        .oneshot(request(Some(&cookie), Uuid::nil()))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let response = app
        .clone()
        .oneshot(request(Some(&cookie), main.0))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let body: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 16 * 1024).await.unwrap()).unwrap();
    assert_eq!(body["data"]["issue_ids"], json!([first]));
    assert_eq!(body["data"]["input"]["issues"][0]["id"], json!(first));
    assert!(body["data"]["input"].get("vectors").is_none());
    assert!(body["data"]["code_history"].is_object());
    assert!(!body.to_string().contains("Graph body"));
    sqlx::query("UPDATE access_members SET state='disabled'")
        .execute(&auth_pool)
        .await
        .unwrap();
    let response = app.oneshot(request(Some(&cookie), main.0)).await.unwrap();
    // An inactive membership invalidates the cookie as web authentication.
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn kanban_graph_excludes_system_population_before_lifting_or_counting() {
    let pool = memory_pool().await;
    db::run_migrations(&pool).await.unwrap();
    let board = project(&pool, "GRAPH").await;
    let grandparent = issue(&pool, board, 1, None, true).await;
    let integration = issue(&pool, board, 2, Some(grandparent), false).await;
    let child = issue(&pool, board, 3, Some(integration), true).await;
    let grandchild = issue(&pool, board, 4, Some(child), false).await;
    let wiki = issue(&pool, board, 5, None, true).await;

    insert_edge(&pool, child, grandchild, "related").await;
    insert_edge(&pool, grandparent, integration, "related").await;
    insert_edge(&pool, integration, child, "blocking").await;
    insert_edge(&pool, wiki, child, "has_duplicate").await;
    let before = snapshot(&pool, board.0, false).await.unwrap();
    assert_eq!(before.1.len(), 5);

    let mut conn = pool.acquire().await.unwrap();
    for id in [integration, wiki] {
        board_tag::attach_system(&mut conn, board.0, id)
            .await
            .unwrap();
    }
    drop(conn);

    let light = snapshot(&pool, board.0, false).await.unwrap();
    let full = snapshot(&pool, board.0, true).await.unwrap();
    assert_ne!(light.0, before.0);
    assert_eq!(light.0, full.0);
    assert_eq!(light.1, [grandparent, child, grandchild]);
    assert_eq!(full.1, light.1);
    assert!(light.2.is_none());
    let input = full.2.unwrap();
    assert_eq!(
        input
            .issues
            .iter()
            .map(|i| (i.id, i.parent_issue_id))
            .collect::<Vec<_>>(),
        [
            (grandparent, None),
            (child, None),
            (grandchild, Some(child))
        ]
    );
    assert_eq!(input.relationships.len(), 1);
    assert_eq!(input.relationships[0].source, child);
    assert_eq!(input.relationships[0].target, grandchild);

    // The graph reads leave the board rows, relationships and index intact.
    for (query, count) in [
        ("SELECT count(*) FROM local_issues", 5),
        ("SELECT count(*) FROM local_issue_relationships", 4),
    ] {
        let actual: i64 = sqlx::query_scalar(query).fetch_one(&pool).await.unwrap();
        assert_eq!(actual, count, "{query}");
    }

    // Excluded body edits can invalidate their own index rows while leaving
    // the graph revision and eligible counts unchanged.
    sqlx::query("UPDATE local_issues SET description='System body edit' WHERE id=?")
        .bind(integration)
        .execute(&pool)
        .await
        .unwrap();
    insert_edge(&pool, child, wiki, "related").await;
    assert_eq!(snapshot(&pool, board.0, false).await.unwrap().0, light.0);
}
