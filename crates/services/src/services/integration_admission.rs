//! Short single-service admission barrier for filesystem mutations which cannot
//! participate in a SQLite transaction (manual Git/cleanup) and the in-memory
//! follow-up queue. NOT a business reservation or a model-execution lease.
//! Never hold this across model execution.
pub static MUTATIONS: std::sync::LazyLock<tokio::sync::Mutex<()>> =
    std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));

/// Same fixed identity on initial execution, continuation and recovery. This is
/// host execution context; the user's subsequent message remains unchanged.
pub fn worker_context(
    run: &db::models::integration::IntegrationRun,
    branch: &str,
    root: &std::path::Path,
    wiki_skill: Option<&std::path::Path>,
) -> String {
    use utils::repository_memory::DocumentationMode;
    let documentation = if let Some(skill) = wiki_skill {
        include_str!("../../../../assets/instructions/auto-merge/wiki.md")
            .replace("{openwiki_skill_path}", &skill.to_string_lossy())
    } else if run.payload.documentation_mode == DocumentationMode::General {
        include_str!("../../../../assets/instructions/auto-merge/general.md").to_owned()
    } else {
        include_str!("../../../../assets/instructions/auto-merge/disabled.md").to_owned()
    };
    let mut instructions = include_str!("../../../../assets/instructions/auto-merge/execution.md")
        .replace("{documentation_instructions}", documentation.trim_end());
    if wiki_skill.is_some() {
        instructions.push('\n');
        instructions.push_str(super::openwiki::AUTHORING_GUIDELINES);
    }
    let sources = run
        .payload
        .sources
        .iter()
        .map(|source| {
            serde_json::json!({
                "issue_id":source.selection.card_id,"workspace_id":source.selection.workspace_id,
                "commit":source.commit,"branch":source.branch,"title":source.title
            })
        })
        .collect::<Vec<_>>();
    let context = serde_json::json!({
        "integration_id":run.id, "repository_path":root.to_string_lossy(),
        "candidate_branch":branch, "target_branch":run.target_ref.trim_start_matches("refs/heads/"),
        "base_commit":run.payload.observed_target, "sources":sources,
        "skip_validation":run.payload.skip_validation,
        "validation_suggestions":run.payload.validation_suggestions
    });
    format!(
        "{instructions}\n# Auto-merge Execution Context\n\nWhen skip_validation is true, the user requests omission of additional verification. False means no omission was requested. It does not require running all checks or repeating valid verification.\n\n{context}"
    )
}

/// Once Wiki maintenance starts the private branch can contain setup side effects.
/// Missing map entry means ordinary selection. A present entry without a verified
/// Code commit disables selection instead of falling back to the writer's HEAD.
pub async fn wiki_code_candidates(
    pool: &sqlx::SqlitePool,
    repo: &db::models::repo::Repo,
    ids: &[uuid::Uuid],
) -> anyhow::Result<std::collections::HashMap<uuid::Uuid, Option<String>>> {
    let rows: Vec<(
        uuid::Uuid,
        String,
        sqlx::types::Json<Vec<serde_json::Value>>,
    )> = sqlx::query_as(
        "SELECT workspace_id,status,json_extract(payload,'$.history') FROM integration_runs
         WHERE repository_id=? AND lower(hex(workspace_id)) IN (SELECT value FROM json_each(?))
           AND json_extract(payload,'$.wiki_enabled')=1
           AND json_type(payload,'$.history')='array'",
    )
    .bind(repo.id)
    .bind(sqlx::types::Json(
        ids.iter()
            .map(|id| id.simple().to_string())
            .collect::<Vec<_>>(),
    ))
    .fetch_all(pool)
    .await?;
    let mut candidates = std::collections::HashMap::new();
    for (id, status, history) in rows {
        let Some(receipt) = history
            .iter()
            .find(|entry| entry["input"]["action"] == "prepare_wiki")
        else {
            continue;
        };
        let code = receipt["candidate_commit"].as_str().filter(|sha| {
            matches!(status.as_str(), "blocked" | "cancelled" | "failed")
                && receipt["state"] == "recorded"
                && sha.len() == 40
                && sha.bytes().all(|c| c.is_ascii_hexdigit())
                && git::GitService::new()
                    .is_ancestor(&repo.path, sha, sha)
                    .unwrap_or(false)
        });
        candidates.insert(id, code.map(str::to_owned));
    }
    Ok(candidates)
}
