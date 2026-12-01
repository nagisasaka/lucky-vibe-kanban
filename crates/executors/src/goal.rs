//! Goal text construction and provider-specific admission limits.
use crate::executors::ExecutorError;

pub const CODEX_OBJECTIVE_MAX_CHARS: usize = 4_000;

pub fn concurrency_constraint(limit: Option<u16>) -> String {
    match limit {
        Some(0) => {
            "\n\nExecution constraint: do not spawn or delegate to subagents for this goal.".into()
        }
        Some(limit) => format!(
            "\n\nExecution constraint: when work can be divided safely, use at most {limit} concurrent spawned subagents (excluding the primary agent). Avoid concurrent writes to the same files."
        ),
        None => String::new(),
    }
}

pub fn compose_prompt(
    prompt: &str,
    profile_append: Option<&str>,
    concurrency: Option<u16>,
) -> String {
    format!(
        "{prompt}{}{}",
        profile_append.unwrap_or_default(),
        concurrency_constraint(concurrency)
    )
}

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
