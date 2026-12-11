//! Shared Issue mutation/CAS/receipt service. Authentication and legacy input
//! resolution belong to the adapters; no caller-provided identity is accepted here.
use serde_json::{Value, json};
use utils::mcp_error::Category;
use uuid::Uuid;

use super::operations::Receipt;
use crate::{error::ApiError, routes::local_remote};

pub(super) fn receipt_value(receipt: Receipt, project_url: impl Fn(Uuid) -> String) -> Value {
    let object = |raw: &str| {
        serde_json::from_str::<Value>(raw)
            .ok()
            .filter(Value::is_object)
    };
    let mut targets = object(&receipt.targets);
    if receipt.operation == "create_issue_version"
        && let Some(targets) = targets.as_mut().and_then(Value::as_object_mut)
    {
        targets.remove("atomic_clone");
    }
    let result = receipt.result.as_deref().and_then(object);
    // Older saved successful design-note receipts may contain full snapshots.
    // Project at every delivery (including get_operation/retry), without rewriting
    // the stored evidence or replacing committed revisions with current state.
    let result = if receipt.operation == "write_design_note" && receipt.status == "succeeded" {
        result
            .and_then(|v| {
                serde_json::from_value::<db::models::design_note::DesignNoteReceipt>(v).ok()
            })
            .and_then(|v| serde_json::to_value(v).ok())
    } else {
        result
    };
    let unreadable = targets.is_none()
        || (receipt.result.is_some() && result.is_none())
        || (matches!(receipt.status.as_str(), "succeeded" | "failed") && result.is_none());
    let status = if unreadable {
        "uncertain"
    } else {
        &receipt.status
    };
    let result = if unreadable {
        Some(
            json!({"code":"receipt_unreadable","message":"Stored operation evidence is incomplete or unreadable. Inspect these targets and the original request ID before any new request."}),
        )
    } else {
        result
    };
    let mut result = result;
    let diagnostic = if matches!(status, "failed" | "uncertain") {
        use utils::mcp_error::{Category, Diagnostic, Outcome};
        let category = result
            .as_ref()
            .and_then(|v| v.get("error"))
            .and_then(|v| v.get("category"))
            .and_then(|v| serde_json::from_value::<Category>(v.clone()).ok());
        let mut diagnostic = if status == "uncertain" {
            Diagnostic::new(Category::OutcomeUnknown, Outcome::Unknown)
        } else if let Some(category) = category {
            Diagnostic::new(category, Outcome::Failed)
        } else {
            super::errors::receipt_diagnostic(status, result.as_ref())
        };
        diagnostic.correlation_id = receipt.id;
        let mut diagnostic = diagnostic.value();
        if receipt.operation == "create_issue"
            && status == "failed"
            && let Some(id) = result
                .as_ref()
                .and_then(|result| result.pointer("/error/related_issue_id"))
                .and_then(Value::as_str)
                .and_then(|id| id.parse::<Uuid>().ok())
        {
            diagnostic["related_issue_id"] = json!(id);
        }
        if let Some(result) = result.as_mut().and_then(Value::as_object_mut)
            && result.contains_key("error")
        {
            result.insert("error".into(), diagnostic.clone());
        }
        Some(diagnostic)
    } else {
        None
    };
    let mut value = json!({"operation_id":receipt.id,"request_id":receipt.request_id,"project_id":receipt.project_id,"operation":receipt.operation,"targets":targets,"status":status,"result":result,"created_at":receipt.created_at,"updated_at":receipt.updated_at,"url":receipt.project_id.map(project_url)});
    if let Some(diagnostic) = diagnostic {
        value["error"] = diagnostic;
        utils::mcp_error::redact_failure_context(&mut value);
    }
    value
}

pub(super) fn parse_revision(value: &str) -> anyhow::Result<chrono::DateTime<chrono::Utc>> {
    value
        .parse::<chrono::DateTime<chrono::Utc>>()
        .or_else(|_| {
            chrono::NaiveDateTime::parse_from_str(value, "%Y-%m-%d %H:%M:%S%.f")
                .map(|v| v.and_utc())
        })
        .map_err(|_| super::errors::rejection(Category::Validation))
}

// Only our explicit validation errors leave the boundary. Domain errors may
// include SQL, filesystem paths or user-supplied data and are never forwarded.
pub(super) fn domain_failure(error: local_remote::IssueMutationError) -> (&'static str, Value) {
    use utils::mcp_error::{Category, Diagnostic, Outcome};
    let (status, category, outcome, code, message) = match error {
        local_remote::IssueMutationError::OutcomeUnknown(_) => (
            "uncertain",
            Category::OutcomeUnknown,
            Outcome::Unknown,
            "domain_outcome_unavailable",
            "Inspect this receipt and the Issue using the original request ID before any new request.",
        ),
        local_remote::IssueMutationError::Failed(error) => {
            let (category, code, message) = match error {
                ApiError::Conflict(_) => (
                    Category::Conflict,
                    "revision_conflict",
                    "Issue changed; read its current requirements before submitting a new update.",
                ),
                ApiError::BadRequest(ref message) if message == "Issue not found" => {
                    (Category::NotFound, "not_found", "Issue was not found.")
                }
                ApiError::BadRequest(ref message)
                    if matches!(
                        message.as_str(),
                        "status_id is required to create an Issue"
                            | "status_id does not identify a column in this Project"
                    ) =>
                {
                    (
                        Category::Validation,
                        "invalid_status_id",
                        if message.starts_with("status_id is required") {
                            "status_id is required to create an Issue"
                        } else {
                            "status_id does not identify a column in this Project"
                        },
                    )
                }
                ApiError::BadRequest(_) | ApiError::PayloadTooLarge => (
                    Category::Validation,
                    "validation_failed",
                    "Issue changes failed validation.",
                ),
                ApiError::Unauthorized | ApiError::Forbidden(_) => (
                    Category::Permission,
                    "permission_denied",
                    "Permission is required for this operation.",
                ),
                ApiError::Database(sqlx::Error::RowNotFound) => (
                    Category::NotFound,
                    "not_found",
                    "The requested target was not found.",
                ),
                ApiError::Database(sqlx::Error::Database(ref error))
                    if error
                        .code()
                        .and_then(|code| code.parse::<i32>().ok())
                        .is_some_and(|code| matches!(code & 0xff, 5 | 6)) =>
                {
                    (
                        Category::Busy,
                        "resource_busy",
                        "The database is busy; this Issue write was not committed.",
                    )
                }
                ApiError::Database(sqlx::Error::PoolTimedOut | sqlx::Error::PoolClosed) => (
                    Category::Unavailable,
                    "unavailable",
                    "The database is unavailable; this Issue write was not committed.",
                ),
                _ => (
                    Category::Internal,
                    "internal_error",
                    "The Issue write failed before commit.",
                ),
            };
            ("failed", category, Outcome::Failed, code, message)
        }
    };
    (
        status,
        json!({"code":code,"message":message,"error":Diagnostic::new(category, outcome).value()}),
    )
}
