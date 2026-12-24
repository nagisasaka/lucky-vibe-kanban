//! Boundary to the unmodified, pinned OpenWiki CLI and supported host protocol.
//! No provider API client or dependency on OpenWiki's private on-disk state.
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::Context;
use tokio::process::Command;
use utils::repository_wiki::{
    DocumentationState, RepositoryWikiOperation, RepositoryWikiSyncScope,
};

pub mod completion;
pub mod management;
pub mod setup;
pub mod sync_input;
pub mod sync_scope;

pub const AUTHORING_GUIDELINES: &str =
    include_str!("../../../../assets/instructions/openwiki/authoring-guidelines.md");
pub const OPENWIKI_VERSION: &str = include_str!("../../../../assets/openwiki-version");

#[derive(Debug, thiserror::Error)]
pub enum OpenWikiError {
    #[error(
        "OpenWiki {expected} is required, but found {actual}. Install the pinned LVK Docker image or matching OpenWiki package."
    )]
    Version { expected: String, actual: String },
    #[error("OpenWiki CLI version check failed: {0}")]
    VersionProbe(String),
    #[error("OpenWiki command timed out after 30 seconds")]
    Timeout,
}

#[derive(Debug, Clone)]
pub struct OpenWikiAdapter {
    executable: PathBuf,
}

impl Default for OpenWikiAdapter {
    fn default() -> Self {
        Self {
            executable: "openwiki".into(),
        }
    }
}

impl OpenWikiAdapter {
    /// npm links the pinned CLI to dist/cli/cli.js inside the package.
    pub fn packaged_skill_path() -> anyhow::Result<PathBuf> {
        let executable = utils::shell::resolve_executable_path_blocking("openwiki")
            .context("OpenWiki CLI is missing")?
            .canonicalize()?;
        let package = executable
            .ancestors()
            .nth(3)
            .context("Invalid OpenWiki CLI path")?;
        let skill = package.join("integrations/openwiki/SKILL.md");
        anyhow::ensure!(
            skill.is_file(),
            "The pinned OpenWiki package is missing its SKILL.md"
        );
        Ok(skill)
    }

    pub async fn verify_version(&self, root: &Path) -> Result<(), OpenWikiError> {
        // Help renders an interactive TUI in 0.9.0, even without a TTY.
        // Probe the public MCP identity without beginning a generation run.
        let output = tokio::time::timeout(
            Duration::from_secs(30),
            Command::new("node")
                .args([
                    "--input-type=module",
                    "--eval",
                    include_str!("../../../../assets/openwiki-probe.mjs"),
                    "--",
                    "lvk-openwiki-probe",
                ])
                .arg(&self.executable)
                .arg(OPENWIKI_VERSION.trim())
                .current_dir(root)
                .env("OPENWIKI_TELEMETRY_DISABLED", "1")
                .kill_on_drop(true)
                .output(),
        )
        .await
        .map_err(|_| OpenWikiError::Timeout)?
        .map_err(|error| OpenWikiError::VersionProbe(error.to_string()))?;
        if !output.status.success() {
            return Err(OpenWikiError::VersionProbe(
                "Public MCP identity/version probe failed; Wiki generation has not started".into(),
            ));
        }
        Self::validate_version(String::from_utf8_lossy(&output.stdout).trim())
    }

    fn validate_version(actual: &str) -> Result<(), OpenWikiError> {
        let expected = OPENWIKI_VERSION.trim();
        if actual.trim() != expected {
            return Err(OpenWikiError::Version {
                expected: expected.into(),
                actual: actual.into(),
            });
        }
        Ok(())
    }

    pub fn maintenance_request(operation: RepositoryWikiOperation) -> &'static str {
        match operation {
            RepositoryWikiOperation::Initialize => {
                include_str!("../../../../assets/instructions/openwiki/initialize-request.txt")
            }
            RepositoryWikiOperation::Sync => {
                include_str!("../../../../assets/instructions/openwiki/sync-request.txt")
            }
            RepositoryWikiOperation::Rebuild => {
                include_str!("../../../../assets/instructions/openwiki/rebuild-request.txt")
            }
        }
        .trim()
    }

    pub fn maintenance_instructions(
        root: &Path,
        repository_id: uuid::Uuid,
        state: &DocumentationState,
    ) -> anyhow::Result<String> {
        let paths = sync_input::validated_paths(repository_id, state)?;
        Self::compose_maintenance(root, &Self::packaged_skill_path()?, state, &paths)
    }

    fn compose_maintenance(
        root: &Path,
        skill: &Path,
        state: &DocumentationState,
        paths: &[PathBuf],
    ) -> anyhow::Result<String> {
        let source = state
            .active_source_commit
            .as_deref()
            .context("Missing Wiki source")?;
        let branch = state
            .target_branch
            .as_deref()
            .context("Missing Wiki target")?;
        let mut context = serde_json::json!({
            "repository_path": root,
            "target_branch": branch,
            "source_commit": source,
            "output_language": state.output_language,
            "operation": state.active_operation,
        });
        // Only point to archives present in the pinned source, never a mutable
        // Issue lookup or an untracked directory in the maintenance checkout.
        let archive = "docs/changes";
        if git::GitService::new()
            .snapshot(root, source)?
            .optional_entry(archive)?
            .is_some_and(|entry| entry.mode == 0o040000)
        {
            context["issue_archive_path"] = archive.into();
        }
        let operation = match state.active_operation {
            RepositoryWikiOperation::Initialize => {
                include_str!("../../../../assets/instructions/openwiki/initialize.md").to_owned()
            }
            RepositoryWikiOperation::Rebuild => {
                include_str!("../../../../assets/instructions/openwiki/rebuild.md")
                    .replace("{source_commit}", source)
            }
            RepositoryWikiOperation::Sync => {
                context["scope"] = match &state.active_sync_scope {
                    RepositoryWikiSyncScope::SinceCommit { base_commit } => {
                        serde_json::json!({"base_commit": base_commit})
                    }
                    _ => serde_json::json!({}),
                };
                context["change_manifest_paths"] = serde_json::to_value(paths)?;
                include_str!("../../../../assets/instructions/openwiki/sync.md").to_owned()
            }
        };
        let preamble = include_str!("../../../../assets/instructions/openwiki/maintenance.md")
            .replace("{openwiki_skill_path}", &skill.to_string_lossy());
        Ok(format!(
            "{preamble}\n{operation}\n{AUTHORING_GUIDELINES}\n{}",
            serde_json::to_string_pretty(&context)?
        ))
    }
}

fn validate_page_manifest(snapshot: &git::snapshot::SnapshotReader) -> anyhow::Result<()> {
    if let Some(entry) = snapshot.optional_entry("openwiki/.page-manifest.json")? {
        let bytes = snapshot
            .read_blob(&entry, 8 * 1024 * 1024)?
            .context("OpenWiki page manifest exceeds size limit")?;
        let manifest: serde_json::Value = serde_json::from_slice(&bytes)?;
        anyhow::ensure!(
            manifest["schemaVersion"] == 1,
            "Unsupported OpenWiki page manifest"
        );
        let pages = manifest["pages"]
            .as_object()
            .context("Invalid OpenWiki page manifest")?;
        for path in pages.keys() {
            let path = path.strip_prefix('/').unwrap_or(path);
            anyhow::ensure!(
                path.starts_with("openwiki/")
                    && path.ends_with(".md")
                    && !management::configuration_path(path)
                    && !path.contains(['\\', ':', '\0'])
                    && !path.split('/').any(|part| matches!(part, "" | "." | "..")),
                "Invalid OpenWiki page manifest path: {path}"
            );
        }
    }
    Ok(())
}

fn git_text(root: &Path, args: &[&str]) -> anyhow::Result<String> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()?;
    if !output.status.success() {
        anyhow::bail!("Cannot verify Wiki publication Git identity");
    }
    Ok(String::from_utf8(output.stdout)?.trim().into())
}

/// Check the integrated tree, not files in an arbitrary (possibly dirty) checkout.
pub fn has_canonical_wiki(root: &Path, commit: &str) -> anyhow::Result<bool> {
    // Preserve incomplete/imported Wikis, but configuration alone is not a Wiki.
    // NUL separation also preserves non-ASCII and newline-bearing Git paths.
    Ok(git_text(
        root,
        &[
            "ls-tree",
            "-r",
            "-z",
            "--name-only",
            commit,
            "--",
            "openwiki",
        ],
    )?
    .split('\0')
    .any(|path| path.starts_with("openwiki/") && path != management::INSTRUCTIONS))
}

pub struct WikiPublicationRequest<'a> {
    pub repository_root: &'a Path,
    pub maintenance_root: &'a Path,
    pub maintenance_branch: &'a str,
    pub target_branch: &'a str,
    pub source_commit: &'a str,
    pub run_id: uuid::Uuid,
    /// Initialize and Rebuild require this entry point in the published tree.
    pub require_quickstart: bool,
}

#[derive(Debug, thiserror::Error)]
#[error("Git publication guard is still busy")]
pub struct PublicationBusy;

async fn publication_guard(
    git: &git::GitService,
    root: &Path,
) -> anyhow::Result<git::publication::GitPublicationGuard> {
    let mut remaining = 19;
    loop {
        match git.try_publication_guard(root) {
            Ok(guard) => return Ok(guard),
            Err(git::GitServiceError::IoError(error))
                if error.kind() == std::io::ErrorKind::WouldBlock =>
            {
                if remaining == 0 {
                    return Err(PublicationBusy.into());
                }
                remaining -= 1;
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
            Err(error) => return Err(error.into()),
        }
    }
}

/// Caller has verified successful root-host OpenWiki finalisation. A durable
/// publication intent precedes the source-branch mutation. An existing
/// checkpoint is only inspected, so an interrupted result cannot republish.
pub async fn publish_validated_wiki(
    git: &git::GitService,
    pool: &sqlx::SqlitePool,
    repo: uuid::Uuid,
    request: &WikiPublicationRequest<'_>,
) -> anyhow::Result<(Option<String>, bool)> {
    publish_repository_files(git, pool, repo, request, None).await
}

/// Administrative writes use a host-frozen allowlist; model output never
/// selects this mode. Checkpoint and source-drift recovery are shared.
pub async fn publish_repository_files(
    git: &git::GitService,
    pool: &sqlx::SqlitePool,
    repo: uuid::Uuid,
    request: &WikiPublicationRequest<'_>,
    allowed_paths: Option<&[String]>,
) -> anyhow::Result<(Option<String>, bool)> {
    let source = request.source_commit;
    let target = request.target_branch;
    let marker = format!("LVK-Wiki-Publication: {}", request.run_id);
    let subject = match allowed_paths {
        Some(paths)
            if paths
                .iter()
                .all(|path| management::configuration_path(path)) =>
        {
            "chore(openwiki): save repository configuration"
        }
        Some(_) => "docs(openwiki): delete generated Wiki",
        None => "docs(openwiki): reconcile repository documentation",
    };
    let message = format!("{subject}\n\nSource: {source}\n{marker}");
    let guard = publication_guard(git, request.repository_root).await?;
    if let Some(publication) =
        db::models::repository_wiki::publication(pool, repo, request.run_id).await?
    {
        return inspect_recorded_wiki_publication(
            git,
            &guard,
            request.repository_root,
            target,
            source,
            &publication,
        )?
        .context("Wiki publication was not applied; start a new explicit operation");
    }
    let publication = {
        if git.get_branch_oid(request.repository_root, target)? != source {
            anyhow::bail!(
                "Integrated source advanced during Wiki reconciliation; retry against the new integrated state"
            );
        }
        let head = git.get_head_info(request.maintenance_root)?;
        anyhow::ensure!(
            head.branch == request.maintenance_branch && request.maintenance_branch != target,
            "Invalid maintenance branch"
        );
        if allowed_paths.is_some() && head.oid != source {
            anyhow::bail!(
                "Maintenance Git history changed without a publication checkpoint; inspect and retry"
            );
        }
        let maintenance_commit = if let Some(allowed) = allowed_paths {
            let paths = git.get_diff_file_paths(request.maintenance_root, &source.parse()?)?;
            for path in &paths {
                utils::path::reject_symlinks(&request.maintenance_root.join(path))?;
                anyhow::ensure!(
                    allowed.contains(path),
                    "Unexpected repository maintenance change: {path}"
                );
            }
            let paths = paths.into_iter().collect::<Vec<_>>();
            if paths.is_empty() {
                None
            } else {
                git.commit_paths(request.maintenance_root, &message, &paths)?;
                Some(git.get_head_info(request.maintenance_root)?.oid)
            }
        } else {
            let candidate =
                git.project_wiki_commit(request.maintenance_root, source, None, &message)?;
            let snapshot = git.snapshot(request.maintenance_root, &candidate)?;
            validate_page_manifest(&snapshot)?;
            for path in ["openwiki/index.md"].into_iter().chain(
                request
                    .require_quickstart
                    .then_some("openwiki/quickstart.md"),
            ) {
                let entry = snapshot
                    .entry(path)
                    .with_context(|| format!("Published Wiki requires {path}"))?;
                anyhow::ensure!(
                    matches!(entry.mode, 0o100644 | 0o100755),
                    "Published Wiki requires a regular {path}"
                );
            }
            (candidate != source).then_some(candidate)
        };
        utils::repository_wiki::WikiPublication {
            run_id: request.run_id,
            source_commit: source.into(),
            target_branch: target.into(),
            no_op: maintenance_commit.is_none(),
            quality_warnings: Vec::new(),
            maintenance_commit,
        }
    };
    let Some(candidate) = publication.maintenance_commit.clone() else {
        db::models::repository_wiki::save_publication(pool, repo, &publication).await?;
        return Ok((Some(source.into()), true));
    };
    let checkout = git.find_checkout_path_for_branch(request.repository_root, target)?;
    let git = git.clone();
    let pool = pool.clone();
    let runtime = tokio::runtime::Handle::current();
    tokio::task::spawn_blocking(move || {
        let target_ref = format!("refs/heads/{}", publication.target_branch);
        git.promote_exact_guarded(
            &guard,
            &target_ref,
            &publication.source_commit,
            &candidate,
            checkout.as_slice(),
            &publication.run_id.to_string(),
            || {
                Ok(
                    runtime.block_on(db::models::repository_wiki::save_publication(
                        &pool,
                        repo,
                        &publication,
                    ))?,
                )
            },
        )?;
        Ok((Some(candidate), false))
    })
    .await?
}

/// Resolve a recorded Wiki publication without creating a commit or updating a ref.
/// Absence at the unchanged source permits a fresh explicit operation.
pub async fn inspect_wiki_publication(
    git: &git::GitService,
    pool: &sqlx::SqlitePool,
    repo: uuid::Uuid,
    root: &Path,
    target: &str,
    source: &str,
    id: uuid::Uuid,
) -> anyhow::Result<Option<(Option<String>, bool)>> {
    // A detached publisher holds this guard even before its checkpoint is visible.
    let guard = publication_guard(git, root).await?;
    let Some(publication) = db::models::repository_wiki::publication(pool, repo, id).await? else {
        return Ok(None);
    };
    inspect_recorded_wiki_publication(git, &guard, root, target, source, &publication)
}

fn inspect_recorded_wiki_publication(
    git: &git::GitService,
    guard: &git::publication::GitPublicationGuard,
    root: &Path,
    target: &str,
    source: &str,
    publication: &utils::repository_wiki::WikiPublication,
) -> anyhow::Result<Option<(Option<String>, bool)>> {
    anyhow::ensure!(
        publication.source_commit == source && publication.target_branch == target,
        "Wiki publication checkpoint identity mismatch"
    );
    let Some(maintenance) = &publication.maintenance_commit else {
        anyhow::ensure!(publication.no_op, "Missing Wiki publication candidate");
        return Ok(Some((Some(source.into()), true)));
    };
    // The exact candidate remains proof even after subsequent target commits.
    // When the target is still at the base, distinguish an untouched checkout
    // from an interrupted checkout/ref transaction using the common Git fence.
    let target_head = git.get_branch_oid(root, target)?;
    let applied = git.is_ancestor(root, maintenance, &target_head)?;
    let checkout = git.find_checkout_path_for_branch(root, target)?;
    match git.inspect_exact_publication_guarded(
        guard,
        &format!("refs/heads/{target}"),
        source,
        maintenance,
        applied,
        checkout.as_slice(),
    )? {
        git::publication::ExactPublicationState::Applied => {
            Ok(Some((Some(maintenance.clone()), false)))
        }
        git::publication::ExactPublicationState::NotApplied => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn standalone_maintenance_separates_request_guidelines_and_pinned_inputs() {
        use RepositoryWikiOperation::{Initialize, Rebuild, Sync};
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("repo");
        let (_, source, writer) = publication_fixture(&root).await;
        let skill = Path::new("/installed package/integrations/openwiki/SKILL.md");
        let archive = writer.join("docs/changes");
        std::fs::create_dir_all(&archive).unwrap();
        std::fs::write(archive.join("example.md"), "historical intent").unwrap();
        for (operation, request, mode) in [
            (Initialize, "Initialize OpenWiki.", "mode=init"),
            (Rebuild, "Rebuild OpenWiki.", "mode=update"),
            (Sync, "Update OpenWiki.", "mode=update"),
        ] {
            let state = DocumentationState {
                active_source_commit: Some(source.clone()),
                target_branch: Some("main".into()),
                output_language: "ja".into(),
                active_operation: operation,
                active_sync_scope: RepositoryWikiSyncScope::SinceCommit {
                    base_commit: "a".repeat(40),
                },
                ..Default::default()
            };
            let paths = [temp.path().join("frozen input.json")];
            let instructions =
                OpenWikiAdapter::compose_maintenance(&writer, skill, &state, &paths).unwrap();
            assert_eq!(OpenWikiAdapter::maintenance_request(operation), request);
            let (execution, json) = instructions.split_once(AUTHORING_GUIDELINES).unwrap();
            assert_eq!(AUTHORING_GUIDELINES.matches("\n## ").count(), 6);
            assert!(AUTHORING_GUIDELINES.starts_with("# OpenWiki Authoring Guidelines\n"));
            assert!(execution.starts_with("# OpenWiki Maintenance Instructions\n"));
            assert!(execution.contains(skill.to_str().unwrap()));
            assert!(execution.contains("openwiki/INSTRUCTIONS.md"));
            assert!(execution.contains(mode));
            assert_eq!(execution.contains("force=true"), operation != Initialize);
            assert_eq!(execution.contains(&source), operation == Rebuild);
            let context: serde_json::Value = serde_json::from_str(json).unwrap();
            assert_eq!(context["operation"], serde_json::json!(operation));
            assert_eq!(context["repository_path"], serde_json::json!(writer));
            assert_eq!(context["source_commit"], source);
            assert_eq!(context["target_branch"], "main");
            assert_eq!(context["output_language"], "ja");
            assert!(context.get("issue_archive_path").is_none());
            if operation == Sync {
                assert_eq!(context["scope"]["base_commit"], "a".repeat(40));
                assert_eq!(context["change_manifest_paths"], serde_json::json!(paths));
            } else {
                assert!(context.get("scope").is_none());
                assert!(context.get("change_manifest_paths").is_none());
            }
        }
        command(&writer, &["add", "docs/changes"]);
        command(&writer, &["commit", "-m", "archive"]);
        let state = DocumentationState {
            active_source_commit: Some(command(&writer, &["rev-parse", "HEAD"])),
            target_branch: Some("main".into()),
            ..Default::default()
        };
        let prompt = OpenWikiAdapter::compose_maintenance(&writer, skill, &state, &[]).unwrap();
        let context: serde_json::Value =
            serde_json::from_str(prompt.split_once(AUTHORING_GUIDELINES).unwrap().1).unwrap();
        assert_eq!(context["issue_archive_path"], "docs/changes");
        assert_eq!(context["change_manifest_paths"], serde_json::json!([]));
        assert_eq!(context["scope"], serde_json::json!({}));
        assert!(!prompt.contains("historical intent"));
    }

    fn command(root: &Path, args: &[&str]) -> String {
        git_text(root, args).unwrap()
    }

    async fn publication_fixture(root: &Path) -> (sqlx::SqlitePool, String, PathBuf) {
        std::fs::create_dir_all(root.join("openwiki")).unwrap();
        command(root, &["init", "-b", "main"]);
        command(root, &["config", "commit.gpgSign", "false"]);
        command(root, &["config", "user.email", "fixture@example.invalid"]);
        command(root, &["config", "user.name", "LVK fixture"]);
        std::fs::write(root.join("source.txt"), "integrated source").unwrap();
        std::fs::write(root.join("openwiki/index.md"), "initial wiki").unwrap();
        std::fs::write(
            root.join("openwiki/INSTRUCTIONS.md"),
            "user-authored instructions\n",
        )
        .unwrap();
        std::fs::write(root.join("AGENTS.md"), "user-authored agent rules\n").unwrap();
        command(root, &["add", "."]);
        command(root, &["commit", "-m", "source"]);
        let source = command(root, &["rev-parse", "HEAD"]);
        let maintenance = root.parent().unwrap().join("maintenance");
        command(
            root,
            &[
                "worktree",
                "add",
                "-b",
                "wiki",
                maintenance.to_str().unwrap(),
            ],
        );
        let pool = sqlx::SqlitePool::connect("sqlite::memory:").await.unwrap();
        sqlx::raw_sql(include_str!(
            "../../../db/migrations/20261106140000_repository_operational_state.sql"
        ))
        .execute(&pool)
        .await
        .unwrap();
        (pool, source, maintenance)
    }

    #[tokio::test]
    async fn settings_publication_changes_only_saved_file_and_rejects_unexpected_paths() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("repo");
        let (pool, source, maintenance) = publication_fixture(&root).await;
        let git = git::GitService::new();
        let request = WikiPublicationRequest {
            repository_root: &root,
            maintenance_root: &maintenance,
            maintenance_branch: "wiki",
            target_branch: "main",
            source_commit: &source,
            run_id: uuid::Uuid::new_v4(),
            require_quickstart: false,
        };
        let allowed = vec![management::IGNORE.to_owned()];
        std::fs::write(maintenance.join(management::IGNORE), "new ignore rule").unwrap();
        std::fs::write(maintenance.join("source.txt"), "unexpected").unwrap();
        assert!(
            publish_repository_files(&git, &pool, uuid::Uuid::nil(), &request, Some(&allowed))
                .await
                .is_err()
        );
        assert_eq!(command(&root, &["rev-parse", "HEAD"]), source);
        std::fs::write(maintenance.join("source.txt"), "integrated source").unwrap();
        publish_repository_files(&git, &pool, uuid::Uuid::nil(), &request, Some(&allowed))
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(root.join(management::IGNORE)).unwrap(),
            "new ignore rule"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("openwiki/index.md")).unwrap(),
            "initial wiki"
        );
        assert!(management::DEFAULT_IGNORE.is_empty());
    }

    #[tokio::test]
    async fn maintenance_region_preserves_configuration_until_publication() {
        for delete in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().join("repo");
            let (pool, _, maintenance) = publication_fixture(&root).await;
            std::fs::write(root.join(".openwikiignore"), "# saved policy\n").unwrap();
            std::fs::create_dir(root.join("openwiki/integrations")).unwrap();
            std::fs::write(
                root.join("openwiki/integrations/index.md"),
                "# Markerless structural index\n",
            )
            .unwrap();
            std::fs::create_dir(root.join("openwiki/retired")).unwrap();
            std::fs::write(
                root.join("openwiki/retired/page.md"),
                "---\ngenerated: { by: codex }\n---\nold layout",
            )
            .unwrap();
            std::fs::write(
                root.join("openwiki/old.md"),
                "---\ngenerated: { by: codex }\n---\nold operational knowledge",
            )
            .unwrap();
            std::fs::write(
                root.join("AGENTS.md"),
                "prefix  \n<!-- OPENWIKI:START -->old<!-- OPENWIKI:END -->\nsuffix  \n",
            )
            .unwrap();
            command(&root, &["add", "."]);
            command(&root, &["commit", "-m", "fixture knowledge"]);
            let source = command(&root, &["rev-parse", "HEAD"]);
            command(&maintenance, &["reset", "--hard", &source]);
            let paths = management::remove_generated(&maintenance, &source).unwrap();
            assert!(!maintenance.join("openwiki/retired").exists());
            assert!(root.join("openwiki/retired/page.md").exists());
            assert!(paths.contains(&"openwiki/old.md".to_owned()));
            assert!(paths.contains(&"openwiki/integrations/index.md".to_owned()));
            let git = git::GitService::new();
            if !delete {
                std::fs::write(maintenance.join("openwiki/index.md"), "new structure").unwrap();
                std::fs::write(maintenance.join("openwiki/new.md"), "verified synthesis").unwrap();
            }
            // Failed generation/cancel has no publication and cannot change main.
            assert!(root.join("openwiki/old.md").exists());
            assert_eq!(command(&root, &["rev-parse", "HEAD"]), source);
            assert!(
                command(
                    &maintenance,
                    &["show", &format!("{source}:openwiki/old.md")]
                )
                .contains("old operational knowledge")
            );
            let request = WikiPublicationRequest {
                repository_root: &root,
                maintenance_root: &maintenance,
                maintenance_branch: "wiki",
                target_branch: "main",
                source_commit: &source,
                run_id: uuid::Uuid::new_v4(),
                require_quickstart: false,
            };
            if !delete {
                std::fs::create_dir(maintenance.join("openwiki/integrations")).unwrap();
                std::fs::write(
                    maintenance.join("openwiki/integrations/index.md"),
                    "# Regenerated structural index\n",
                )
                .unwrap();
                // Manifest inclusion does not confer ownership; the region already does.
                std::fs::write(
                    maintenance.join("openwiki/.page-manifest.json"),
                    r#"{"schemaVersion":1,"pages":{"/openwiki/integrations/index.md":{}}}"#,
                )
                .unwrap();
            }
            let first = publish_repository_files(
                &git,
                &pool,
                uuid::Uuid::nil(),
                &request,
                if delete { Some(&paths) } else { None },
            )
            .await
            .unwrap();
            let replay = publish_repository_files(
                &git,
                &pool,
                uuid::Uuid::nil(),
                &request,
                if delete { Some(&paths) } else { None },
            )
            .await
            .unwrap();
            assert_eq!(first, replay);
            assert!(!root.join("openwiki/old.md").exists());
            if delete {
                assert!(!root.join("openwiki/integrations/index.md").exists());
            } else {
                assert_eq!(
                    std::fs::read_to_string(root.join("openwiki/integrations/index.md")).unwrap(),
                    "# Regenerated structural index\n"
                );
            }
            assert_eq!(
                std::fs::read_to_string(root.join(".openwikiignore")).unwrap(),
                "# saved policy\n"
            );
            assert_eq!(
                std::fs::read_to_string(root.join(management::INSTRUCTIONS)).unwrap(),
                "user-authored instructions\n"
            );
            if delete {
                assert!(
                    management::generated_paths(&root, first.0.as_ref().unwrap())
                        .unwrap()
                        .is_empty()
                );
                assert_eq!(
                    std::fs::read_to_string(root.join("AGENTS.md")).unwrap(),
                    "prefix  \n<!-- OPENWIKI:START -->old<!-- OPENWIKI:END -->\nsuffix  \n"
                );
            } else {
                assert!(root.join("openwiki/new.md").exists());
            }
            assert!(
                command(&root, &["show", &format!("{source}:openwiki/old.md")])
                    .contains("old operational knowledge")
            );
        }
    }
    #[tokio::test]
    async fn publication_recovers_after_git_commit_before_receipts_and_is_idempotent() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("repo");
        let (pool, source, maintenance) = publication_fixture(&root).await;
        std::fs::write(
            maintenance.join("openwiki/index.md"),
            "validated integrated knowledge",
        )
        .unwrap();
        // Public init also emits this file; it must never enter the source branch.
        std::fs::create_dir_all(maintenance.join(".github/workflows")).unwrap();
        std::fs::write(
            maintenance.join(".github/workflows/openwiki-update.yml"),
            "provider API workflow",
        )
        .unwrap();
        std::fs::write(maintenance.join("AGENTS.md"), "temporary setup").unwrap();
        std::fs::write(maintenance.join("unknown-setup"), "private").unwrap();
        command(&maintenance, &["add", "."]);
        command(
            &maintenance,
            &["commit", "-m", "private maintenance commit"],
        );
        let writer = command(&maintenance, &["rev-parse", "HEAD"]);
        std::fs::write(maintenance.join("openwiki/index.md"), "final Wiki").unwrap();
        let request = WikiPublicationRequest {
            repository_root: &root,
            maintenance_root: &maintenance,
            maintenance_branch: "wiki",
            target_branch: "main",
            source_commit: &source,
            run_id: uuid::Uuid::new_v4(),
            require_quickstart: false,
        };
        let git = git::GitService::new();
        let first = publish_validated_wiki(&git, &pool, uuid::Uuid::nil(), &request)
            .await
            .unwrap();
        assert_eq!(
            command(&root, &["show", "-s", "--format=%P", "HEAD"]),
            source
        );
        assert_eq!(command(&maintenance, &["rev-parse", "HEAD"]), writer);
        assert_eq!(
            std::fs::read_to_string(root.join("openwiki/index.md")).unwrap(),
            "final Wiki"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("AGENTS.md")).unwrap(),
            "user-authored agent rules\n"
        );
        assert!(!root.join("unknown-setup").exists());
        assert!(!first.1);
        assert!(has_canonical_wiki(&root, first.0.as_ref().unwrap()).unwrap());
        assert!(!root.join(".github/workflows/openwiki-update.yml").exists());
        // Simulate server loss before acknowledgements, then a later source merge.
        std::fs::write(root.join("later.txt"), "next integrated change").unwrap();
        command(&root, &["add", "later.txt"]);
        command(&root, &["commit", "-m", "later source"]);
        let later = command(&root, &["rev-parse", "HEAD"]);
        assert_eq!(
            publish_validated_wiki(&git, &pool, uuid::Uuid::nil(), &request)
                .await
                .unwrap(),
            first
        );
        assert_eq!(command(&root, &["rev-parse", "HEAD"]), later);
        assert_eq!(
            std::fs::read_to_string(root.join("source.txt")).unwrap(),
            "integrated source"
        );
    }

    #[tokio::test]
    async fn unfinished_wiki_publication_is_inspected_without_moving_refs() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("repo");
        let (pool, source, maintenance) = publication_fixture(&root).await;
        std::fs::write(maintenance.join("openwiki/index.md"), "retained candidate").unwrap();
        let id = uuid::Uuid::new_v4();
        let git = git::GitService::new();
        let request = WikiPublicationRequest {
            repository_root: &root,
            maintenance_root: &maintenance,
            maintenance_branch: "wiki",
            target_branch: "main",
            source_commit: &source,
            run_id: id,
            require_quickstart: false,
        };
        // Simulate a crash after the admitted checkpoint, before the Git write.
        let candidate = git
            .project_wiki_commit(&maintenance, &source, None, "wiki")
            .unwrap();
        db::models::repository_wiki::save_publication(
            &pool,
            uuid::Uuid::nil(),
            &utils::repository_wiki::WikiPublication {
                run_id: id,
                source_commit: source.clone(),
                target_branch: "main".into(),
                no_op: false,
                quality_warnings: Vec::new(),
                maintenance_commit: Some(candidate.clone()),
            },
        )
        .await
        .unwrap();
        std::fs::write(root.join("source.txt"), "later user edit").unwrap();
        command(&root, &["add", "source.txt"]);
        assert!(
            inspect_wiki_publication(&git, &pool, uuid::Uuid::nil(), &root, "main", &source, id)
                .await
                .is_err()
        );
        command(&root, &["restore", "--staged", "--worktree", "source.txt"]);
        assert!(
            inspect_wiki_publication(&git, &pool, uuid::Uuid::nil(), &root, "main", &source, id)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            publish_validated_wiki(&git, &pool, uuid::Uuid::nil(), &request)
                .await
                .unwrap_err()
                .to_string()
                .contains("start a new explicit operation")
        );
        assert_eq!(command(&root, &["rev-parse", "HEAD"]), source);
        assert_eq!(command(&maintenance, &["rev-parse", "HEAD"]), source);
        assert_eq!(
            command(&root, &["rev-parse", &format!("{candidate}^")]),
            source
        );
    }

    #[tokio::test]
    async fn existing_wiki_detection_distinguishes_configuration_only_and_ignores_dirty_files() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("repo");
        let (_, source, _) = publication_fixture(&root).await;
        assert!(has_canonical_wiki(&root, &source).unwrap());
        command(&root, &["rm", "openwiki/index.md"]);
        command(&root, &["commit", "-m", "partial imported wiki"]);
        let partial = command(&root, &["rev-parse", "HEAD"]);
        assert!(!has_canonical_wiki(&root, &partial).unwrap());
        std::fs::write(root.join("openwiki/日本語-guide.md"), "imported knowledge").unwrap();
        command(&root, &["add", "openwiki"]);
        command(&root, &["commit", "-m", "non-ASCII imported Wiki"]);
        let imported = command(&root, &["rev-parse", "HEAD"]);
        assert!(has_canonical_wiki(&root, &imported).unwrap());
        command(&root, &["rm", "-r", "openwiki"]);
        command(&root, &["commit", "-m", "no wiki"]);
        let absent = command(&root, &["rev-parse", "HEAD"]);
        std::fs::create_dir_all(root.join("openwiki")).unwrap();
        std::fs::write(root.join("openwiki/index.md"), "uncommitted").unwrap();
        assert!(!has_canonical_wiki(&root, &absent).unwrap());
        assert!(has_canonical_wiki(&root, &source).unwrap());
    }

    #[tokio::test]
    async fn noop_is_durable_and_source_drift_blocks_new_publication() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("repo");
        let (pool, source, maintenance) = publication_fixture(&root).await;
        let mut request = WikiPublicationRequest {
            repository_root: &root,
            maintenance_root: &maintenance,
            maintenance_branch: "wiki",
            target_branch: "main",
            source_commit: &source,
            run_id: uuid::Uuid::new_v4(),
            require_quickstart: false,
        };
        let git = git::GitService::new();
        assert_eq!(
            publish_validated_wiki(&git, &pool, uuid::Uuid::nil(), &request)
                .await
                .unwrap(),
            (Some(source.clone()), true)
        );
        std::fs::write(root.join("source.txt"), "advanced source").unwrap();
        command(&root, &["commit", "-am", "advance"]);
        assert!(
            publish_validated_wiki(&git, &pool, uuid::Uuid::nil(), &request)
                .await
                .unwrap()
                .1
        );
        request.run_id = uuid::Uuid::new_v4();
        std::fs::write(maintenance.join("openwiki/index.md"), "obsolete draft").unwrap();
        assert!(
            publish_validated_wiki(&git, &pool, uuid::Uuid::nil(), &request)
                .await
                .is_err()
        );
        assert!(
            db::models::repository_wiki::publication(&pool, uuid::Uuid::nil(), request.run_id)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            std::fs::read_to_string(root.join("openwiki/index.md")).unwrap(),
            "initial wiki"
        );
    }

    #[tokio::test]
    async fn dirty_target_is_rejected_before_publication_intent() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("repo");
        let (pool, source, maintenance) = publication_fixture(&root).await;
        let git = git::GitService::new();
        let request = WikiPublicationRequest {
            repository_root: &root,
            maintenance_root: &maintenance,
            maintenance_branch: "wiki",
            target_branch: "main",
            source_commit: &source,
            run_id: uuid::Uuid::new_v4(),
            require_quickstart: false,
        };
        std::fs::write(maintenance.join("openwiki/index.md"), "updated").unwrap();
        std::fs::write(root.join("untracked"), "user data").unwrap();
        let error = publish_validated_wiki(&git, &pool, uuid::Uuid::nil(), &request)
            .await
            .unwrap_err();
        assert!(matches!(
            error.downcast_ref::<git::GitServiceError>(),
            Some(git::GitServiceError::WorktreeDirty(..))
        ));
        assert!(
            db::models::repository_wiki::publication(&pool, uuid::Uuid::nil(), request.run_id)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(command(&root, &["rev-parse", "HEAD"]), source);
        assert_eq!(std::fs::read(root.join("untracked")).unwrap(), b"user data");
        assert_eq!(
            std::fs::read(root.join("openwiki/index.md")).unwrap(),
            b"initial wiki"
        );
    }

    #[tokio::test]
    async fn publication_keeps_configuration_and_manifest_boundary_checks() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("repo");
        let (pool, source, maintenance) = publication_fixture(&root).await;
        let git = git::GitService::new();
        let request = WikiPublicationRequest {
            repository_root: &root,
            maintenance_root: &maintenance,
            maintenance_branch: "wiki",
            target_branch: "main",
            source_commit: &source,
            run_id: uuid::Uuid::new_v4(),
            require_quickstart: false,
        };
        let manifest = maintenance.join("openwiki/.page-manifest.json");
        for value in [
            serde_json::json!({"schemaVersion": 2, "pages": {}}),
            serde_json::json!({"schemaVersion": 1, "pages": []}),
            serde_json::json!({"schemaVersion": 1, "pages": {"openwiki/../source.md": {}}}),
            serde_json::json!({"schemaVersion": 1, "pages": {"openwiki/INSTRUCTIONS.md": {}}}),
        ] {
            std::fs::write(&manifest, value.to_string()).unwrap();
            assert!(
                publish_validated_wiki(&git, &pool, uuid::Uuid::nil(), &request)
                    .await
                    .is_err()
            );
        }
        std::fs::remove_file(manifest).unwrap();
        #[cfg(unix)]
        {
            let link = maintenance.join("openwiki/escape.md");
            std::os::unix::fs::symlink(root.join("source.txt"), &link).unwrap();
            assert!(
                publish_validated_wiki(&git, &pool, uuid::Uuid::nil(), &request)
                    .await
                    .is_err()
            );
            std::fs::write(maintenance.join(".gitignore"), "openwiki/escape.md\n").unwrap();
            assert_eq!(
                publish_validated_wiki(&git, &pool, uuid::Uuid::nil(), &request)
                    .await
                    .unwrap(),
                (Some(source.clone()), true)
            );
            command(&maintenance, &["add", "-f", "openwiki/escape.md"]);
            command(&maintenance, &["commit", "-m", "unsafe fixture"]);
            let unsafe_source = command(&maintenance, &["rev-parse", "HEAD"]);
            assert!(management::remove_generated(&maintenance, &unsafe_source).is_err());
            assert!(maintenance.join("openwiki/index.md").exists());
            assert_eq!(
                std::fs::read_to_string(root.join("source.txt")).unwrap(),
                "integrated source"
            );
        }
    }

    #[test]
    fn pinned_version_is_exact() {
        assert!(OpenWikiAdapter::validate_version(OPENWIKI_VERSION).is_ok());
        assert!(OpenWikiAdapter::validate_version("0.5.2").is_err());
        assert!(OpenWikiAdapter::validate_version("").is_err());
    }

    // Exercise the production Rust adapter, not a second implementation in the
    // JS smoke test. Run with FORCE_COLOR=1 to reproduce the dev runner's env.
    #[tokio::test]
    #[ignore = "requires the pinned OpenWiki CLI on PATH (or OPENWIKI_BIN); no model calls"]
    async fn installed_openwiki_cli_version_probe() {
        let root = tempfile::tempdir().unwrap();
        let adapter = OpenWikiAdapter {
            executable: std::env::var_os("OPENWIKI_BIN")
                .map(PathBuf::from)
                .unwrap_or_else(|| "openwiki".into()),
        };
        adapter.verify_version(root.path()).await.unwrap();
        assert!(OpenWikiAdapter::packaged_skill_path().unwrap().is_file());
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn missing_executable_reports_error_without_modifying_repository() {
        let root = tempfile::tempdir().unwrap();
        let adapter = OpenWikiAdapter {
            executable: root.path().join("missing-openwiki"),
        };
        assert!(matches!(
            adapter.verify_version(root.path()).await,
            Err(OpenWikiError::VersionProbe(_))
        ));
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
    }
}
