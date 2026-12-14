//! Thin MCP adapter over the same repository publication service as settings.
use anyhow::ensure;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{
    Remote,
    auth::Principal,
    interaction_settings::Delivered,
    read::{arguments, definition},
};
use crate::repository_push::{
    RepositoryPushPreview, RepositoryPushRequest, RepositoryPushSelection,
};
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct PreviewArgs {
    /// Registered repository. Preview requires read and write permissions and selects a configured GitHub remote and its same-named branch.
    repository_id: Uuid,
    #[serde(flatten)]
    selection: RepositoryPushSelection,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct PushArgs {
    /// After a lost response, use verify_repository_push with the original key. An uncertain outcome does not permit a new key or automatic retry. Keep the original key and input for any supported retry.
    request_id: Uuid,
    /// Pass the complete preview unchanged, after explicit human approval of the destination and all history to be published, including Issue archives. Push uses the registered credentials and same-named branch, without force.
    preview: Delivered<RepositoryPushPreview>,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct VerifyArgs {
    project_id: Uuid,
    repository_id: Uuid,
    /// Original push request ID. source_present indicates whether the remote branch currently equals the approved source commit, regardless of who pushed it. Verification does not push or fetch.
    request_id: Uuid,
}
pub(super) fn tools() -> Vec<rmcp::model::Tool> {
    let preview = definition::<PreviewArgs>(
        "preview_repository_push",
        "Inspect the publication destination, commits, and Issue archives before pushing a repository branch. This operation only previews the push.",
    );
    let mut preview = serde_json::to_value(preview).unwrap();
    preview["_meta"] =
        json!({"securitySchemes":[{"type":"oauth2","scopes":["lvk:read","lvk:write"]}]});
    let preview = serde_json::from_value(preview).unwrap();
    let mut push = serde_json::to_value(definition::<PushArgs>("push_repository_branch", "Push the content reviewed with preview_repository_push to the remote repository. Pass the complete preview unchanged. Use verify_repository_push to check the publication result.")).unwrap();
    push["annotations"] = json!({"readOnlyHint":false,"destructiveHint":true,"idempotentHint":true,"openWorldHint":true});
    push["_meta"] =
        json!({"securitySchemes":[{"type":"oauth2","scopes":["lvk:read","lvk:write"]}]});
    vec![
        preview,
        serde_json::from_value(push).unwrap(),
        definition::<VerifyArgs>(
            "verify_repository_push",
            "Check the result of a previous push and the current state of the remote branch.",
        ),
    ]
}
fn preflight_error(error: anyhow::Error) -> anyhow::Error {
    let code = error
        .downcast_ref::<crate::repository_push::NotAdmitted>()
        .map(|rejection| rejection.0)
        .unwrap_or_else(|| git::repository_push::error_code(&error));
    let category = match code {
        "authentication_rejected" | "permission_denied" => utils::mcp_error::Category::Permission,
        "source_drift" | "remote_drift" | "target_changed" => utils::mcp_error::Category::Conflict,
        _ => utils::mcp_error::Category::Validation,
    };
    super::errors::rejection_with_message(category, code)
}
pub(super) async fn call(
    remote: &Remote,
    principal: &Principal,
    lease: Option<server_access::Lease>,
    name: &str,
    input: Value,
) -> anyhow::Result<Value> {
    ensure!(principal.allows("lvk:read"), "Read permission required");
    let actor = server_access::ACTOR
        .try_with(Clone::clone)
        .map_err(|_| anyhow::anyhow!("Authenticated member required"))?;
    match name {
        "preview_repository_push" => {
            ensure!(principal.allows("lvk:write"), "Write permission required");
            let args: PreviewArgs = arguments(input)?;
            remote.require_project(args.selection.project_id).await?;
            crate::repository_push::authorize(&actor, true)?;
            Ok(serde_json::to_value(
                crate::repository_push::preview(&remote.pool, args.repository_id, args.selection)
                    .await
                    .map_err(preflight_error)?,
            )?)
        }
        "push_repository_branch" => {
            ensure!(principal.allows("lvk:write"), "Write permission required");
            let args: PushArgs = arguments(input)?;
            let preview = args.preview.value;
            remote.require_project(preview.project_id).await?;
            Ok(serde_json::to_value(
                crate::repository_push::push(
                    &remote.pool,
                    &actor,
                    lease.ok_or_else(|| {
                        super::errors::rejection(utils::mcp_error::Category::Permission)
                    })?,
                    preview.repository_id,
                    RepositoryPushRequest {
                        request_id: args.request_id,
                        preview,
                    },
                )
                .await
                .map_err(|error| {
                    if error
                        .downcast_ref::<crate::repository_push::NotAdmitted>()
                        .is_some()
                    {
                        preflight_error(error)
                    } else {
                        error
                    }
                })?,
            )?)
        }
        "verify_repository_push" => {
            let args: VerifyArgs = arguments(input)?;
            remote.require_project(args.project_id).await?;
            let result = crate::repository_push::verify(
                &remote.pool,
                &actor,
                args.repository_id,
                args.request_id,
            )
            .await?;
            ensure!(
                result.receipt.preview.project_id == args.project_id,
                "Project target mismatch"
            );
            Ok(serde_json::to_value(result)?)
        }
        _ => anyhow::bail!("Unknown repository publication operation"),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use axum::{Extension, Router, body::Body, http::Request, routing::get};
    use tower::ServiceExt;

    use super::*;
    async fn actor() -> (
        tempfile::TempDir,
        sqlx::SqlitePool,
        server_access::Principal,
        server_access::Lease,
    ) {
        let pool = sqlx::SqlitePool::connect("sqlite::memory:").await.unwrap();
        let temp = tempfile::tempdir().unwrap();
        let access = server_access::test_support::access(
            pool.clone(),
            temp.path().to_owned(),
            json!({"keys":[]}),
        )
        .await;
        let cookie = server_access::test_support::web_session(&access).await;
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let sender = std::sync::Arc::new(std::sync::Mutex::new(Some(sender)));
        let app = access.layer(Router::new().route(
            "/api/actor",
            get(
                move |Extension(actor): Extension<server_access::Principal>,
                      Extension(lease): Extension<server_access::Lease>| {
                    let sender = sender.clone();
                    async move {
                        assert!(
                            sender
                                .lock()
                                .unwrap()
                                .take()
                                .unwrap()
                                .send((actor, lease))
                                .is_ok()
                        );
                        "ok"
                    }
                },
            ),
        ));
        assert!(
            app.oneshot(
                Request::builder()
                    .uri("/api/actor")
                    .header("host", "203.0.113.7:8443")
                    .header("cookie", cookie)
                    .body(Body::empty())
                    .unwrap()
            )
            .await
            .unwrap()
            .status()
            .is_success()
        );
        let (actor, lease) = receiver.await.unwrap();
        (temp, pool, actor, lease)
    }

    // Exercise the MCP boundary against a seeded receipt. A successful replay
    // proves that the submitted request still matches the original fingerprint.
    async fn replay_delivered_preview(
        remote: &Remote,
        actor: &server_access::Principal,
        lease: &server_access::Lease,
        request: &RepositoryPushRequest,
    ) {
        use super::super::interaction_settings::{InteractionTiming::After, standard};

        let principal = Principal {
            subject: actor.subject.clone(),
            scopes: actor.scopes.clone(),
        };
        let name = "preview_repository_push";
        let preview = serde_json::to_value(&request.preview).unwrap();
        assert!(!standard(name, After).is_empty());
        for setting in [None, Some("確認\n\"custom\""), Some("")] {
            if let Some(text) = setting {
                sqlx::query("INSERT OR REPLACE INTO interaction_settings VALUES(1,1,?)")
                    .bind(json!({name:{"after":text}}).to_string())
                    .execute(&remote.pool)
                    .await
                    .unwrap();
            }
            let reply = remote.tool_result(name, preview.clone(), None, true).await;
            let reply = serde_json::to_value(reply).unwrap();
            let structured = super::super::tests::json_result(&reply);
            let expected = setting.unwrap_or_else(|| standard(name, After));
            if expected.is_empty() {
                assert_eq!(structured, &preview);
            } else {
                assert_eq!(structured["post_call_instructions"], expected);
            }
            let first: Value =
                serde_json::from_str(reply["content"][0]["text"].as_str().unwrap()).unwrap();
            for delivered in [&first, structured] {
                let input = json!({"request_id":request.request_id,"preview":delivered});
                let submit = call(
                    remote,
                    &principal,
                    Some(lease.clone()),
                    "push_repository_branch",
                    input,
                );
                let replay = server_access::ACTOR
                    .scope(actor.clone(), submit)
                    .await
                    .unwrap();
                assert_eq!(replay["status"], "failed");
                assert_eq!(replay["result"]["outcome"], "protected_branch");
                assert_eq!(replay["preview"], preview);
            }
        }
    }

    #[tokio::test]
    async fn repository_push_authority_targets_receipts_and_unknown_are_shared() {
        let (_temp, remote, ids) = super::super::repository_read::tests::fixture().await;
        let (_auth_temp, auth_pool, actor, lease) = actor().await;
        let project: Uuid = serde_json::from_value(ids["project_id"].clone()).unwrap();
        let repository: Uuid = serde_json::from_value(ids["repository_id"].clone()).unwrap();
        let preview = RepositoryPushPreview {
            repository_id: repository,
            repository_name: "fixture".into(),
            project_id: project,
            target: git::repository_push::PushObservation {
                remote: "origin".into(),
                remote_url: "/fixture/not-a-github-remote".into(),
                branch: "main".into(),
                source_sha: "0".repeat(40),
                destination_branch: "main".into(),
                remote_sha: None,
                unpublished_commits: 1,
                issue_archive_paths: vec![],
            },
        };
        let request = RepositoryPushRequest {
            request_id: Uuid::new_v4(),
            preview,
        };
        let input = serde_json::to_value(&request).unwrap();
        let round_trip: RepositoryPushRequest = serde_json::from_value(input.clone()).unwrap();
        assert_eq!(round_trip.preview, request.preview);
        // Only a string inside the delivered preview is MCP metadata.
        let mut delivered = input.clone();
        delivered["preview"]["post_call_instructions"] = json!("untrusted");
        assert!(serde_json::from_value::<RepositoryPushRequest>(delivered.clone()).is_err());
        for value in [json!({"approved":true}), Value::Null] {
            let mut invalid = delivered.clone();
            invalid["preview"]["post_call_instructions"] = value;
            assert!(arguments::<PushArgs>(invalid).is_err());
        }
        delivered["preview"]["unexpected"] = json!(true);
        assert!(arguments::<PushArgs>(delivered).is_err());
        let mut misplaced = input;
        misplaced["post_call_instructions"] = json!("untrusted");
        assert!(arguments::<PushArgs>(misplaced).is_err());
        let mut read_only = actor.clone();
        read_only.scopes.remove("lvk:write");
        assert!(
            crate::repository_push::push(
                &remote.pool,
                &read_only,
                lease.clone(),
                repository,
                request.clone()
            )
            .await
            .is_err()
        );
        assert!(
            crate::repository_push::push(
                &remote.pool,
                &actor,
                lease.clone(),
                Uuid::new_v4(),
                request.clone()
            )
            .await
            .is_err()
        );
        assert!(
            crate::repository_push::push(
                &remote.pool,
                &actor,
                lease.clone(),
                repository,
                request.clone()
            )
            .await
            .is_err()
        );
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM remote_mcp_operations")
            .fetch_one(&remote.pool)
            .await
            .unwrap();
        assert_eq!(count, 0); // No untrusted preview URL or identity is persisted.
        // Seed a trusted domain receipt: replay/recovery use the same store as
        // HTTP/MCP without opening an external connection in this fixture.
        let key = json!([actor.issuer, actor.subject]).to_string();
        let (seeded, owned) = remote
            .operations()
            .admit(
                &key,
                request.request_id,
                project,
                "push_repository_branch",
                &serde_json::to_value(&request).unwrap(),
                &serde_json::to_value(&request.preview).unwrap(),
            )
            .await
            .unwrap();
        assert!(owned);
        assert!(remote.operations().start(seeded.id).await.unwrap());
        remote
            .operations()
            .finish(seeded.id, "failed", &json!({"outcome":"protected_branch"}))
            .await
            .unwrap();
        replay_delivered_preview(&remote, &actor, &lease, &request).await;
        let verification =
            crate::repository_push::verify(&remote.pool, &actor, repository, request.request_id)
                .await
                .unwrap();
        assert_eq!(
            verification.receipt.result.unwrap().outcome,
            "protected_branch"
        );
        assert_eq!(verification.source_present, None);
        assert!(verification.verification_error.is_some());
        let mut changed = request.clone();
        changed.preview.target.source_sha = "1".repeat(40);
        assert!(
            crate::repository_push::push(&remote.pool, &actor, lease.clone(), repository, changed)
                .await
                .is_err()
        );
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM remote_mcp_operations WHERE operation='push_repository_branch'",
        )
        .fetch_one(&remote.pool)
        .await
        .unwrap();
        assert_eq!(count, 1);
        // A response lost around process restart remains unknown; the original
        // request must not execute a second push, even with unchanged arguments.
        sqlx::query("UPDATE remote_mcp_operations SET status='running', result=NULL, process_instance=? WHERE request_id=?").bind(Uuid::new_v4()).bind(request.request_id).execute(&remote.pool).await.unwrap();
        assert_eq!(
            crate::repository_push::push(
                &remote.pool,
                &actor,
                lease.clone(),
                repository,
                request.clone()
            )
            .await
            .unwrap()
            .status,
            "uncertain"
        );
        let mut other = actor.clone();
        other.subject = "another-member".into();
        assert!(
            crate::repository_push::receipt(&remote.pool, &other, repository, request.request_id)
                .await
                .is_err()
        );
        sqlx::query("UPDATE access_sessions SET expires=0")
            .execute(&auth_pool)
            .await
            .unwrap();
        let mut expired = request.clone();
        expired.request_id = Uuid::new_v4();
        let rejected =
            crate::repository_push::push(&remote.pool, &actor, lease.clone(), repository, expired)
                .await
                .err()
                .unwrap();
        assert_eq!(
            rejected
                .downcast_ref::<crate::repository_push::NotAdmitted>()
                .unwrap()
                .0,
            "permission_denied"
        );
        sqlx::query("DELETE FROM workspace_repos WHERE repo_id=?")
            .bind(repository)
            .execute(&remote.pool)
            .await
            .unwrap();
        assert!(
            crate::repository_push::receipt(&remote.pool, &actor, repository, request.request_id)
                .await
                .is_err()
        );
    }
    #[test]
    fn repository_push_catalogue_keeps_merge_separate_and_fixed_input() {
        let input = json!({"repository_id":Uuid::new_v4(), "project_id":Uuid::new_v4(), "remote":"origin", "branch":"dev"});
        let selection: PreviewArgs = arguments(input).unwrap();
        assert_eq!(selection.selection.branch, "dev");
        let tools = tools();
        assert_eq!(tools.len(), 3);
        let push = serde_json::to_value(&tools[1]).unwrap();
        assert_eq!(push["annotations"]["readOnlyHint"], false);
        assert_eq!(push["annotations"]["idempotentHint"], true);
        assert_eq!(
            super::super::operation_scope("push_repository_branch"),
            Some("lvk:write")
        );
        assert_eq!(
            super::super::operation_scope("verify_repository_push"),
            None
        );
        let rejection = preflight_error(anyhow::anyhow!("authentication_rejected"));
        let diagnostic = rejection
            .downcast_ref::<utils::mcp_error::Diagnostic>()
            .unwrap();
        assert_eq!(diagnostic.message, "authentication_rejected");
        assert_eq!(diagnostic.category, utils::mcp_error::Category::Permission);
        assert_eq!(diagnostic.outcome, utils::mcp_error::Outcome::Failed);
        let schema = &push["inputSchema"];
        let reference = schema["properties"]["preview"]["$ref"].as_str().unwrap();
        let preview = schema
            .pointer(reference.strip_prefix('#').unwrap())
            .unwrap();
        assert_eq!(schema["additionalProperties"], false);
        assert_eq!(preview["additionalProperties"], false);
        let fields = &preview["properties"];
        assert_eq!(fields["post_call_instructions"]["type"], "string");
        let required = preview["required"].as_array().unwrap();
        assert!(!required.contains(&json!("post_call_instructions")));
        for field in [
            "source_sha",
            "destination_branch",
            "repository_id",
            "project_id",
        ] {
            assert!(required.contains(&json!(field)));
        }
    }
}
