use super::*;

async fn fixture() -> (SqlitePool, Uuid) {
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    sqlx::migrate!("../db/migrations").run(&pool).await.unwrap();
    let repo = db::models::repo::Repo::find_or_create(
        &pool,
        std::path::Path::new("/nonexistent-checkout"),
        "fixture",
    )
    .await
    .unwrap();
    (pool, repo.id)
}
async fn save(
    pool: &SqlitePool,
    id: Uuid,
    revision: &str,
    content: Option<&str>,
) -> Result<ValidationSettings, ApiError> {
    save_settings(
        pool,
        id,
        SaveValidationSettings {
            expected_revision: revision.into(),
            content: content.map(str::to_owned),
        },
    )
    .await
}

#[test]
fn legacy_json_validation_and_multiline_commands() {
    assert_eq!(
        parse_commands("{\"commands\":[\"echo first\\necho second\",\"false\"]}").unwrap(),
        ["echo first\necho second", "false"]
    );
    for text in [
        "{}",
        "[]",
        "null",
        "{",
        r#"{"commands":[]}"#,
        r#"{"commands":[1]}"#,
        r#"{"commands":[" "]}"#,
        r#"{"commands":[" true "]}"#,
        r#"{"commands":[":"]}"#,
        r#"{"commands":["exit 0"]}"#,
        r#"{"commands":["test -f ok"],"extra":true}"#,
    ] {
        assert!(parse_commands(text).is_err(), "{text}");
    }
    assert!(
        parse_commands(&serde_json::json!({"commands": vec!["echo check"; 32]}).to_string())
            .is_ok()
    );
    assert!(
        parse_commands(&serde_json::json!({"commands": vec!["echo check"; 33]}).to_string())
            .is_err()
    );
}

#[tokio::test]
async fn round_trip_conflict_clear_and_frozen_evidence_without_checkout() {
    let (pool, id) = fixture().await;
    let before = read_settings(&pool, id).await.unwrap();
    assert_eq!(before.content, None);
    assert!(
        crate::routes::integrations::support::validation_suggestions(&pool, id)
            .await
            .unwrap()
            .1
            .is_empty()
    );
    let content = r#"{"commands":["touch must-not-run"]}"#;
    let saved = save(&pool, id, &before.revision, Some(content))
        .await
        .unwrap();
    assert_eq!(read_settings(&pool, id).await.unwrap(), saved);
    assert!(matches!(
        save(&pool, id, &before.revision, Some(content)).await,
        Err(ApiError::Conflict(_))
    ));
    let suggestions = crate::routes::integrations::support::validation_suggestions(&pool, id)
        .await
        .unwrap()
        .1;
    let frozen = serde_json::to_value(&suggestions).unwrap();
    assert!(suggestions[0].evidence.contains(&id.to_string()));
    assert!(suggestions[0].evidence.ends_with(&saved.revision));
    let cleared = save(&pool, id, &saved.revision, None).await.unwrap();
    assert!(
        crate::routes::integrations::support::validation_suggestions(&pool, id)
            .await
            .unwrap()
            .1
            .is_empty()
    );
    assert_eq!(serde_json::to_value(&suggestions).unwrap(), frozen);
    assert_ne!(cleared.revision, before.revision);
    assert!(
        save(&pool, id, &before.revision, Some(content))
            .await
            .is_err()
    );
    for bad in [r#"{"commands":[]}"#, r#"{"commands":["true"]}"#] {
        assert!(matches!(
            save(&pool, id, &cleared.revision, Some(bad)).await,
            Err(ApiError::BadRequest(_))
        ));
    }
    assert!(matches!(
        save(
            &pool,
            id,
            &cleared.revision,
            Some(&"x".repeat(MAX_BYTES + 1))
        )
        .await,
        Err(ApiError::PayloadTooLarge)
    ));
    assert_eq!(read_settings(&pool, id).await.unwrap(), cleared);
    let (a, b) = tokio::join!(
        save(&pool, id, &cleared.revision, Some(content)),
        save(&pool, id, &cleared.revision, Some(content))
    );
    assert_ne!(a.is_ok(), b.is_ok());
    pool.close().await;
    assert!(
        save(&pool, id, &cleared.revision, Some(content))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn one_time_import_of_confirmed_local503_commands_and_legacy_payload() {
    let (pool, id) = fixture().await;
    // Evidence fixture from aca14e3a9d8c9b84d4974e8b43712c2a00906eea,
    // blob fbc4763bde37518099f89af7bd3d5324ef26c00a. Never a runtime default.
    let content = serde_json::json!({"commands": [
        "pnpm install --frozen-lockfile", "pnpm --dir packages/local-web run build",
        "pnpm run check", "pnpm run lint", "pnpm run backend:test"
    ]})
    .to_string();
    let saved = save(&pool, id, "0", Some(&content)).await.unwrap();
    assert_eq!(read_settings(&pool, id).await.unwrap(), saved);
    assert!(save(&pool, id, "0", Some(&content)).await.is_err());
    let (revision, commands) =
        crate::routes::integrations::support::validation_suggestions(&pool, id)
            .await
            .unwrap();
    assert_eq!(revision.as_deref(), Some(saved.revision.as_str()));
    assert_eq!(commands.len(), 5);
    let payload = db::models::integration::IntegrationPayload {
        validation_suggestions: commands,
        validation_settings_revision: revision,
        validation_mode: db::models::integration::IntegrationValidationMode::Full,
        ..Default::default()
    };
    let frozen = serde_json::to_string(&payload).unwrap();
    let project_id = Uuid::new_v4();
    let run_id = Uuid::new_v4();
    sqlx::query("INSERT INTO projects(id, name) VALUES (?, 'settings fixture')")
        .bind(project_id)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO integration_runs(id, request_key, project_id, repository_id, storage_identity, target_ref, status, payload) VALUES (?, ?, ?, ?, '/fixture', 'refs/heads/main', 'validating', ?)")
        .bind(run_id).bind(run_id.to_string()).bind(project_id).bind(id).bind(&frozen)
        .execute(&pool).await.unwrap();
    save(&pool, id, &saved.revision, None).await.unwrap();
    let persisted: String = sqlx::query_scalar("SELECT payload FROM integration_runs WHERE id = ?")
        .bind(run_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(persisted, frozen);
    let resumed = db::models::integration::IntegrationRun::find(&pool, run_id)
        .await
        .unwrap()
        .payload
        .0;
    assert_eq!(resumed.validation_suggestions.len(), 5);
    assert_eq!(
        resumed.validation_mode,
        db::models::integration::IntegrationValidationMode::Full
    );
    assert_eq!(serde_json::to_string(&resumed).unwrap(), frozen);
    let mut legacy = serde_json::to_value(&payload).unwrap();
    legacy
        .as_object_mut()
        .unwrap()
        .remove("validation_settings_revision");
    legacy["validation_suggestions"][0]["evidence"] =
        "old-sha:.lvk/integration-validation.json".into();
    let old: db::models::integration::IntegrationPayload =
        serde_json::from_value(legacy.clone()).unwrap();
    assert!(old.validation_settings_revision.is_none());
    assert_eq!(serde_json::to_value(old).unwrap(), legacy);
    legacy.as_object_mut().unwrap().remove("validation_mode");
    let missing: db::models::integration::IntegrationPayload =
        serde_json::from_value(legacy).unwrap();
    assert_eq!(
        missing.validation_mode,
        db::models::integration::IntegrationValidationMode::Auto
    );
}

#[test]
fn clearing_requires_explicit_null_and_requests_reject_unknown_fields() {
    assert!(
        serde_json::from_str::<SaveValidationSettings>(r#"{"expected_revision":"0"}"#).is_err()
    );
    assert!(
        serde_json::from_str::<SaveValidationSettings>(
            r#"{"expected_revision":"0","content":null,"branch":"main"}"#
        )
        .is_err()
    );
    assert!(
        serde_json::from_str::<SaveValidationSettings>(
            r#"{"expected_revision":"0","content":null}"#
        )
        .unwrap()
        .content
        .is_none()
    );
}
