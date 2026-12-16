use serde_json::{Value, json};

fn object(properties: Value) -> Value {
    let required = properties.as_object().unwrap().keys().collect::<Vec<_>>();
    json!({"type":"object","properties":properties,"required":required,"additionalProperties":false})
}

/// MCP discovery describes exactly the data inside the signed envelope.
pub(crate) fn payload_schema(name: &str) -> Value {
    let uuid = json!({"type":"string","format":"uuid"});
    let string = json!({"type":"string"});
    let boolean = json!({"type":"boolean"});
    let issue = object(json!({
        "project_id":uuid,"issue_id":uuid,"simple_id":string,"status_id":uuid,
        "status":string,"archived":boolean
    }));
    let mut fields = json!({
        "schema_version":{"type":"integer","const":1},"event_id":uuid,
        "event_type":{"type":"string","const":name},
        "occurred_at":{"type":"string","format":"date-time"},"project_id":uuid
    });
    if name.starts_with("auto_merge.") {
        fields["auto_merge_id"] = uuid;
        fields["source_issues"] = json!({"type":"array","items":issue});
        fields["published"] = json!({"type":["boolean","null"]});
        fields["needs_reconciliation"] = boolean;
        fields["status"] = string;
        return object(fields);
    }
    fields["issue"] = issue;
    if !name.starts_with("issue.") {
        fields["workspace_id"] = uuid.clone();
    }
    if !(name.starts_with("issue.") || name.starts_with("workspace.")) {
        fields["session_id"] = uuid.clone();
    }
    if name.starts_with("run.") || name.starts_with("question.") || name.starts_with("approval.") {
        fields["run_id"] = uuid.clone();
        fields["run_attempt_id"] = uuid.clone();
        fields["execution_mode"] = string.clone();
        fields["run_status"] = string.clone();
    }
    match name {
        "issue.updated" => {
            fields["changed_fields"] = json!({"type":"array","minItems":1,"items":string})
        }
        "issue.comment_added" => fields["comment_id"] = uuid,
        "issue.status_changed" => fields["previous_status_id"] = uuid,
        _ if name.starts_with("question.") => {
            fields["kind"] = string.clone();
            fields["question_ids"] = json!({"type":"array","minItems":1,"items":string});
        }
        _ if name.starts_with("approval.") => {
            fields["kind"] = json!({"type":"string","const":"approval"});
            fields["approval_id"] = string;
            if name == "approval.resolved" {
                fields["approved"] = boolean;
            }
        }
        _ => {}
    }
    let mut result = object(fields);
    if !name.starts_with("issue.") {
        result["required"]
            .as_array_mut()
            .unwrap()
            .retain(|field| field != "issue");
    }
    result
}
