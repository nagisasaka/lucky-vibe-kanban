//! Repository settings reuse the same owners and write guards as Repository Settings in the UI.
use anyhow::ensure;
use db::models::repo::{Repo, UpdateRepo};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use utils::mcp_error::Category;
use uuid::Uuid;

use super::{
    Remote,
    auth::Principal,
    errors,
    read::{arguments, definition},
    repository_wiki::require_repository,
};
use crate::routes::{integration_validation as validation, openwiki};

#[derive(Deserialize, JsonSchema, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub(super) enum Section {
    Basic,
    Wiki,
    Validation,
}
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Scope {
    Repository,
}
#[derive(Deserialize, JsonSchema)]
#[serde(
    tag = "section",
    content = "patch",
    rename_all = "snake_case",
    deny_unknown_fields
)]
enum Patch {
    Basic(UpdateRepo),
    Wiki(openwiki::ConfigureRepositoryMemory),
    Validation {
        /// Auto-merge validation commands. Pass null to clear the configured commands.
        #[serde(deserialize_with = "Deserialize::deserialize")]
        content: Option<String>,
    },
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Edit {
    scope: Scope,
    project_id: Uuid,
    repository_id: Uuid,
    /// Keep the original key and input on retry. Check get_operation after a lost response.
    request_id: Uuid,
    /// Pass edit_token from get_settings for the same repository and section.
    edit_token: String,
    #[serde(flatten)]
    change: Patch,
}
pub(super) fn tool() -> rmcp::model::Tool {
    let mut t=serde_json::to_value(definition::<Edit>("update_settings","Change LVK settings by scope. The repository scope supports basic settings, automated documentation maintenance and OpenWiki settings (section=wiki), and Auto-merge validation settings. Saving settings does not run scripts or publish the Wiki.")).unwrap();
    t["annotations"] = json!({"readOnlyHint":false,"destructiveHint":true,"idempotentHint":true,"openWorldHint":false});
    t["_meta"] = json!({"securitySchemes":[{"type":"oauth2","scopes":["lvk:read","lvk:write"]}]});
    serde_json::from_value(t).unwrap()
}
fn basic(repo: &Repo) -> Value {
    json!({"display_name":repo.display_name,"default_target_branch":repo.default_target_branch,"default_working_dir":repo.default_working_dir,"setup_script":repo.setup_script,"archive_script":repo.archive_script,"copy_files":repo.copy_files,"parallel_setup_script":repo.parallel_setup_script,"dev_server_script":repo.dev_server_script})
}
fn basic_token(data: &Value) -> String {
    format!("{:x}", Sha256::digest(data.to_string()))
}

fn deployment(remote: &Remote) -> anyhow::Result<&crate::DeploymentImpl> {
    remote
        .runtime
        .as_ref()
        .and_then(|r| r.deployment())
        .ok_or_else(|| errors::rejection(Category::Unavailable))
}
pub(super) async fn read(
    remote: &Remote,
    project: Uuid,
    id: Uuid,
    section: Section,
    offset: usize,
    limit: u32,
    expected: Option<String>,
) -> anyhow::Result<Value> {
    require_repository(remote, project, id).await?;
    ensure!(
        (1..=16000).contains(&limit) && (offset == 0 || expected.is_some()),
        errors::rejection(Category::Validation)
    );
    let (mut data, token) = match section {
        Section::Basic | Section::Wiki => {
            let repo = Repo::find_by_id(&remote.pool, id)
                .await?
                .ok_or_else(|| errors::rejection(Category::NotFound))?;
            if matches!(section, Section::Wiki) {
                let state = openwiki::saved_state(&remote.pool, &repo).await?;
                (
                    json!({"documentation_mode":state.documentation_mode,"target_branch":state.target_branch,"output_language":state.output_language}),
                    openwiki::settings_token(&state),
                )
            } else {
                let data = basic(&repo);
                let token = basic_token(&data);
                (data, token)
            }
        }
        Section::Validation => {
            let v = validation::read_settings(&remote.pool, id).await?;
            (json!({"content":v.content}), v.revision)
        }
    };
    ensure!(
        expected.as_ref().is_none_or(|v| *v == token),
        errors::rejection(Category::Conflict)
    );
    if let Some(body) = data["content"].as_str() {
        let total = body.chars().count();
        ensure!(offset <= total, errors::rejection(Category::Validation));
        let page = body
            .chars()
            .skip(offset)
            .take(limit as usize)
            .collect::<String>();
        data["content"] = json!(page);
        let next = offset + limit as usize;
        data["next_offset"] = json!((next < total).then_some(next));
        data["total_characters"] = json!(total);
    } else {
        ensure!(offset == 0, errors::rejection(Category::Validation));
    }
    Ok(
        json!({"scope":"repository","project_id":project,"repository_id":id,"edit_token":token,"settings":data}),
    )
}
pub(super) async fn update(
    remote: &Remote,
    principal: &Principal,
    input: Value,
) -> anyhow::Result<Value> {
    let Edit {
        scope: Scope::Repository,
        project_id,
        repository_id: id,
        request_id,
        edit_token,
        change,
    } = arguments(input.clone())?;
    if let Patch::Basic(p) = &change {
        let fields = serde_json::to_value(p)?;
        ensure!(
            fields == input["patch"] && fields != json!({}),
            errors::rejection(Category::Validation)
        );
    }
    require_repository(remote, project_id, id).await?;
    ensure!(
        principal.allows("lvk:write"),
        errors::rejection(Category::Permission)
    );
    let owned = remote.clone();
    let receipt = remote
        .operations()
        .submit_and_wait(
            remote.principal_key(principal),
            request_id,
            project_id,
            "update_settings".into(),
            input,
            json!({"repository_id":id}),
            move |operation| async move {
                let result = async {
                    require_repository(&owned, project_id, id).await?;
                    let saved = json!({"repository_id":id,"saved":true});
                    match change {
                        Patch::Basic(_) | Patch::Validation { .. } => {
                            let mut tx = owned.pool.begin_with("BEGIN IMMEDIATE").await?;
                            match change {
                                Patch::Basic(p) => {
                                    let row = Repo::find_by_id(&mut *tx, id)
                                        .await?
                                        .ok_or_else(|| errors::rejection(Category::NotFound))?;
                                    ensure!(
                                        basic_token(&basic(&row)) == edit_token,
                                        errors::rejection(Category::Conflict)
                                    );
                                    Repo::update_observed(&mut *tx, row, &p).await?;
                                }
                                Patch::Validation { content } => {
                                    validation::save_settings(
                                        &mut *tx,
                                        id,
                                        validation::SaveValidationSettings {
                                            expected_revision: edit_token,
                                            content,
                                        },
                                    )
                                    .await?;
                                }
                                _ => unreachable!(),
                            }
                            owned
                                .operations()
                                .succeed_in(&mut tx, operation, &saved)
                                .await?;
                            tx.commit().await?;
                        }
                        Patch::Wiki(config) => {
                            openwiki::configure_checked(
                                deployment(&owned)?,
                                id,
                                config,
                                Some(&edit_token),
                            )
                            .await
                            .map_err(|error| match error {
                                // The settings token is checked under the lock before mutation.
                                crate::error::ApiError::Conflict(_) => {
                                    errors::rejection(Category::Conflict)
                                }
                                other => other.into(),
                            })?
                        }
                    }
                    Ok::<_, anyhow::Error>(saved)
                }
                .await;
                match result {
                    Ok(v) => ("succeeded", v),
                    Err(e) => {
                        let d = errors::diagnostic(&e, true);
                        (
                            if d.outcome == utils::mcp_error::Outcome::Unknown {
                                "uncertain"
                            } else {
                                "failed"
                            },
                            json!({"error":d.value()}),
                        )
                    }
                }
            },
        )
        .await?;
    Ok(remote.receipt_value(receipt))
}

#[cfg(test)]
mod tests {
    use utils::repository_memory::DocumentationMode;

    use super::*;
    #[tokio::test]
    async fn wiki_settings_read_defaults_and_keep_a_missing_target_editable() {
        let (_dir, remote, ids) = super::super::repository_read::tests::fixture().await;
        let project = serde_json::from_value(ids["project_id"].clone()).unwrap();
        let repo = serde_json::from_value(ids["repository_id"].clone()).unwrap();
        let initial = read(&remote, project, repo, Section::Wiki, 0, 400, None)
            .await
            .unwrap();
        assert_eq!(initial["settings"]["target_branch"], "main");
        assert_eq!(initial["settings"]["documentation_mode"], "disabled");
        let mut state = utils::repository_memory::RepositoryMemoryState::defaults_for_branch(Some(
            "main".into(),
        ));
        assert_eq!(initial["edit_token"], openwiki::settings_token(&state));
        state.documentation_mode = DocumentationMode::General;
        assert_ne!(initial["edit_token"], openwiki::settings_token(&state));
        state.target_branch = Some("removed".into());
        sqlx::query("INSERT INTO repository_wiki_state(repository_id,payload) VALUES(?,?)")
            .bind(repo)
            .bind(serde_json::to_string(&state).unwrap())
            .execute(&remote.pool)
            .await
            .unwrap();
        let saved = read(&remote, project, repo, Section::Wiki, 0, 400, None)
            .await
            .unwrap();
        assert_eq!(saved["settings"]["target_branch"], "removed");
        assert_eq!(saved["settings"]["documentation_mode"], "general");
        assert!(
            read(
                &remote,
                project,
                repo,
                Section::Wiki,
                0,
                400,
                Some(initial["edit_token"].as_str().unwrap().to_owned())
            )
            .await
            .is_err()
        );
        assert_eq!(saved["edit_token"], openwiki::settings_token(&state));
    }

    #[test]
    fn repository_documentation_patch_uses_the_same_three_choices_as_the_ui() {
        let mut input = json!({
            "scope":"repository", "section":"wiki", "project_id":Uuid::new_v4(),
            "repository_id":Uuid::new_v4(), "request_id":Uuid::new_v4(), "edit_token":"revision"
        });
        for (name, mode) in [
            ("disabled", DocumentationMode::Disabled),
            ("openwiki", DocumentationMode::OpenWiki),
            ("general", DocumentationMode::General),
        ] {
            input["patch"] = json!({"documentation_mode":name});
            let Edit {
                change:
                    Patch::Wiki(openwiki::ConfigureRepositoryMemory {
                        documentation_mode,
                        target_branch,
                        output_language,
                    }),
                ..
            } = arguments(input.clone()).unwrap()
            else {
                panic!("wrong section")
            };
            assert_eq!(documentation_mode, mode);
            assert!(target_branch.is_none() && output_language.is_none());
        }
        input["patch"] = json!({"documentation_mode":"unknown"});
        assert!(arguments::<Edit>(input.clone()).is_err());
        input["patch"] = json!({"enabled":true});
        assert!(arguments::<Edit>(input.clone()).is_err());
        input["section"] = json!("instructions");
        input["patch"] = json!({"content":"obsolete","branch":"main","source":"hash"});
        assert!(arguments::<Edit>(input).is_err());
        assert!(serde_json::from_value::<Section>(json!("instructions")).is_err());
    }

    #[tokio::test]
    #[ignore = "run alone in a fresh lvk-documentation-settings-* LVK_INSTANCE_DIR"]
    async fn repository_documentation_settings_roundtrip() -> anyhow::Result<()> {
        use std::{path::PathBuf, sync::Arc};

        use db::models::workspace_repo::{CreateWorkspaceRepo, WorkspaceRepo};
        use deployment::Deployment;

        use crate::remote_mcp::{
            runtime_read, runtime_write::ExistingRuntime, runtime_write_tests,
        };

        let root = PathBuf::from(std::env::var("LVK_INSTANCE_DIR")?);
        ensure!(
            root.is_absolute()
                && root.file_name().is_some_and(|name| name
                    .to_string_lossy()
                    .starts_with("lvk-documentation-settings-"))
                && root.read_dir()?.next().is_none()
        );
        let shutdown = tokio_util::sync::CancellationToken::new();
        let _stop = shutdown.clone().drop_guard();
        let deployment = crate::DeploymentImpl::new(shutdown).await?;
        let (mut remote, _, actor, target, _) =
            runtime_write_tests::fixture_with_pool(deployment.db().pool.clone()).await;
        remote.runtime = Some(Arc::new(ExistingRuntime(deployment)));
        let repo_path = root.join("repo");
        std::fs::create_dir(&repo_path)?;
        let cli = git::GitCli::new();
        cli.git(&repo_path, ["init", "-b", "main"])?;
        cli.git(
            &repo_path,
            [
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "commit",
                "--allow-empty",
                "-m",
                "source",
            ],
        )?;
        let repo = Repo::find_or_create(&remote.pool, &repo_path, "fixture").await?;
        WorkspaceRepo::create_many(
            &remote.pool,
            target.workspace_id,
            &[CreateWorkspaceRepo {
                repo_id: repo.id,
                target_branch: "main".into(),
            }],
        )
        .await?;
        let query = json!({"scope":"repository","section":"wiki","project_id":target.project_id,"repository_id":repo.id});
        let get = || runtime_read::call(&remote, "get_settings", query.clone());
        let mut current = get().await?;
        assert_eq!(current["settings"]["documentation_mode"], "disabled");
        let mut input = query.clone();
        for mode in ["general", "openwiki", "disabled"] {
            input["request_id"] = json!(Uuid::new_v4());
            input["edit_token"] = current["edit_token"].clone();
            input["patch"] = json!({"documentation_mode":mode});
            let first = update(&remote, &actor, input.clone()).await?;
            assert_eq!(first["status"], "succeeded", "{first}");
            if mode == "general" {
                assert_eq!(
                    update(&remote, &actor, input.clone()).await?["operation_id"],
                    first["operation_id"]
                );
                // A new operation using the pre-save token must not undo the change.
                input["request_id"] = json!(Uuid::new_v4());
                input["patch"] = json!({"documentation_mode":"disabled"});
                assert_eq!(
                    update(&remote, &actor, input.clone()).await?["status"],
                    "failed"
                );
            }
            current = get().await?;
            assert_eq!(current["settings"]["documentation_mode"], mode);
            assert_eq!(current["settings"]["output_language"], "en");
        }
        let mut reader = actor.clone();
        reader.scopes.remove("lvk:write");
        input["request_id"] = json!(Uuid::new_v4());
        input["edit_token"] = current["edit_token"].clone();
        input["patch"] = json!({"documentation_mode":"general"});
        assert!(update(&remote, &reader, input).await.is_err());
        Ok(())
    }

    #[tokio::test]
    async fn repository_basic_section_uses_snapshot_and_settled_receipt() {
        let (_dir, remote, ids) = super::super::repository_read::tests::fixture().await;
        let project = serde_json::from_value(ids["project_id"].clone()).unwrap();
        let repo = serde_json::from_value(ids["repository_id"].clone()).unwrap();
        let before = read(&remote, project, repo, Section::Basic, 0, 400, None)
            .await
            .unwrap();
        assert!(before["settings"].get("cleanup_script").is_none());
        assert!(
            !serde_json::to_string(&tool())
                .unwrap()
                .contains("cleanup_script")
        );
        let obsolete = json!({"scope":"repository","section":"basic","project_id":project,"repository_id":repo,"edit_token":before["edit_token"],"request_id":Uuid::new_v4(),"patch":{"cleanup_script":"obsolete"}});
        assert!(arguments::<Edit>(obsolete).is_err());
        let actor = Principal {
            subject: "member".into(),
            scopes: ["lvk:read".into(), "lvk:write".into()].into(),
        };
        let mut input = json!({"scope":"repository","section":"basic","project_id":project,"repository_id":repo,"edit_token":before["edit_token"],"request_id":Uuid::new_v4(),"patch":{"display_name":"new"}});
        let first = update(&remote, &actor, input.clone()).await.unwrap();
        assert_eq!(first["status"], "succeeded", "{first}");
        assert_eq!(
            update(&remote, &actor, input.clone()).await.unwrap()["operation_id"],
            first["operation_id"]
        );
        input["request_id"] = json!(Uuid::new_v4());
        assert_eq!(
            update(&remote, &actor, input).await.unwrap()["status"],
            "failed"
        );
        assert_eq!(
            read(&remote, project, repo, Section::Basic, 0, 400, None)
                .await
                .unwrap()["settings"]["display_name"],
            "new"
        );
    }
}
