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

fn chunk(index: i64, values: &[f32]) -> Chunk {
    let mut vector = [0_f32; DIMENSIONS];
    vector[..values.len()].copy_from_slice(values);
    Chunk {
        issue_id: Uuid::from_u128(1),
        chunk_index: index,
        embedding: vector.into_iter().flat_map(f32::to_ne_bytes).collect(),
    }
}

fn decode(encoded: &str) -> Vec<f32> {
    STANDARD
        .decode(encoded)
        .unwrap()
        .chunks_exact(4)
        .map(|bytes| f32::from_le_bytes(bytes.try_into().unwrap()))
        .collect()
}

async fn insert_index(pool: &SqlitePool, issue_id: Uuid, fingerprint: &str, chunks: &[Chunk]) {
    let mut tx = pool.begin().await.unwrap();
    sqlx::query(
        "INSERT INTO issue_embedding_index(issue_id,content_hash,model_fingerprint)
         VALUES(?,zeroblob(32),?)",
    )
    .bind(issue_id)
    .bind(fingerprint)
    .execute(&mut *tx)
    .await
    .unwrap();
    for chunk in chunks {
        sqlx::query("INSERT INTO issue_embedding_chunks VALUES(?,?,?)")
            .bind(issue_id)
            .bind(chunk.chunk_index)
            .bind(&chunk.embedding)
            .execute(&mut *tx)
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();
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

#[test]
fn representative_averages_all_chunks_and_rejects_non_normalizable_inputs() {
    assert!(representative(&[]).is_none());
    let single = decode(&representative(&[chunk(0, &[0.6, 0.8])]).unwrap());
    assert_eq!(single.len(), DIMENSIONS);
    assert_eq!(&single[..2], [0.6, 0.8]);
    let average = decode(
        &representative(&[chunk(0, &[1.0]), chunk(1, &[1.0]), chunk(2, &[0.0, 1.0])]).unwrap(),
    );
    assert!((average[0] - 2.0 / 5.0_f32.sqrt()).abs() < 1e-6);
    assert!((average[1] - 1.0 / 5.0_f32.sqrt()).abs() < 1e-6);
    assert!(average[2..].iter().all(|&value| value == 0.0));

    for chunks in [
        vec![chunk(0, &[0.0])],
        vec![chunk(0, &[f32::NAN])],
        vec![chunk(0, &[f32::INFINITY])],
        vec![chunk(0, &[2.0])],
        vec![chunk(0, &[1.0]), chunk(1, &[-1.0])],
        vec![chunk(0, &[1.0]), chunk(2, &[0.0, 1.0])],
    ] {
        assert!(representative(&chunks).is_none());
    }
    let mut truncated = chunk(0, &[1.0]);
    truncated.embedding.truncate(4);
    assert!(representative(&[truncated]).is_none());
}

#[tokio::test]
async fn kanban_graph_snapshot_is_read_only_scoped_and_tracks_inputs() {
    let pool = memory_pool().await;
    db::run_migrations(&pool).await.unwrap();
    let main = project(&pool, "GRAPH").await;
    let other = project(&pool, "OTHER").await;
    assert!(
        snapshot(&pool, main.0, true)
            .await
            .unwrap()
            .issue_ids
            .is_empty()
    );
    let external = issue(&pool, other, 9, None, false).await;
    let first = issue(&pool, main, 1, Some(external), true).await;
    let child = issue(&pool, main, 2, Some(first), false).await;
    let malformed = issue(&pool, main, 3, None, false).await;
    let incomplete = issue(&pool, main, 4, None, false).await;
    let no_index = issue(&pool, main, 5, None, false).await;

    let fingerprint = issue_embedding::fingerprint();
    insert_index(&pool, first, fingerprint, &[chunk(0, &[1.0])]).await;
    insert_index(&pool, child, "legacy", &[chunk(0, &[1.0])]).await;
    insert_index(&pool, malformed, fingerprint, &[chunk(0, &[f32::NAN])]).await;
    insert_index(&pool, incomplete, fingerprint, &[chunk(2, &[1.0])]).await;
    insert_index(&pool, external, fingerprint, &[chunk(0, &[1.0])]).await;
    insert_edge(&pool, child, first, "blocking").await;
    insert_edge(&pool, first, external, "related").await;
    insert_edge(&pool, external, child, "related").await;

    let light = snapshot(&pool, main.0, false).await.unwrap();
    assert!(light.input.is_none());
    assert_eq!(light.registered_issue_count, 2);
    assert_eq!(light.registered_chunk_count, 3);
    assert_eq!(light.valid_vector_count, None);
    let full = snapshot(&pool, main.0, true).await.unwrap();
    assert_eq!(full.revision, light.revision);
    assert_eq!(
        full.issue_ids,
        [first, child, malformed, incomplete, no_index]
    );
    assert_eq!(full.registered_issue_count, light.registered_issue_count);
    assert_eq!(full.registered_chunk_count, light.registered_chunk_count);
    assert_eq!(full.index_state, light.index_state);
    assert_eq!(full.valid_vector_count, Some(1));
    let input = full.input.unwrap();
    assert_eq!(input.issues[0].parent_issue_id, None);
    assert_eq!(input.issues[1].parent_issue_id, Some(first));
    assert_eq!(input.vectors.keys().copied().collect::<Vec<_>>(), [first]);
    assert_eq!(input.relationships.len(), 1);
    assert_eq!(input.relationships[0].source, child);
    assert_eq!(input.relationships[0].target, first);
    assert_eq!(input.relationships[0].kind, IssueRelationshipType::Blocking);

    // Status ordering and external data are independent of this layout.
    sqlx::query("UPDATE local_issues SET archived=0,sort_order=2 WHERE id=?")
        .bind(first)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE local_issues SET title='Other project' WHERE id=?")
        .bind(external)
        .execute(&pool)
        .await
        .unwrap();
    let same = snapshot(&pool, main.0, false).await.unwrap().revision;
    assert_eq!(light.revision, same);

    // An unindexed Issue can have a body change without an embedding record.
    // Simulate a legacy write that also leaves its current version untouched.
    sqlx::query("UPDATE local_issues SET description='Graph edit' WHERE id=?")
        .bind(no_index)
        .execute(&pool)
        .await
        .unwrap();
    let edited = snapshot(&pool, main.0, false).await.unwrap().revision;
    assert_ne!(edited, same);

    // Adopt a current version with identical body text on an unindexed issue.
    let version = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO issue_versions(id,issue_id,name,description) VALUES(?,?,'Next','Graph edit')",
    )
    .bind(version)
    .bind(no_index)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("UPDATE local_issues SET current_version_id=?,current_version_revision=current_version_revision+1 WHERE id=?")
        .bind(version)
        .bind(no_index)
        .execute(&pool)
        .await
        .unwrap();
    let adopted = snapshot(&pool, main.0, false).await.unwrap().revision;
    assert_ne!(adopted, edited);
    insert_edge(&pool, first, no_index, "related").await;
    let related = snapshot(&pool, main.0, false).await.unwrap().revision;
    assert_ne!(related, adopted);
    sqlx::query("DELETE FROM issue_embedding_index WHERE issue_id=?")
        .bind(first)
        .execute(&pool)
        .await
        .unwrap();
    let cleared = snapshot(&pool, main.0, true).await.unwrap();
    assert_ne!(cleared.revision, related);
    // The malformed issue is still fully registered, and the incomplete
    // issue's surviving chunk contributes to the raw registration count.
    assert_eq!(cleared.registered_issue_count, 1);
    assert_eq!(cleared.registered_chunk_count, 2);
    assert_eq!(cleared.valid_vector_count, Some(0));
    assert_eq!(cleared.input.unwrap().relationships.len(), 2);
    sqlx::query("DELETE FROM local_issues WHERE id=?")
        .bind(child)
        .execute(&pool)
        .await
        .unwrap();
    let deleted = snapshot(&pool, main.0, false).await.unwrap();
    assert_ne!(deleted.revision, cleared.revision);
    assert!(!deleted.issue_ids.contains(&child));
}

#[tokio::test]
async fn kanban_graph_http_requires_an_active_web_session_and_keeps_body_uncached() {
    let pool = memory_pool().await;
    db::run_migrations(&pool).await.unwrap();
    let main = project(&pool, "GRAPH").await;
    let first = issue(&pool, main, 1, None, false).await;
    insert_index(
        &pool,
        first,
        issue_embedding::fingerprint(),
        &[chunk(0, &[1.0])],
    )
    .await;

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
                "/api/projects/{project}/kanban-graph?include_vectors=true"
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
    assert_eq!(body["data"]["registered_issue_count"], 1);
    assert_eq!(body["data"]["registered_chunk_count"], 1);
    assert_eq!(body["data"]["valid_vector_count"], 1);
    assert!(body["data"]["input"]["vectors"][first.to_string()].is_string());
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

    let fingerprint = issue_embedding::fingerprint();
    for id in [child, grandchild, wiki] {
        insert_index(&pool, id, fingerprint, &[chunk(0, &[1.0])]).await;
    }
    insert_index(
        &pool,
        integration,
        fingerprint,
        &[chunk(0, &[1.0]), chunk(1, &[0.0, 1.0])],
    )
    .await;
    insert_edge(&pool, child, grandchild, "related").await;
    insert_edge(&pool, grandparent, integration, "related").await;
    insert_edge(&pool, integration, child, "blocking").await;
    insert_edge(&pool, wiki, child, "has_duplicate").await;
    let before = snapshot(&pool, board.0, false).await.unwrap();
    assert_eq!(before.issue_ids.len(), 5);

    let mut conn = pool.acquire().await.unwrap();
    for id in [integration, wiki] {
        board_tag::attach_system(&mut conn, board.0, id)
            .await
            .unwrap();
    }
    drop(conn);

    let light = snapshot(&pool, board.0, false).await.unwrap();
    let full = snapshot(&pool, board.0, true).await.unwrap();
    assert_ne!(light.revision, before.revision);
    assert_eq!(light.revision, full.revision);
    for view in [&light, &full] {
        assert_eq!(view.issue_ids, [grandparent, child, grandchild]);
        assert_eq!(view.registered_issue_count, 2);
        assert_eq!(view.registered_chunk_count, 2);
    }
    assert!(light.input.is_none());
    assert_eq!(full.valid_vector_count, Some(2));
    let input = full.input.unwrap();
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
    assert_eq!(
        input.vectors.keys().copied().collect::<Vec<_>>(),
        [child, grandchild]
    );
    assert_eq!(input.relationships.len(), 1);
    assert_eq!(input.relationships[0].source, child);
    assert_eq!(input.relationships[0].target, grandchild);

    // The graph reads leave the board rows, relationships and index intact.
    for (query, count) in [
        ("SELECT count(*) FROM local_issues", 5),
        ("SELECT count(*) FROM local_issue_relationships", 4),
        ("SELECT count(*) FROM issue_embedding_chunks", 5),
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
    assert_eq!(
        snapshot(&pool, board.0, false).await.unwrap().revision,
        light.revision
    );
}
