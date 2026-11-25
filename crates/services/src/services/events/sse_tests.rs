//! Tests of the service's per-connection SSE source. The deployment adapter adds
//! the reset event; this module verifies snapshot/Ready/diff and reconnection.
use super::*;

async fn through_ready(stream: &mut UiStream) -> Vec<Value> {
    let mut patches = Vec::new();
    loop {
        let message = tokio::time::timeout(Duration::from_secs(5), stream.next())
            .await
            .expect("snapshot must reach Ready")
            .expect("stream open")
            .unwrap();
        match message {
            LogMsg::Ready => return patches,
            LogMsg::JsonPatch(patch) => patches.push(serde_json::to_value(patch).unwrap()),
            other => panic!("unexpected initial message: {other:?}"),
        }
    }
}

fn scratch_rows(patches: &[Value]) -> Vec<&Value> {
    patches
        .iter()
        .flat_map(|patch| patch.as_array().unwrap())
        .filter(|op| op["path"] == "/scratch")
        .collect()
}

async fn seed_scratch(pool: &SqlitePool, id: Uuid, content: &str) {
    Scratch::create(
        pool,
        id,
        &CreateScratch {
            payload: note(content),
        },
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn sse_reconnect_after_scratch_deletion_and_bursts_uses_current_state() {
    for mode in [SqliteJournalMode::Delete, SqliteJournalMode::Wal] {
        let (directory, pool, service) = fixture(mode).await;
        let id = Uuid::new_v4();
        seed_scratch(&pool, id, "before disconnect").await;
        let mut first = service.stream_all_raw().await.unwrap();
        let initial = through_ready(&mut first).await;
        assert_eq!(scratch_rows(&initial).len(), 1);
        drop(first);
        Scratch::delete(&pool, id, &ScratchType::WorkspaceNotes)
            .await
            .unwrap();
        let mut reconnected = service.stream_all_raw().await.unwrap();
        assert!(scratch_rows(&through_ready(&mut reconnected).await).is_empty());
        // A new connection has no previous row to delete: reset+empty snapshot
        // is sufficient, and a tombstone from the previous connection is wrong.
        assert!(
            tokio::time::timeout(Duration::from_millis(30), reconnected.next())
                .await
                .is_err()
        );

        seed_scratch(&pool, id, "burst start").await;
        for n in 0..12 {
            Scratch::update(
                &pool,
                id,
                &ScratchType::WorkspaceNotes,
                &UpdateScratch {
                    payload: note(&format!("burst-{n}")),
                },
            )
            .await
            .unwrap();
        }
        // Exceed the former MsgStore capacity (100,000) without DB traffic. A watch
        // wakeup may coalesce but cannot lose the obligation to read latest DB.
        for _ in 0..100_001 {
            ui_changes::notify(&pool, UiChange::Scratch);
        }
        let patch = next_patch(&mut reconnected).await;
        assert_eq!(patch[0]["value"]["payload"]["data"]["content"], "burst-11");
        assert!(
            tokio::time::timeout(Duration::from_millis(30), reconnected.next())
                .await
                .is_err()
        );
        drop(reconnected);
        drop(service);
        pool.close().await;
        drop(directory);
    }
}

#[tokio::test]
async fn sse_delete_before_snapshot_read_has_no_duplicate_removal() {
    for mode in [SqliteJournalMode::Delete, SqliteJournalMode::Wal] {
        let (directory, pool, service) = fixture(mode).await;
        let id = Uuid::new_v4();
        seed_scratch(&pool, id, "deleted before read").await;
        let mut held = Vec::new();
        for _ in 0..4 {
            held.push(pool.acquire().await.unwrap());
        }
        let mut stream = {
            let opening = service.stream_all_raw();
            futures::pin_mut!(opening);
            // All watches have subscribed; the first SQL read is blocked acquiring
            // a connection. This fixes the boundary, not SQLite mid-SELECT execution.
            assert!(futures::poll!(opening.as_mut()).is_pending());
            sqlx::query("DELETE FROM scratch WHERE id=?")
                .bind(id)
                .execute(&mut *held[0])
                .await
                .unwrap();
            ui_changes::notify(&pool, UiChange::Scratch);
            drop(held);
            opening.await.unwrap()
        };
        assert!(scratch_rows(&through_ready(&mut stream).await).is_empty());
        // The deletion was already included in the snapshot. Pending wakeups
        // cannot remove a row that this connection never received.
        assert!(
            tokio::time::timeout(Duration::from_millis(30), stream.next())
                .await
                .is_err()
        );
        drop(stream);
        drop(service);
        pool.close().await;
        drop(directory);
    }
}

#[tokio::test]
async fn sse_delete_after_snapshot_read_delivers_exactly_one_tombstone() {
    for mode in [SqliteJournalMode::Delete, SqliteJournalMode::Wal] {
        let (directory, pool, service) = fixture(mode).await;
        let id = Uuid::new_v4();
        seed_scratch(&pool, id, "snapshot row").await;
        let mut stream = service.stream_all_raw().await.unwrap();
        // Initial SQL snapshot is finished; messages have not yet been consumed.
        Scratch::delete(&pool, id, &ScratchType::WorkspaceNotes)
            .await
            .unwrap();
        let initial = through_ready(&mut stream).await;
        assert_eq!(scratch_rows(&initial).len(), 1);
        assert_eq!(scratch_rows(&initial)[0]["value"]["id"], id.to_string());
        assert_eq!(
            next_patch(&mut stream).await,
            json!([{"op":"replace","path":"/scratch","value":{"id":id,"payload":{"type":"WORKSPACE_NOTES"},"deleted":true}}])
        );
        ui_changes::notify(&pool, UiChange::All);
        assert!(
            tokio::time::timeout(Duration::from_millis(30), stream.next())
                .await
                .is_err()
        );
        drop(stream);
        drop(service);
        pool.close().await;
        drop(directory);
    }
}

#[tokio::test]
async fn sse_read_failure_ends_connection_and_reconnect_recovers_then_pool_close_ends_stream() {
    for mode in [SqliteJournalMode::Delete, SqliteJournalMode::Wal] {
        let (directory, pool, service) = fixture(mode).await;
        let id = Uuid::new_v4();
        seed_scratch(&pool, id, "retained").await;
        let mut stream = service.stream_all_raw().await.unwrap();
        through_ready(&mut stream).await;
        sqlx::query("ALTER TABLE scratch RENAME TO isolated_saved_scratch")
            .execute(&pool)
            .await
            .unwrap();
        ui_changes::notify(&pool, UiChange::Scratch);
        let failure = tokio::time::timeout(Duration::from_secs(5), stream.next())
            .await
            .unwrap()
            .unwrap();
        assert!(failure.is_err());
        assert!(stream.next().await.is_none());
        drop(stream);
        sqlx::query("ALTER TABLE isolated_saved_scratch RENAME TO scratch")
            .execute(&pool)
            .await
            .unwrap();
        let mut recovered = service.stream_all_raw().await.unwrap();
        let initial = through_ready(&mut recovered).await;
        assert_eq!(
            scratch_rows(&initial)[0]["value"]["payload"]["data"]["content"],
            "retained"
        );
        pool.close().await;
        assert!(
            tokio::time::timeout(Duration::from_secs(5), recovered.next())
                .await
                .unwrap()
                .is_none()
        );
        drop(recovered);
        drop(service);
        drop(directory);
    }
}

fn apply_map_patches(document: &mut Value, patches: &[Value]) {
    for value in patches {
        let patch: json_patch::Patch = serde_json::from_value(value.clone()).unwrap();
        json_patch::patch(document, &patch)
            .expect("strict JSON Patch application must never remove an absent map member");
    }
}

#[tokio::test]
async fn sse_workspace_delete_snapshot_boundaries_apply_strictly_once() {
    for mode in [SqliteJournalMode::Delete, SqliteJournalMode::Wal] {
        let (directory, pool, service) = fixture(mode).await;
        let id = Uuid::new_v4();
        let data = CreateWorkspace {
            branch: "sse-delete-boundary".into(),
            name: Some("sse fixture".into()),
        };
        Workspace::create(&pool, &data, id).await.unwrap();
        let mut held = Vec::new();
        for _ in 0..4 {
            held.push(pool.acquire().await.unwrap());
        }
        let mut before_read = {
            let opening = service.stream_all_raw();
            futures::pin_mut!(opening);
            // The subscriptions exist, but the initial query cannot acquire a
            // connection. We do not pause SQLite inside SELECT execution.
            assert!(futures::poll!(opening.as_mut()).is_pending());
            sqlx::query("DELETE FROM workspaces WHERE id=?")
                .bind(id)
                .execute(&mut *held[0])
                .await
                .unwrap();
            ui_changes::notify(&pool, UiChange::All);
            drop(held);
            opening.await.unwrap()
        };
        let mut document = json!({"workspaces":{},"execution_processes":{}});
        apply_map_patches(&mut document, &through_ready(&mut before_read).await);
        assert_eq!(document["workspaces"], json!({}));
        assert!(
            tokio::time::timeout(Duration::from_millis(30), before_read.next())
                .await
                .is_err()
        );
        assert!(
            Workspace::find_all_with_status(&pool, None, None)
                .await
                .unwrap()
                .is_empty()
        );
        drop(before_read);

        Workspace::create(&pool, &data, id).await.unwrap();
        let mut after_read = service.stream_all_raw().await.unwrap();
        // The snapshot contains this row, but its add/Ready are still queued.
        Workspace::delete(&pool, id).await.unwrap();
        let mut document = json!({"workspaces":{},"execution_processes":{}});
        apply_map_patches(&mut document, &through_ready(&mut after_read).await);
        assert_eq!(document["workspaces"][id.to_string()]["id"], id.to_string());
        let removed = next_patch(&mut after_read).await;
        assert_eq!(
            removed,
            json!([{"op":"remove","path":format!("/workspaces/{id}")} ])
        );
        apply_map_patches(&mut document, &[removed]);
        assert_eq!(document["workspaces"], json!({}));
        assert!(
            Workspace::find_all_with_status(&pool, None, None)
                .await
                .unwrap()
                .is_empty()
        );
        // Force another read to prove the tombstone is not retained/replayed.
        ui_changes::notify(&pool, UiChange::All);
        assert!(
            tokio::time::timeout(Duration::from_millis(30), after_read.next())
                .await
                .is_err()
        );
        drop(after_read);
        drop(service);
        pool.close().await;
        drop(directory);
    }
}
