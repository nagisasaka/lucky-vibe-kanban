use sqlx::sqlite::SqlitePoolOptions;

use super::*;

fn vector(x: f32, y: f32) -> Vec<u8> {
    [x, y]
        .into_iter()
        .chain(std::iter::repeat_n(0.0, 382))
        .flat_map(f32::to_le_bytes)
        .collect()
}

async fn pool() -> SqlitePool {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .after_connect(|conn, _| Box::pin(db::issue_embedding::register_vector_extension(conn)))
        .connect("sqlite::memory:")
        .await
        .unwrap();
    sqlx::migrate!("../db/migrations").run(&pool).await.unwrap();
    pool
}

async fn project_with_status(pool: &SqlitePool, project: Uuid, key: &str) -> Uuid {
    sqlx::query("INSERT INTO projects(id,name,key) VALUES(?,?,?)")
        .bind(project)
        .bind(key)
        .bind(key)
        .execute(pool)
        .await
        .unwrap();
    let status = Uuid::new_v4();
    sqlx::query("INSERT INTO local_project_statuses(id,project_id,name,color,sort_order) VALUES(?,?,'Review','blue',1)")
        .bind(status)
        .bind(project)
        .execute(pool)
        .await
        .unwrap();
    status
}

async fn issue(
    tx: &mut SqliteConnection,
    id: Uuid,
    project: Uuid,
    status: Uuid,
    archived: bool,
    priority: &str,
) {
    sqlx::query("INSERT INTO local_issues(id,project_id,status_id,issue_number,simple_id,title,archived,priority,created_at,sort_order) VALUES(?,?,?,?,?,'DB 🧪 decision',?,?,'2026-01-01 12:00:00',0)")
        .bind(id)
        .bind(project)
        .bind(status)
        .bind(id.as_u128() as i64)
        .bind(format!("FIX-{}", id.as_u128()))
        .bind(archived)
        .bind(priority)
        .execute(&mut *tx)
        .await
        .unwrap();
    db::issue_search::sync(tx, id).await.unwrap();
}

async fn embeddings(tx: &mut SqliteConnection, id: Uuid, model: &str, vectors: &[Vec<u8>]) {
    sqlx::query("INSERT INTO issue_embedding_index(issue_id,content_hash,model_fingerprint) VALUES(?,zeroblob(32),?)")
        .bind(id)
        .bind(model)
        .execute(&mut *tx)
        .await
        .unwrap();
    for (index, vector) in vectors.iter().enumerate() {
        sqlx::query(
            "INSERT INTO issue_embedding_chunks(issue_id,chunk_index,embedding) VALUES(?,?,?)",
        )
        .bind(id)
        .bind(index as i64)
        .bind(vector)
        .execute(&mut *tx)
        .await
        .unwrap();
    }
}

fn ids(page: &Value) -> Vec<Uuid> {
    page["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| serde_json::from_value(item["id"].clone()).unwrap())
        .collect()
}

#[tokio::test]
async fn list_and_keyword_continue_past_200_with_identical_creation_times() {
    let pool = pool().await;
    let project = Uuid::from_u128(1);
    let status = project_with_status(&pool, project, "FIX").await;
    let mut tx = pool.begin().await.unwrap();
    for id in 10..=234 {
        issue(
            &mut tx,
            Uuid::from_u128(id),
            project,
            status,
            id <= 11,
            "medium",
        )
        .await;
    }
    for (id, created_at) in [
        (20, "2026-01-01 12:10:00"),
        (21, "2026-01-01T07:05:00-05:00"),
        (36, "2026-01-01T13:00:00+01:00"),
    ] {
        sqlx::query("UPDATE local_issues SET created_at=? WHERE id=?")
            .bind(created_at)
            .bind(Uuid::from_u128(id))
            .execute(&mut *tx)
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();
    let order = |first: u128| {
        [20, 21]
            .into_iter()
            .chain((first..=234).rev().filter(|id| !matches!(*id, 20 | 21)))
            .map(Uuid::from_u128)
            .collect::<Vec<_>>()
    };
    let query =
        || Query::Keyword(db::issue_search::keyword_match(&["🧪 decision".into()], false).unwrap());
    let args: IssuePageArgs = serde_json::from_value(json!({})).unwrap();
    let first = read(
        &pool,
        project,
        args.clone(),
        IssueMechanicalFilters::default(),
        Query::List,
        Projection::Remote(""),
    )
    .await
    .unwrap();
    assert_eq!(first["limit"], 50);
    assert_eq!(ids(&first).len(), 50);
    assert_eq!(ids(&first)[0], Uuid::from_u128(20));
    assert_eq!(first["total_count"], 223);
    assert_eq!(first["archived"], false);
    assert_eq!(first["archived_count"], 0);
    let list_page = IssuePageArgs {
        limit: 200,
        ..args.clone()
    };
    let first = read(
        &pool,
        project,
        list_page.clone(),
        IssueMechanicalFilters::default(),
        Query::List,
        Projection::Remote(""),
    )
    .await
    .unwrap();
    let second = read(
        &pool,
        project,
        IssuePageArgs {
            cursor: first["next_cursor"].as_str().map(str::to_owned),
            ..list_page
        },
        IssueMechanicalFilters::default(),
        Query::List,
        Projection::Remote(""),
    )
    .await
    .unwrap();
    assert_eq!(ids(&first).len(), 200);
    assert_eq!(second["total_count"], 223);
    assert_eq!(second["has_more"], false);
    assert_eq!(
        ids(&first)
            .into_iter()
            .chain(ids(&second))
            .collect::<Vec<_>>(),
        order(12)
    );

    let first = read(
        &pool,
        project,
        IssuePageArgs {
            limit: 200,
            ..args.clone()
        },
        IssueMechanicalFilters::default(),
        query(),
        Projection::Remote(""),
    )
    .await
    .unwrap();
    assert_eq!(first["archived"], "all");
    assert_eq!(first["archived_count"], 2);
    assert_eq!(first["total_count"], 225);
    assert_eq!(
        first["coverage"],
        json!({"total_issues":225,"indexed_issues":225,"complete":true})
    );
    assert_eq!(ids(&first).len(), 200);
    assert_eq!(first["has_more"], true);
    let second_args = IssuePageArgs {
        cursor: first["next_cursor"].as_str().map(str::to_owned),
        ..args
    };
    let second = read(
        &pool,
        project,
        second_args.clone(),
        IssueMechanicalFilters::default(),
        query(),
        Projection::Remote(""),
    )
    .await
    .unwrap();
    assert_eq!(second["archived_count"], 2);
    assert_eq!(second["total_count"], 225);
    assert_eq!(second["has_more"], false);
    assert_eq!(second["next_cursor"], Value::Null);
    assert_eq!(
        ids(&first)
            .into_iter()
            .chain(ids(&second))
            .collect::<Vec<_>>(),
        order(10)
    );
    for (page, filters, query) in [
        (
            second_args.clone(),
            IssueMechanicalFilters::default(),
            Query::List,
        ),
        (
            IssuePageArgs {
                archived: Some(IssueArchiveFilter::State(false)),
                ..second_args.clone()
            },
            IssueMechanicalFilters::default(),
            query(),
        ),
        (
            second_args,
            IssueMechanicalFilters {
                status: Some("Review".into()),
                ..Default::default()
            },
            query(),
        ),
    ] {
        assert!(matches!(
            read(&pool, project, page, filters, query, Projection::Remote("")).await,
            Err(Error::Input(IssueQueryFailure::InvalidCursor))
        ));
    }
}

#[tokio::test]
async fn semantic_filters_and_minimum_chunk_distance_precede_keyset_paging() {
    let pool = pool().await;
    let project = Uuid::from_u128(1);
    let foreign_project = Uuid::from_u128(2);
    let status = project_with_status(&pool, project, "FIX").await;
    let foreign_status = project_with_status(&pool, foreign_project, "OUT").await;
    let mut tx = pool.begin().await.unwrap();
    for number in 10..=217 {
        let id = Uuid::from_u128(number);
        let archived = number == 10;
        let priority = if number % 2 == 0 { "high" } else { "medium" };
        issue(&mut tx, id, project, status, archived, priority).await;
        if number != 216 {
            let model = if number == 217 {
                "past-model"
            } else {
                issue_embedding::fingerprint()
            };
            let vectors = match number {
                10 => vec![vector(-1.0, 0.0), vector(1.0, 0.0)],
                11 => vec![vector(1.0, 0.0)],
                _ => vec![vector(0.0, 1.0)],
            };
            embeddings(&mut tx, id, model, &vectors).await;
        }
    }
    let foreign = Uuid::from_u128(1000);
    issue(
        &mut tx,
        foreign,
        foreign_project,
        foreign_status,
        false,
        "high",
    )
    .await;
    embeddings(
        &mut tx,
        foreign,
        issue_embedding::fingerprint(),
        &[vector(1.0, 0.0)],
    )
    .await;
    tx.commit().await.unwrap();

    let scope = [1; 32];
    let archived = IssueArchiveFilter::Scope(AllIssues::All);
    let filters = IssueMechanicalFilters::default();
    let index = || Index::Semantic(vector(1.0, 0.0));
    let first = read_index(
        &pool,
        project,
        200,
        archived,
        &filters,
        scope,
        None,
        index(),
        Projection::Remote(""),
    )
    .await
    .unwrap();
    assert_eq!(first["total_count"], 206);
    assert_eq!(first["archived_count"], 1);
    assert_eq!(
        first["coverage"],
        json!({"total_issues":208,"indexed_issues":206,"complete":false})
    );
    for (idx, (id, distance)) in [(10, 0.0), (11, 0.0), (12, 1.0)].into_iter().enumerate() {
        let item = &first["items"][idx];
        assert_eq!(item["id"], json!(Uuid::from_u128(id)));
        assert_eq!(item["distance"], distance);
        assert!(item.get("embedding").is_none());
        assert!(item.get("description").is_none());
    }
    let cursor = Cursor::decode(first["next_cursor"].as_str().unwrap(), scope, true).unwrap();
    let second = read_index(
        &pool,
        project,
        200,
        archived,
        &filters,
        scope,
        Some(cursor),
        index(),
        Projection::Remote(""),
    )
    .await
    .unwrap();
    assert_eq!(second["total_count"], 206);
    assert_eq!(second["archived_count"], 1);
    assert_eq!(second["has_more"], false);
    assert_eq!(
        ids(&first)
            .into_iter()
            .chain(ids(&second))
            .collect::<Vec<_>>(),
        (10..=215).map(Uuid::from_u128).collect::<Vec<_>>()
    );

    let filtered = read_index(
        &pool,
        project,
        1,
        IssueArchiveFilter::State(false),
        &IssueMechanicalFilters {
            priority: Some("high".into()),
            ..Default::default()
        },
        scope,
        None,
        index(),
        Projection::Remote(""),
    )
    .await
    .unwrap();
    assert_eq!(filtered["total_count"], 102);
    assert_eq!(filtered["archived_count"], 0);
    assert_eq!(
        filtered["coverage"],
        json!({"total_issues":103,"indexed_issues":102,"complete":false})
    );
    assert_eq!(ids(&filtered), vec![Uuid::from_u128(12)]);
}

#[tokio::test]
async fn semantic_match_source_is_shared_and_recovers_after_comment_changes() {
    use db::issue_embedding::{self, DocumentSource, EmbeddedDocument};

    let pool = pool().await;
    let project = Uuid::from_u128(1);
    let outside_project = Uuid::from_u128(2);
    let status = project_with_status(&pool, project, "FIX").await;
    let outside_status = project_with_status(&pool, outside_project, "OUT").await;
    let visible = Uuid::from_u128(10);
    let outside = Uuid::from_u128(20);
    let comment = Uuid::from_u128(30);
    let outside_comment = Uuid::from_u128(40);
    let mut tx = pool.begin().await.unwrap();
    issue(&mut tx, visible, project, status, false, "high").await;
    issue(
        &mut tx,
        outside,
        outside_project,
        outside_status,
        false,
        "high",
    )
    .await;
    let specification: Uuid =
        sqlx::query_scalar("SELECT current_version_id FROM local_issues WHERE id=?")
            .bind(visible)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
    sqlx::query("UPDATE issue_versions SET description='Project-only specification' WHERE id=?")
        .bind(specification)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO local_issue_comments(id,issue_id,message) VALUES
            (?,?,'Current comment only'), (?,?,'Outside the project')",
    )
    .bind(comment)
    .bind(visible)
    .bind(outside_comment)
    .bind(outside)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();

    let fingerprint = crate::issue_embedding::fingerprint();
    let mut after = None;
    while let Some(issue) = issue_embedding::pending(&pool, after, fingerprint)
        .await
        .unwrap()
    {
        let docs: Vec<_> = issue
            .documents_to_embed()
            .map(|doc| EmbeddedDocument {
                source: doc.source,
                chunks: vec![match doc.source {
                    DocumentSource::Title => vector(-1.0, 0.0),
                    DocumentSource::Specification(_) => vector(0.0, 1.0),
                    DocumentSource::Comment(_) => vector(1.0, 0.0),
                    DocumentSource::AcceptanceResult(_) => vector(0.0, -1.0),
                }],
            })
            .collect();
        assert!(
            issue_embedding::save_if_current(&pool, &issue, fingerprint, &docs)
                .await
                .unwrap()
        );
        after = Some(issue.id);
    }

    let filters = IssueMechanicalFilters::default();
    let read_project = |projection, embedding| {
        read_index(
            &pool,
            project,
            10,
            IssueArchiveFilter::Scope(AllIssues::All),
            &filters,
            [0; 32],
            None,
            Index::Semantic(embedding),
            projection,
        )
    };
    let canonical = "https://board.example:8443";
    let remote = read_project(Projection::Remote(canonical), vector(1.0, 0.0))
        .await
        .unwrap();
    let stdio = read_project(Projection::Stdio(canonical), vector(1.0, 0.0))
        .await
        .unwrap();
    assert_eq!(remote["ui_origin"], canonical);
    assert_eq!(stdio["ui_origin"], canonical);
    assert_eq!(
        Projection::Remote("https://board.example/unconfirmed").ui_origin(),
        None
    );
    assert_eq!(Projection::Stdio("").ui_origin(), None);
    let expected_comment = json!({"kind":"comment","comment_id":comment});
    assert_eq!(remote["total_count"], 1);
    assert_eq!(remote["items"][0]["match_source"], expected_comment);
    assert_eq!(stdio["issues"][0]["match_source"], expected_comment);
    assert_eq!(ids(&remote), [visible]);
    assert_eq!(remote["items"][0]["distance"], 0.0);
    assert!(remote["items"][0].get("message").is_none());

    let body = read_project(Projection::Remote(""), vector(0.0, 1.0))
        .await
        .unwrap();
    assert_eq!(
        body["items"][0]["match_source"],
        json!({"kind":"specification","version_id":specification})
    );

    sqlx::query("UPDATE local_issue_comments SET message='Revised only' WHERE id=?")
        .bind(comment)
        .execute(&pool)
        .await
        .unwrap();
    let dirty = read_project(Projection::Remote(""), vector(1.0, 0.0))
        .await
        .unwrap();
    assert_eq!(dirty["coverage"]["indexed_issues"], 0);
    assert_eq!(dirty["items"], json!([]));
    let issue = issue_embedding::pending(&pool, None, fingerprint)
        .await
        .unwrap()
        .unwrap();
    let changes: Vec<_> = issue.documents_to_embed().collect();
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].source, DocumentSource::Comment(comment));
    assert_eq!(changes[0].text, "Revised only");

    sqlx::query("DELETE FROM local_issue_comments WHERE id=?")
        .bind(comment)
        .execute(&pool)
        .await
        .unwrap();
    assert!(
        !issue_embedding::save_if_current(&pool, &issue, fingerprint, &[])
            .await
            .unwrap()
    );
    let fresh = issue_embedding::pending(&pool, None, fingerprint)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(fresh.documents_to_embed().count(), 0);
    assert!(
        issue_embedding::save_if_current(&pool, &fresh, fingerprint, &[])
            .await
            .unwrap()
    );
    let recovered = read_project(Projection::Remote(""), vector(1.0, 0.0))
        .await
        .unwrap();
    assert_eq!(recovered["coverage"]["indexed_issues"], 1);
    assert_eq!(recovered["items"][0]["distance"], 1.0);
    assert_eq!(
        recovered["items"][0]["match_source"],
        body["items"][0]["match_source"]
    );

    sqlx::query(
        "UPDATE issue_versions SET acceptance_result='Accepted with coverage limits' WHERE id=?",
    )
    .bind(specification)
    .execute(&pool)
    .await
    .unwrap();
    let result = issue_embedding::pending(&pool, None, fingerprint)
        .await
        .unwrap()
        .unwrap();
    let expected_result = DocumentSource::AcceptanceResult(specification);
    assert_eq!(
        result
            .documents_to_embed()
            .map(|doc| doc.source)
            .collect::<Vec<_>>(),
        [expected_result]
    );
    assert!(
        issue_embedding::save_if_current(
            &pool,
            &result,
            fingerprint,
            &[EmbeddedDocument {
                source: expected_result,
                chunks: vec![vector(0.0, -1.0)]
            }]
        )
        .await
        .unwrap()
    );
    for (projection, items) in [
        (Projection::Remote(canonical), "items"),
        (Projection::Stdio(canonical), "issues"),
    ] {
        let report = read_project(projection, vector(0.0, -1.0)).await.unwrap();
        assert_eq!(
            report[items][0]["match_source"],
            json!({"kind":"acceptance_result","version_id":specification})
        );
    }
}
