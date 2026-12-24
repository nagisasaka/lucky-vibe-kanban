//! Worker-local Workspace operations. All paths are derived here, never from Main.
use std::{
    collections::{BTreeMap, HashMap},
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};
use execution_host::Target;
use executors::{actions::script::ScriptRequest, env::ExecutionEnv};
use git::{GitService, workspace_snapshot};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, from_value, json};
use utils::{
    git_record_paths::GitRecordPaths,
    repository_memory::{
        RepositoryMemoryRun, RepositoryMemoryStore, SourceWarning, coding_run_instructions,
    },
};
use uuid::Uuid;
use worktree_manager::remote::{Placement, Worker};

use crate::worker::Request;

fn worker() -> Result<Worker> {
    Ok(Worker {
        storage: utils::instance::instance_dir_read_only()?.join("runtime/worker"),
    })
}

pub fn root(workspace: Uuid, generation: i64) -> Result<PathBuf> {
    Ok(worker()?
        .storage
        .join("workspaces")
        .join(format!("{workspace}-{generation}"))
        .join("files"))
}

fn dir(t: &Target) -> Result<PathBuf> {
    Ok(root(t.workspace_id, t.generation)?
        .parent()
        .unwrap()
        .to_owned())
}

fn save(path: &Path, data: &impl Serialize) -> Result<()> {
    let file = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
    serde_json::to_writer(file.as_file(), data)?;
    file.persist(path)?;
    Ok(())
}

fn read<T: DeserializeOwned>(path: &Path) -> Result<T> {
    Ok(serde_json::from_reader(fs::File::open(path)?)?)
}

pub fn placement(t: &Target) -> Result<Placement> {
    let p: Placement = read(&dir(t)?.join("placement.json"))?;
    ensure!(
        p.workspace == t.workspace_id && p.generation == t.generation,
        "Mismatched placement"
    );
    Ok(p)
}

#[derive(Serialize, Deserialize)]
struct Coding {
    target: Target,
    include_manifest: bool,
    runs: Vec<RepositoryMemoryRun>,
}

fn store(t: &Target, id: Uuid) -> Result<RepositoryMemoryStore> {
    Ok(RepositoryMemoryStore::at_artifacts(
        &dir(t)?.join("memory").join(id.to_string()),
    )?)
}

pub async fn prepare_agent(
    t: &Target,
    env: &mut ExecutionEnv,
    git_identities: HashMap<Uuid, git::GitIdentity>,
    source_completion: bool,
    issue: Option<Uuid>,
) -> Result<()> {
    let run = t.run_id.context("Run missing")?;
    let p = placement(t)?;
    let worker = worker()?;
    let layout = worker.layout(&p)?;
    let targets: BTreeMap<Uuid, String> = read(&dir(t)?.join("targets.json"))?;
    let mut writable = vec![];
    if let Some(project) = p.project {
        env.insert("LVK_PROJECT_SHARED", "1");
        let shared = worker
            .storage
            .join("project-shared")
            .join(project.to_string());
        for name in ["persistent", "cache"] {
            writable.push(shared.join(name));
        }
    }
    if fs::read_to_string(layout.root.join("AGENTS.md"))
        .is_ok_and(|s| s.starts_with("<!-- LVK WORKSPACE INSTRUCTIONS v2 -->"))
    {
        env.insert("LVK_PARENT_AGENTS", "1");
    }
    let mut runs = vec![];
    let mut instructions = vec![];
    for repo in &p.repos {
        let identity = git_identities
            .get(&repo.id)
            .context("Repository identity missing")?;
        worker.apply_git_identity(repo.id, identity).await?;
        let path = layout.root.join(&repo.worktree_name);
        instructions.extend(GitService::new().commit_identity_instructions(&path)?);
        let target = targets.get(&repo.id).context("Repository target missing")?;
        writable.push(
            dir(t)?
                .join("memory")
                .join(repo.id.to_string())
                .join("knowledge"),
        );
        runs.push(RepositoryMemoryRun {
            run_id: run,
            repository_id: repo.id,
            workspace_id: p.workspace,
            task_id: issue,
            created_at: chrono::Utc::now(),
            base_commit: GitService::new().get_head_info(&path)?.oid,
            target_branch: target.clone(),
            repository_path: path,
            draft_path: store(t, repo.id)?.draft_path(run),
            finalize_source: source_completion,
        });
    }
    env.insert(
        "LVK_SHARED_RESOURCE_ROOTS",
        serde_json::to_string(&writable)?,
    );
    instructions.extend(coding_run_instructions(&runs));
    for text in instructions {
        let prompt = env
            .vars
            .entry("LVK_REPOSITORY_MEMORY_INSTRUCTIONS".into())
            .or_default();
        prompt.push('\n');
        prompt.push_str(&text);
    }
    let include_manifest = env.vars.remove("LVK_MANIFEST_IN_COMMIT_BODY").is_some();
    save(
        &dir(t)?.join("coding.json"),
        &Coding {
            target: *t,
            include_manifest,
            runs,
        },
    )
}

// Freeze the result before any transfers so a dropped reply never re-runs
// auto-commit or incorporates writes made after this collection.
fn finalize(t: &Target, request: Uuid, initial: bool) -> Result<Value> {
    let w = worker()?;
    let p = placement(t)?;
    let layout = w.layout(&p)?;
    ensure!(
        if t.run_id.is_some() {
            t.attempt_id == Some(request)
        } else {
            t.attempt_id.is_none() && !initial
        },
        "Wrong collection request"
    );
    let path = dir(t)?.join(format!("result-{request}"));
    if path.try_exists()? {
        return read(&path);
    }
    let mut events = vec![];
    let mut warnings = vec![];
    if t.run_id.is_some() {
        let prepared = dir(t)?.join("coding.json");
        let mut coding: Coding = read(&prepared)?;
        ensure!(coding.target == *t, "Wrong coding Attempt");
        // A valid placement always prepares at least one Run. Keep Target for
        // authentication even if we stop after consuming the work, before saving results.
        let runs = if coding.runs.is_empty() {
            warnings.extend(p.repos.iter().map(|repo| (repo.id, SourceWarning::Unknown)));
            vec![]
        } else if initial && coding.runs.iter().any(|r| r.finalize_source) {
            let runs = std::mem::take(&mut coding.runs);
            save(&prepared, &coding)?;
            runs
        } else {
            // Manual collection may be the first request to reach this Worker.
            vec![]
        };
        for run in runs {
            let mut paths = GitRecordPaths::default();
            paths.add_workspace(&layout.root);
            for r in &p.repos {
                paths.add_repository(&layout.root.join(&r.worktree_name), r.id, run.repository_id);
            }
            let outcome = store(t, run.repository_id)
                .map_err(|_| SourceWarning::Commit("下書きの保存先を開けませんでした".into()))
                .and_then(|store| {
                    execution_host::source::checkpoint(
                        &store,
                        &run,
                        coding.include_manifest,
                        &p.base_ref(),
                        &paths,
                    )
                });
            match outcome {
                Ok(Some(event)) => events.push(event),
                Ok(None) => {}
                Err(warning) => warnings.push((run.repository_id, warning)),
            }
        }
    }
    let result = (|| -> Result<_> {
        let result = json!({"heads":w.heads(&p)?,"manifests":events,"warnings":warnings});
        save(&path, &result)?;
        Ok(result)
    })();
    // A formal failure can coexist with a known hook refusal.
    match result {
        Err(error) if !warnings.is_empty() => {
            Ok(json!({"collection_error":format!("{error:#}"),"warnings":warnings}))
        }
        other => other,
    }
}

async fn scripts(w: &Worker, p: &Placement, requests: Vec<ScriptRequest>) -> Result<()> {
    let layout = w.layout(p)?;
    executors::actions::script::run_placement_scripts(
        p.workspace,
        &layout.root,
        &layout.repos,
        requests,
    )
    .await?;
    Ok(())
}

// Reuse the provider discovery stream and preserve its patch order. Resolve
// the paths on the execution host. No CLI process runs on Main for this read.
async fn discover(t: &Target, input: Value) -> Result<Value> {
    use executors::{
        executors::{CodingAgent, StandardCodingAgentExecutor},
        profile::{ExecutorConfigs, ExecutorProfileId},
    };
    use futures_util::StreamExt;
    let (profile, model): (ExecutorProfileId, Option<String>) = from_value(input)?;
    let agent = ExecutorConfigs::get_cached()
        .get_coding_agent(&profile)
        .context("Unknown Worker profile")?;
    let layout = worker()?.layout(&placement(t)?)?;
    let roots: Vec<_> = layout
        .repos
        .iter()
        .map(|name| layout.root.join(name))
        .collect();
    let patches = if let Some(model) = model {
        if let CodingAgent::ClaudeCode(claude) = agent {
            vec![claude.discover_selected_model(&layout.root, &model).await?]
        } else {
            vec![]
        }
    } else {
        let repo = match roots.as_slice() {
            [root] => Some(root.as_path()),
            _ => None,
        };
        agent
            .discover_options(Some(&layout.root), repo, &roots)
            .await?
            .collect()
            .await
    };
    ensure!(
        serde_json::to_vec(&patches)?.len() <= execution_host::MAX_CLI_REPLY_BYTES,
        "CLI response too large"
    );
    Ok(json!(patches))
}

pub async fn handle(ctx: Request, method: &str, input: Value) -> Result<Value> {
    if method.starts_with("script.") {
        return crate::scripts::handle(ctx, method, input).await;
    }
    let t = ctx.target;
    if method == "discover" {
        return tokio::time::timeout(std::time::Duration::from_secs(60), discover(&t, input))
            .await?;
    }
    let w = worker()?;
    // Accepted RPC tasks outlive a disconnected socket. Do not let a resumed
    // request remove an assignment while its previous task is still writing.
    let lock_path = w
        .storage
        .join("locks")
        .join(format!("{}-{}", t.workspace_id, t.generation));
    let _lock = tokio::task::spawn_blocking(move || -> Result<_> {
        fs::create_dir_all(lock_path.parent().unwrap())?;
        let lock = fs::File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(lock_path)?;
        lock.lock()?;
        Ok(lock)
    })
    .await??;
    let directory = dir(&t)?;
    let incoming = directory.join("incoming");
    match method {
        "path" => {
            let p = placement(&t)?;
            Ok(json!(w.layout(&p)?.root))
        }
        "models" => {
            let config = from_value(input)?;
            let result = executors::host_query::initial_model_capabilities(
                &config,
                &w.layout(&placement(&t)?)?.root,
            )
            .await
            .map_err(|e| anyhow::anyhow!(e.reason))?;
            ensure!(
                serde_json::to_vec(&result)?.len() <= execution_host::MAX_CLI_REPLY_BYTES,
                "CLI response too large"
            );
            Ok(json!(result))
        }
        "offer" => Ok(json!(w.offer(&from_value(input)?)?)),
        "incoming" => {
            let id: Uuid = from_value(input)?;
            fs::create_dir_all(&incoming)?;
            let temp = tempfile::tempdir_in(&incoming)?;
            let file = temp.path().join("bundle");
            ctx.download(&file).await?;
            fs::rename(file, incoming.join(id.to_string()))?;
            Ok(Value::Null)
        }
        "place" => {
            let (p, targets, snapshot): (Placement, BTreeMap<Uuid, String>, Option<String>) =
                from_value(input)?;
            ensure!(
                p.workspace == t.workspace_id && p.generation == t.generation,
                "Wrong placement"
            );
            let archive = tempfile::tempdir()?;
            let file = archive.path().join("extras");
            ctx.download(&file).await?;
            let seed = incoming.join(Uuid::nil().to_string());
            fs::create_dir_all(&directory)?;
            save(&directory.join("placement.json"), &p)?;
            w.place_with_snapshot(
                &p,
                &incoming,
                &file,
                snapshot.as_deref().map(|tip| (seed.as_path(), tip)),
            )
            .await?;
            save(&directory.join("targets.json"), &targets)?;
            if incoming.exists() {
                fs::remove_dir_all(incoming)?
            }
            Ok(json!(w.root(&p)))
        }
        "base" => {
            let (repo, download): (_, bool) = from_value(input)?;
            let temp = tempfile::tempdir()?;
            let file = temp.path().join("base");
            if download {
                ctx.download(&file).await?;
            }
            w.update_base(&placement(&t)?, &repo, &file).await?;
            Ok(Value::Null)
        }
        "finalize" => {
            let (id, initial) = from_value(input)?;
            tokio::task::spawn_blocking(move || finalize(&t, id, initial)).await?
        }
        "snapshot" => {
            let (base, rebuild): (Option<String>, bool) = from_value(input)?;
            let temp = tempfile::tempdir()?;
            let file = temp.path().join("snapshot");
            let dest = file.clone();
            let capture = tokio::task::spawn_blocking(move || -> Result<_> {
                let layout = w.layout(&placement(&t)?)?;
                let (tip, warnings) = workspace_snapshot::capture(&layout, rebuild)?;
                let send = workspace_snapshot::progress_bundle(&layout.store, &tip, base, &dest)?;
                Ok((tip, send, warnings))
            })
            .await?;
            match capture {
                Err(e) => Ok(
                    json!({"snapshot_error":format!("{e:#}"),"rebuild":workspace_snapshot::rebuild_needed(&e)}),
                ),
                Ok((tip, send, warnings)) => {
                    if send {
                        ctx.upload(&file).await?;
                    }
                    Ok(json!({"tip":tip,"sent":send,"warnings":warnings}))
                }
            }
        }
        "development" => {
            let (repo, sha, have): (Uuid, String, Vec<String>) = from_value(input)?;
            let temp = tempfile::tempdir()?;
            let file = temp.path().join("development");
            let dest = file.clone();
            ensure!(
                tokio::task::spawn_blocking(move || w.development_bundle(
                    &placement(&t)?,
                    repo,
                    &sha,
                    &have,
                    &dest
                ))
                .await??,
                "Unexpected empty bundle"
            );
            ctx.upload(&file).await?;
            Ok(Value::Null)
        }
        "setup" => {
            scripts(&w, &placement(&t)?, from_value(input)?).await?;
            Ok(Value::Null)
        }
        "discard" => {
            if directory.join("placement.json").try_exists()? && directory.join("placed").exists() {
                w.remove(&placement(&t)?).await?;
            } else if incoming.try_exists()? {
                fs::remove_dir_all(&incoming)?;
            }
            Ok(Value::Null)
        }
        "remove" | "absent" => {
            let (id, requests): (Uuid, Vec<ScriptRequest>) = from_value(input)?;
            let marker = w
                .storage
                .join("deletions")
                .join(format!("{}-{}-{id}", t.workspace_id, t.generation));
            let p = if marker.try_exists()? {
                read(&marker)?
            } else {
                if method == "absent" {
                    return Ok(json!(false));
                }
                let p = placement(&t)?;
                w.layout(&p)?;
                for request in requests {
                    if let Err(e) = scripts(&w, &p, vec![request]).await {
                        eprintln!("Archive script failed: {e:#}");
                    }
                }
                fs::create_dir_all(marker.parent().unwrap())?;
                save(&marker, &p)?;
                p
            };
            if method == "remove" {
                w.remove(&p).await?;
            }
            Ok(json!(w.absent(&p)?))
        }
        _ => bail!("Unknown Workspace operation"),
    }
}
