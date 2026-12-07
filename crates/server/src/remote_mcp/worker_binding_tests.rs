use serde_json::json;
use uuid::Uuid;
#[tokio::test]
async fn worker_id_mixing_is_rejected_without_claiming_caller_run_authentication() {
    let (remote, _, _, target, _) = super::runtime_write_tests::fixture().await;
    // This fixture normally stores an intentionally minimal envelope. The
    // real worker reader deserializes the complete persisted request.
    let envelope = json!({"schema_version":1,"payload_version":1,"request_id":Uuid::new_v4(),"idempotency_key":"worker-fixture","session_id":target.session_id,"agent_run_id":target.agent_run_id,"turn_id":Uuid::new_v4(),"correlation_id":Uuid::new_v4(),"intent":"initial","runtime_profile_id":"CODEX:default","provider_id":"codex","workspace":{"workspace_id":target.workspace_id,"mode":"shared_workspace","path":"/fixture"},"input":{"message_id":Uuid::new_v4(),"role":"user","content":"fixture"},"created_at":chrono::Utc::now()});
    sqlx::query("UPDATE agent_runs SET request_envelope=? WHERE id=?")
        .bind(envelope.to_string())
        .bind(target.agent_run_id)
        .execute(&remote.pool)
        .await
        .unwrap();
    let agent = db::models::agent_runtime::AgentRunRecord::find(&remote.pool, target.agent_run_id)
        .await
        .unwrap()
        .unwrap();
    let check = crate::routes::integrations::conversation::require_worker_ids;
    assert!(
        check(
            &remote.pool,
            agent.workspace_id,
            agent.id,
            Some(agent.session_id),
            agent.correlation_id
        )
        .await
        .is_ok()
    );
    assert!(
        check(
            &remote.pool,
            Uuid::new_v4(),
            agent.id,
            Some(agent.session_id),
            agent.correlation_id
        )
        .await
        .is_err()
    );
    assert!(
        check(
            &remote.pool,
            agent.workspace_id,
            agent.id,
            Some(Uuid::new_v4()),
            agent.correlation_id
        )
        .await
        .is_err()
    );
    assert!(
        check(
            &remote.pool,
            agent.workspace_id,
            agent.id,
            Some(agent.session_id),
            Uuid::new_v4()
        )
        .await
        .is_err()
    );
    // A consistent tuple passes this guard; no caller-Run credential is checked.
    // This test does not claim rejection of a different caller using that tuple.
}
