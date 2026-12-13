use anyhow::ensure;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use utils::mcp_error::Category;
use uuid::Uuid;

use super::{
    Remote,
    auth::Principal,
    errors,
    read::{arguments, definition, page},
};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct List {
    project_id: Uuid,
    issue_id: Uuid,
    cursor: Option<Uuid>,
    /// Items per page (default 20, capped at 50).
    #[serde(default = "super::default_limit")]
    #[schemars(range(min = 1))]
    limit: u64,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Assign {
    project_id: Uuid,
    issue_id: Uuid,
    user_id: Uuid,
    request_id: Uuid,
}

pub(super) fn tools() -> Vec<rmcp::model::Tool> {
    let mut tools = vec![definition::<List>(
        "list_issue_assignees",
        "Read human assignments on an Issue. Continue with next_cursor.",
    )];
    for (name, description) in [
        (
            "assign_issue",
            "Assign a user returned by list_members to this Issue.",
        ),
        (
            "unassign_issue",
            "Remove this member's assignment from this Issue.",
        ),
    ] {
        let mut tool = serde_json::to_value(definition::<Assign>(name, description))
            .expect("assignment schema");
        tool["_meta"] =
            json!({"securitySchemes":[{"type":"oauth2","scopes":["lvk:read","lvk:write"]}]});
        tool["annotations"] = json!({"readOnlyHint":false,"idempotentHint":true,"destructiveHint":name=="unassign_issue","openWorldHint":false});
        tools.push(serde_json::from_value(tool).expect("assignment tool"));
    }
    tools
}

pub(super) async fn call(
    remote: &Remote,
    principal: &Principal,
    issuer: &str,
    name: &str,
    input: Value,
) -> anyhow::Result<Value> {
    if name == "list_issue_assignees" {
        let args: List = arguments(input)?;
        remote.require_issue(args.project_id, args.issue_id).await?;
        let limit = super::read::page_limit(args.limit, 50)?;
        let rows:Vec<(Uuid,Uuid,String)>=sqlx::query_as("SELECT id,user_id,assigned_at FROM local_issue_assignees WHERE issue_id=? AND (? IS NULL OR id>?) ORDER BY id LIMIT ?")
            .bind(args.issue_id).bind(args.cursor).bind(args.cursor).bind(limit+1).fetch_all(&remote.pool).await?;
        return Ok(page(
            rows.into_iter()
                .map(|(id, user, at)| json!({"id":id,"user_id":user,"assigned_at":at}))
                .collect(),
            limit,
        ));
    }
    ensure!(
        principal.allows("lvk:write"),
        errors::rejection(Category::Permission)
    );
    let args: Assign = arguments(input.clone())?;
    remote.require_project(args.project_id).await?;
    let owned = remote.clone();
    let issuer = issuer.to_owned();
    let add = name == "assign_issue";
    let receipt = remote
        .operations()
        .submit_and_wait(
            remote.principal_key(principal),
            args.request_id,
            args.project_id,
            name.into(),
            input,
            json!({"issue_id":args.issue_id,"user_id":args.user_id}),
            move |id| async move {
                match mutate(&owned, &args, &issuer, add, id).await {
                    Ok(value) => ("succeeded", value),
                    Err(error) => {
                        let diagnostic = errors::diagnostic(&error, false);
                        let uncertain = diagnostic.outcome == utils::mcp_error::Outcome::Unknown;
                        (
                            if uncertain { "uncertain" } else { "failed" },
                            json!({"error":diagnostic}),
                        )
                    }
                }
            },
        )
        .await?;
    Ok(remote.receipt_value(receipt))
}

async fn mutate(
    remote: &Remote,
    args: &Assign,
    issuer: &str,
    add: bool,
    operation: Uuid,
) -> anyhow::Result<Value> {
    let mut tx = remote.pool.begin_with("BEGIN IMMEDIATE").await?;
    let issue: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM local_issues WHERE id=? AND project_id=?)")
            .bind(args.issue_id)
            .bind(args.project_id)
            .fetch_one(&mut *tx)
            .await?;
    ensure!(issue, errors::rejection(Category::NotFound));
    if add {
        let active = if issuer == "urn:lvk:local" {
            args.user_id == Uuid::from_u128(1)
        } else {
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM access_members WHERE id=? AND issuer=? AND state='active')")
                .bind(args.user_id.to_string()).bind(issuer).fetch_one(&mut *tx).await?
        };
        ensure!(active, errors::rejection(Category::NotFound));
        crate::routes::local_remote::assign_issue_on(
            &mut tx,
            operation,
            args.issue_id,
            args.user_id,
        )
        .await?;
    } else {
        sqlx::query("DELETE FROM local_issue_assignees WHERE issue_id=? AND user_id=?")
            .bind(args.issue_id)
            .bind(args.user_id)
            .execute(&mut *tx)
            .await?;
    }
    let value = json!({"issue_id":args.issue_id,"user_id":args.user_id,"assigned":add});
    remote
        .operations()
        .succeed_in(&mut tx, operation, &value)
        .await?;
    tx.commit().await.map_err(|e| {
        if db::commit_definitely_rejected(&e) {
            errors::rejection(errors::database_category(&e))
        } else {
            errors::unknown()
        }
    })?;
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote_mcp::runtime_write_tests::fixture;
    #[tokio::test]
    async fn assignments_use_only_active_members_of_the_selected_issuer_and_rollback_with_receipt()
    {
        let (remote, _, principal, target, issue) = fixture().await;
        let allowed = Uuid::new_v4();
        let foreign = Uuid::new_v4();
        let disabled = Uuid::new_v4();
        for (member, issuer, state) in [
            (allowed, "external", "active"),
            (foreign, "other", "active"),
            (disabled, "external", "disabled"),
        ] {
            sqlx::query("INSERT INTO access_members(id,issuer,subject,display_name,state,role,created_at) VALUES(?,?,?,'Test',?,'member',0)")
                .bind(member.to_string()).bind(issuer).bind(member.to_string()).bind(state).execute(&remote.pool).await.unwrap();
        }
        let assign = |member| {
            call(
                &remote,
                &principal,
                "external",
                "assign_issue",
                json!({"project_id":target.project_id,"issue_id":issue,"user_id":member,"request_id":Uuid::new_v4()}),
            )
        };
        assert_eq!(assign(foreign).await.unwrap()["status"], "failed");
        assert_eq!(assign(disabled).await.unwrap()["status"], "failed");
        sqlx::query("CREATE TRIGGER receipt_fault BEFORE UPDATE OF status ON remote_mcp_operations WHEN NEW.status='succeeded' BEGIN SELECT RAISE(ABORT,'fixture'); END").execute(&remote.pool).await.unwrap();
        assert_eq!(assign(allowed).await.unwrap()["status"], "failed");
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM local_issue_assignees WHERE issue_id=?"
            )
            .bind(issue)
            .fetch_one(&remote.pool)
            .await
            .unwrap(),
            0
        );
        sqlx::query("DROP TRIGGER receipt_fault")
            .execute(&remote.pool)
            .await
            .unwrap();
        assert_eq!(assign(allowed).await.unwrap()["status"], "succeeded");
        assert_eq!(assign(allowed).await.unwrap()["status"], "succeeded");
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM local_issue_assignees WHERE issue_id=?"
            )
            .bind(issue)
            .fetch_one(&remote.pool)
            .await
            .unwrap(),
            1
        );
    }
}
