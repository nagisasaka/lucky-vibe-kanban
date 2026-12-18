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
    use db::models::integration::IntegrationValidationMode;
    use utils::repository_memory::DocumentationMode;
    let verification = match run.payload.validation_mode {
        IntegrationValidationMode::Auto => {
            include_str!("../../../../assets/instructions/auto-merge/verification-auto.md")
        }
        IntegrationValidationMode::Skip => {
            include_str!("../../../../assets/instructions/auto-merge/verification-skip.md")
        }
        IntegrationValidationMode::Full => {
            include_str!("../../../../assets/instructions/auto-merge/verification-full.md")
        }
    };
    let documentation = if let Some(skill) = wiki_skill {
        include_str!("../../../../assets/instructions/auto-merge/wiki.md")
            .replace("{openwiki_skill_path}", &skill.to_string_lossy())
    } else if run.payload.documentation_mode == DocumentationMode::General {
        include_str!("../../../../assets/instructions/auto-merge/general.md").to_owned()
    } else {
        include_str!("../../../../assets/instructions/auto-merge/disabled.md").to_owned()
    };
    let mut instructions = include_str!("../../../../assets/instructions/auto-merge/execution.md")
        .replace("{verification_instructions}", verification.trim_end())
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
        "validation_mode":run.payload.validation_mode,
        "validation_suggestions":run.payload.validation_suggestions
    });
    format!(
        "{instructions}\n{}\n{context}",
        include_str!("../../../../assets/instructions/auto-merge/context.md")
    )
}

/// A missing preparation permits ordinary branch selection only when the
/// conversation stopped before openwiki_begin. Check every writer attempt,
/// including earlier Runs in a resumed Session, using the existing native audit.
pub async fn verify_wiki_order(
    pool: &sqlx::SqlitePool,
    session: Option<uuid::Uuid>,
    preparation: Option<&serde_json::Value>,
) -> anyhow::Result<()> {
    use anyhow::{Context, ensure};
    use executors::runtime::{NATIVE_AUDIT_FRAME_BYTES, NativeAuditChannel, NativeAuditReader};

    let session = session.context("Missing Wiki worker session")?;
    let prepared_at: Option<chrono::DateTime<chrono::Utc>> = preparation
        .map(|entry| serde_json::from_value(entry["prepared_at"].clone()))
        .transpose()?;
    #[derive(sqlx::FromRow)]
    struct WriterAttempt {
        agent: uuid::Uuid,
        attempt: uuid::Uuid,
        status: executors::runtime::AgentRunStatus,
        registry_status: Option<String>,
        path: Option<String>,
    }
    let mut attempts: Vec<WriterAttempt> = sqlx::query_as(
        "SELECT r.id AS agent,a.id AS attempt,a.status,p.registry_status,s.manifest_relative_path AS path FROM agent_runs r
         JOIN agent_run_attempts a ON a.agent_run_id=r.id
         LEFT JOIN native_audit_streams s ON s.run_attempt_id=a.id
         LEFT JOIN agent_process_registry p ON p.run_attempt_id=a.id
         WHERE r.session_id=? AND (s.id IS NOT NULL OR p.registry_status IS NOT 'not_started')",
    )
    .bind(session)
    .fetch_all(pool)
    .await?;
    attempts.retain(|a| {
        !db::models::agent_runtime::is_released_reservation(
            a.status,
            a.registry_status.as_deref().unwrap_or_default(),
        )
    });
    ensure!(
        prepared_at.is_none() || !attempts.is_empty(),
        "Missing Wiki worker audit"
    );
    tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
        for WriterAttempt {
            agent,
            attempt,
            path,
            ..
        } in attempts
        {
            let path = utils::assets::asset_dir().join(path.context("Missing Wiki worker audit")?);
            let dir = path.parent().context("Invalid audit path")?;
            let manifest = NativeAuditReader::read_manifest(dir)?;
            ensure!(
                manifest.session_id == session
                    && manifest.agent_run_id == agent
                    && manifest.run_attempt_id == attempt,
                "Wiki worker audit identity mismatch"
            );
            let mut out_of_order = false;
            NativeAuditReader::visit_frames(
                dir,
                &manifest,
                NATIVE_AUDIT_FRAME_BYTES,
                || Ok(()),
                |frame, payload| {
                    if frame.channel == NativeAuditChannel::Stdout
                        && prepared_at.is_none_or(|at| frame.timestamp < at)
                    {
                        let value: serde_json::Value = serde_json::from_slice(payload)?;
                        let item = &value["params"]["item"];
                        out_of_order |= item["type"] == "mcpToolCall"
                            && item["server"] == "openwiki"
                            && item["tool"] == "openwiki_begin";
                    }
                    Ok(())
                },
            )?;
            ensure!(
                !out_of_order,
                "OpenWiki begin preceded preparation of the recorded code candidate"
            );
        }
        Ok(())
    })
    .await?
}

/// A missing map entry permits ordinary selection. A present entry without
/// a verified Code commit must never fall back to the writer's HEAD.
pub async fn wiki_code_candidates(
    pool: &sqlx::SqlitePool,
    repo: &db::models::repo::Repo,
    ids: &[uuid::Uuid],
) -> anyhow::Result<std::collections::HashMap<uuid::Uuid, Option<String>>> {
    #[derive(sqlx::FromRow)]
    struct Candidate {
        workspace_id: uuid::Uuid,
        session_id: Option<uuid::Uuid>,
        status: String,
        history: sqlx::types::Json<Vec<serde_json::Value>>,
    }
    let rows: Vec<Candidate> = sqlx::query_as(
        "SELECT workspace_id,session_id,status,coalesce(json_extract(payload,'$.history'),'[]') AS history FROM integration_runs
         WHERE repository_id=? AND lower(hex(workspace_id)) IN (SELECT value FROM json_each(?))
           AND json_extract(payload,'$.wiki_enabled')=1",
    )
    .bind(repo.id)
    .bind(sqlx::types::Json(ids.iter().map(|id| id.simple().to_string()).collect::<Vec<_>>()))
    .fetch_all(pool)
    .await?;
    let mut candidates = std::collections::HashMap::new();
    for row in rows {
        let receipt = row
            .history
            .iter()
            .find(|entry| entry["input"]["action"] == "prepare_wiki");
        if !matches!(row.status.as_str(), "blocked" | "cancelled" | "failed")
            || verify_wiki_order(pool, row.session_id, receipt)
                .await
                .is_err()
        {
            candidates.insert(row.workspace_id, None);
            continue;
        }
        if let Some(receipt) = receipt {
            let code = receipt["candidate_commit"].as_str().filter(|sha| {
                receipt["state"] == "recorded"
                    && sha.len() == 40
                    && sha.bytes().all(|c| c.is_ascii_hexdigit())
                    && git::GitService::new()
                        .is_ancestor(&repo.path, sha, sha)
                        .unwrap_or(false)
            });
            candidates.insert(row.workspace_id, code.map(str::to_owned));
        }
    }
    Ok(candidates)
}
