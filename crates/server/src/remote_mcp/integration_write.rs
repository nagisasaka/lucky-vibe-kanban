//! Explicit decisions through the UI domain path; receipts never drive the engine.
use anyhow::ensure;
use db::models::integration::IntegrationRun;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use utils::mcp_error::Category;
use uuid::Uuid;

use super::{
    Remote,
    auth::Principal,
    operations::{self, Observation},
    read::{arguments, definition},
};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CancelArgs {
    auto_merge_id: Uuid,
    request_id: Uuid,
}

pub(super) fn tools() -> Vec<rmcp::model::Tool> {
    [
        definition::<CancelArgs>("cancel_auto_merge", "Stop an Auto-merge and confirm cancellation and reservation release. Published Git changes are preserved. Waits up to 30 seconds after target and permission checks. Check get_operation and get_auto_merge if the outcome is unconfirmed."),
    ].into_iter().map(|tool| {
        let mut value = serde_json::to_value(tool).unwrap();
        value["annotations"] = json!({"readOnlyHint":false,"destructiveHint":true,"idempotentHint":true,"openWorldHint":false});
        value["_meta"] = json!({"securitySchemes":[{"type":"oauth2","scopes":["lvk:read","lvk:merge"]}]});
        serde_json::from_value(value).unwrap()
    }).collect()
}

async fn find(remote: &Remote, project: Uuid, id: Uuid) -> anyhow::Result<IntegrationRun> {
    remote.require_project(project).await?;
    let run = IntegrationRun::find(&remote.pool, id)
        .await
        .map_err(|error| super::errors::rejection(super::errors::database_category(&error)))?;
    ensure!(
        run.project_id == project,
        super::errors::rejection_with_message(
            utils::mcp_error::Category::NotFound,
            "Auto-merge does not exist in this Project"
        )
    );
    Ok(run)
}

/// Read run and reservations in one SQLite snapshot. Terminal status alone is
/// insufficient: the engine saves cancelled before releasing its reservations.
pub(super) async fn observation(remote: &Remote, project: Uuid, id: Uuid) -> anyhow::Result<Value> {
    remote.require_project(project).await?;
    let mut tx = remote.pool.begin().await?;
    let run: IntegrationRun =
        sqlx::query_as("SELECT * FROM integration_runs WHERE id=? AND project_id=?")
            .bind(id)
            .bind(project)
            .fetch_one(&mut *tx)
            .await?;
    let reserved: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM integration_reservations WHERE run_id=?)")
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
    tx.commit().await?;
    Ok(json!({
        "auto_merge_id":id,"revision":run.updated_at,"status":run.status,
        "cancel_requested":run.cancel_requested,"published":run.payload.published,
        "publication_intent":run.payload.publication_intent,
        "terminal":matches!(run.status.as_str(),"cancelled"|"succeeded"|"failed"),
        "reservations_released":!reserved,
        "cancellation_complete":run.status=="cancelled" && !reserved,
    }))
}

pub(super) async fn call(
    remote: &Remote,
    principal: &Principal,
    name: &str,
    input: Value,
) -> anyhow::Result<Value> {
    ensure!(
        principal.allows("lvk:read") && principal.allows("lvk:merge"),
        super::errors::rejection_with_message(
            utils::mcp_error::Category::Permission,
            "Read and merge permissions required"
        )
    );
    ensure!(
        name == "cancel_auto_merge",
        super::errors::rejection_with_message(
            utils::mcp_error::Category::Validation,
            "Unknown Auto-merge operation"
        )
    );
    let args: CancelArgs = arguments(input.clone())?;
    let (id, request_id) = (args.auto_merge_id, args.request_id);
    let project = IntegrationRun::find(&remote.pool, id)
        .await
        .map_err(|e| super::errors::rejection(super::errors::database_category(&e)))?
        .project_id;
    remote.require_project(project).await?;
    let actions = remote
        .launch
        .clone()
        .ok_or_else(|| super::errors::rejection(Category::Unavailable))?;
    let owned = remote.clone();
    remote.submit_confirmed(
        &remote.principal_key(principal), request_id, project, name, input,
        json!({"auto_merge_id":id}), move |_, deadline| async move {
            if let Err(error) = find(&owned, project, id).await {
                return ("failed", json!({"message":super::errors::message(&error),"error":super::errors::diagnostic(&error,false).value()}));
            }
            let decision = match actions.cancel_integration(id).await {
                Ok(decision) => decision,
                Err(error) => {
                // Arbitrary domain errors can follow external effects. Only explicit
                // typed rejection evidence proves no effect; absence of a DB error does not.
                let diagnostic = super::errors::diagnostic(&error, true);
                let status = if diagnostic.outcome == utils::mcp_error::Outcome::Failed { "failed" } else { "uncertain" };
                    return (status, json!({"auto_merge_id":id,"message":super::errors::message(&error),"error":diagnostic.value(),"read_back":"get_auto_merge"}));
                }
            };
            if decision.payload.publication_intent || decision.payload.published
                || (!decision.cancel_requested && decision.status != "cancelled")
            {
                return ("failed", json!({"auto_merge_id":id,"code":"cancellation_unavailable",
                    "status":decision.status,"publication_intent":decision.payload.publication_intent,
                    "published":decision.payload.published,"cancellation_requested":false,"cancellation_complete":false}));
            }
            operations::confirm(deadline, || async {
                let Ok(mut value) = observation(&owned, project, id).await else {
                    return Observation::Unconfirmed(json!({"auto_merge_id":id,"cancellation_requested":decision.cancel_requested}));
                };
                value["cancellation_requested"] = json!(decision.cancel_requested);
                if value["cancellation_complete"] == true {
                    Observation::Reached(value)
                } else if value["status"] == "blocked" && value["cancel_requested"] == true {
                    value["code"] = json!("cancellation_failed");
                    Observation::Failed(value)
                } else if value["publication_intent"] == true
                    || (value["cancel_requested"] == false && value["status"] != "cancelled")
                {
                    Observation::Unconfirmed(value)
                } else {
                    Observation::Pending(value)
                }
            }).await
        }
    ).await
}
