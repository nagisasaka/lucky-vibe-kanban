//! Goal text construction and provider-specific admission limits.
use crate::executors::ExecutorError;

pub const CODEX_OBJECTIVE_MAX_CHARS: usize = 4_000;

pub fn validate_objective(
    provider: &str,
    limit: usize,
    objective: &str,
    supplied: Option<&str>,
) -> Result<(), ExecutorError> {
    let count = objective.chars().count();
    if count <= limit {
        return Ok(());
    }
    let detail = supplied.map(|text| {
        let supplied_count = text.chars().count();
        let added = count.saturating_sub(supplied_count);
        let allowed = limit.saturating_sub(added);
        format!(" Supplied objective: {supplied_count} characters. LVK additions: {added} characters. Maximum supplied objective with these additions: {allowed} characters.")
    }).unwrap_or_default();
    Err(ExecutorError::Io(std::io::Error::other(format!(
        "{provider} Goal objective is {count} characters; maximum is {limit}. Shorten the instructions.{detail}"
    ))))
}

pub fn validate_codex_objective(objective: &str) -> Result<(), ExecutorError> {
    validate_objective("Codex", CODEX_OBJECTIVE_MAX_CHARS, objective, None)
}
