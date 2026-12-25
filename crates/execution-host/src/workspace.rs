//! Worker-local Workspace operations. All paths are derived here, never from Main.
use std::{
    collections::{BTreeMap, HashMap},
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};
use executors::{actions::script::ScriptRequest, env::ExecutionEnv};
use git::{GitService, workspace_snapshot};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, from_value, json};
use utils::{
    change_manifest::{self, RepoStart, SourceStart, SourceWarning},
    git_record_paths::GitRecordPaths,
};
use uuid::Uuid;
use worktree_manager::remote::{Placement, Worker};

use crate::{Target, worker::Request};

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
    state: CodingState,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum CodingState {
    Prepared(Option<SourceStart>, bool),
    Consumed,
    Final(Value),
}

fn drafts(t: &Target) -> Result<PathBuf> {
    Ok(dir(t)?
        .join("drafts")
        .join(t.attempt_id.context("Attempt missing")?.to_string()))
}
pub(crate) fn discard_drafts(t: &Target) {
    if let Ok(dir) = drafts(t) {
        change_manifest::discard_drafts(&dir);
    }
}

pub async fn prepare_agent(
    t: &Target,
    env: &mut ExecutionEnv,
    repository_git: HashMap<Uuid, (git::GitIdentity, String)>,
    source_completion: bool,
    issue: Option<Uuid>,
) -> Result<()> {
    let _lock = generation_lock(t).await?;
    let p = placement(t)?;
    let worker = worker()?;
    let layout = worker.layout(&p)?;
    let mut repos = BTreeMap::new();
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
    let mut paths = vec![];
    let mut instructions = vec![];
    for repo in &p.repos {
        let (identity, target) = repository_git
            .get(&repo.id)
            .context("Repository identity missing")?;
        worker.apply_git_identity(repo.id, identity).await?;
        let path = layout.root.join(&repo.worktree_name);
        instructions.extend(GitService::new().commit_identity_instructions(&path)?);
        if source_completion {
            repos.insert(
                repo.id,
                RepoStart {
                    head: GitService::new().get_head_info(&path)?.oid,
                    target_branch: target.clone(),
                },
            );
            paths.push((repo.id, path));
        }
    }
    let prepared = dir(t)?.join("coding.json");
    if let Ok(previous) = read::<Coding>(&prepared)
        && previous.target != *t
    {
        // Derive the directory from this assignment, never from an unchecked path.
        discard_drafts(&Target {
            attempt_id: previous.target.attempt_id,
            ..*t
        });
    }
    if source_completion {
        let dir = drafts(t)?;
        instructions.push(change_manifest::draft_instructions(&dir, &paths)?);
        writable.push(dir);
    }
    env.insert(
        "LVK_SHARED_RESOURCE_ROOTS",
        serde_json::to_string(&writable)?,
    );

    for text in instructions {
        let prompt = env.vars.entry("LVK_RUN_INSTRUCTIONS".into()).or_default();
        prompt.push('\n');
        prompt.push_str(&text);
    }
    let include_manifest = env.vars.remove("LVK_MANIFEST_IN_COMMIT_BODY").is_some();
    save(
        &prepared,
        &Coding {
            target: *t,
            state: CodingState::Prepared(
                source_completion.then_some(SourceStart { issue, repos }),
                include_manifest,
            ),
        },
    )
}

// Freeze the result before any transfers so a dropped reply never re-runs
// auto-commit or incorporates writes made after this collection.
fn finalize(t: &Target, request: Uuid, initial: bool) -> Result<Value> {
    let w = worker()?;
    let p = placement(t)?;
    ensure!(
        if t.run_id.is_some() {
            t.attempt_id == Some(request)
        } else {
            t.attempt_id.is_none() && !initial
        },
        "Wrong collection request"
    );
    let Some(run) = t.run_id else {
        return Ok(json!({"heads":w.heads(&p)?}));
    };
    let path = dir(t)?.join("coding.json");
    let coding: Coding = read(&path)?;
    ensure!(coding.target == *t, "Wrong coding Attempt");
    let mut events = vec![];
    let mut warnings = vec![];
    let persist = |state| save(&path, &Coding { target: *t, state });
    match coding.state {
        CodingState::Final(result) => return Ok(result),
        CodingState::Consumed => {
            warnings.extend(p.repos.iter().map(|r| (r.id, SourceWarning::Unknown)))
        }
        CodingState::Prepared(Some(start), include_manifest) if initial => {
            ensure!(
                start.repos.len() == p.repos.len()
                    && p.repos.iter().all(|r| start.repos.contains_key(&r.id)),
                "Wrong coding repositories"
            );
            let layout = w.layout(&p)?;
            persist(CodingState::Consumed)?;
            for repo in &p.repos {
                let mut paths = GitRecordPaths::default();
                paths.add_workspace(&layout.root);
                for r in &p.repos {
                    paths.add_repository(&layout.root.join(&r.worktree_name), r.id, repo.id);
                }
                match crate::source::checkpoint(
                    run,
                    p.workspace,
                    start.issue,
                    repo.id,
                    &start.repos[&repo.id],
                    &layout.root.join(&repo.worktree_name),
                    &drafts(t)?,
                    include_manifest,
                    &p.base_ref(),
                    &paths,
                ) {
                    Ok(Some(event)) => events.push(event),
                    Ok(None) => {}
                    Err(warning) => warnings.push((repo.id, warning)),
                }
            }
        }
        CodingState::Prepared(..) => {} // First delivery may be a manual collection.
    }
    discard_drafts(t);
    let result = (|| -> Result<_> {
        let result = json!({"heads":w.heads(&p)?,"manifests":events,"warnings":warnings});
        persist(CodingState::Final(result.clone()))?;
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
        serde_json::to_vec(&patches)?.len() <= crate::MAX_CLI_REPLY_BYTES,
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
    let lock = generation_lock(&t).await?;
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
                serde_json::to_vec(&result)?.len() <= crate::MAX_CLI_REPLY_BYTES,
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
            let (p, snapshot): (Placement, Option<String>) = from_value(input)?;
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
            tokio::task::spawn_blocking(move || {
                let _guard = lock;
                finalize(&t, id, initial)
            })
            .await?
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

async fn generation_lock(t: &Target) -> Result<fs::File> {
    let w = worker()?;
    // Accepted RPC tasks outlive a disconnected socket. Do not let a resumed
    // request remove an assignment while its previous task is still writing.
    let lock_path = w
        .storage
        .join("locks")
        .join(format!("{}-{}", t.workspace_id, t.generation));
    tokio::task::spawn_blocking(move || -> Result<_> {
        fs::create_dir_all(lock_path.parent().unwrap())?;
        let lock = fs::File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(lock_path)?;
        lock.lock()?;
        Ok(lock)
    })
    .await?
}

#[cfg(test)]
mod tests {
    use std::{process::Command, time::Duration};

    use super::*;

    // A real linked checkout, isolated even when invoked outside dev-cargo.
    #[tokio::test]
    async fn preparation_fences_old_finalize_and_replay() -> Result<()> {
        if std::env::var_os("LVK_TEST_CODING_GENERATION").is_none() {
            let instance = tempfile::tempdir()?;
            ensure!(
                Command::new(std::env::current_exe()?)
                    .args([
                        "--exact",
                        "workspace::tests::preparation_fences_old_finalize_and_replay"
                    ])
                    .env("LVK_TEST_CODING_GENERATION", "1")
                    .env("LVK_INSTANCE_DIR", instance.path())
                    .status()?
                    .success()
            );
            return Ok(());
        }
        let w = worker()?;
        let repo = Uuid::new_v4();
        let t = Target {
            worker_id: Uuid::new_v4(),
            workspace_id: Uuid::new_v4(),
            generation: 2,
            run_id: Some(Uuid::new_v4()),
            attempt_id: Some(Uuid::new_v4()),
        };
        let git = |path: &Path, args: &[&str]| -> Result<String> {
            let out = Command::new("git").current_dir(path).args(args).output()?;
            ensure!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            Ok(String::from_utf8(out.stdout)?.trim().to_owned())
        };
        let base = w.storage.join("seed");
        fs::create_dir_all(&base)?;
        git(&base, &["init", "-b", "main"])?;
        git(
            &base,
            &[
                "-c",
                "user.name=fixture",
                "-c",
                "user.email=test@example.org",
                "commit",
                "--allow-empty",
                "-m",
                "base",
            ],
        )?;
        let start = git(&base, &["rev-parse", "HEAD"])?;
        let p = Placement {
            workspace: t.workspace_id,
            generation: t.generation,
            project: None,
            repos: vec![worktree_manager::remote::Repository {
                id: repo,
                worktree_name: "repo".into(),
                start: start.clone(),
            }],
        };
        let checkout = w.root(&p).join("repo");
        git(
            &base,
            &["clone", "--bare", ".", w.bare(repo).to_str().unwrap()],
        )?;
        git(
            &w.bare(repo),
            &[
                "worktree",
                "add",
                "-b",
                &format!("lvk/{}-2", p.workspace),
                checkout.to_str().unwrap(),
            ],
        )?;
        git(&checkout, &["update-ref", &p.base_ref(), &start])?;
        save(&dir(&t)?.join("placement.json"), &p)?;
        let coding = dir(&t)?.join("coding.json");
        let launch = |target: Target| async move {
            let mut env = ExecutionEnv::new(executors::env::RepoContext::default());
            let identity = git::GitIdentity {
                name: "Test".into(),
                email: "test@example.org".into(),
            };
            prepare_agent(
                &target,
                &mut env,
                HashMap::from([(repo, (identity, "upstream".into()))]),
                true,
                None,
            )
            .await
        };
        launch(t).await?;
        fs::write(checkout.join("source"), "first")?;
        fs::write(
            change_manifest::draft_path(&drafts(&t)?, repo),
            r#"{"goal":"preserve","summary":"one"}"#,
        )?;

        let next = Target {
            attempt_id: Some(Uuid::new_v4()),
            ..t
        };
        let guard = generation_lock(&t).await?;
        let mut preparing = tokio::spawn(launch(next));
        assert!(
            tokio::time::timeout(Duration::from_millis(100), &mut preparing)
                .await
                .is_err()
        );
        let first = finalize(&t, t.attempt_id.unwrap(), true)?;
        assert_eq!(first["manifests"][0]["summary"], "one");
        assert_eq!(first["manifests"][0]["target_branch"], "upstream");
        assert!(!drafts(&t)?.exists());
        let head = git(&checkout, &["rev-parse", "HEAD"])?;
        fs::write(checkout.join("pending"), "later")?;
        assert_eq!(finalize(&t, t.attempt_id.unwrap(), false)?, first);
        assert_eq!(git(&checkout, &["rev-parse", "HEAD"])?, head);
        drop(guard);
        preparing.await??;
        let _guard = generation_lock(&next).await?;
        let prepared = fs::read(&coding)?;
        let CodingState::Prepared(Some(data), _) = read::<Coding>(&coding)?.state else {
            bail!("Missing prepared Attempt")
        };
        assert_eq!(data.repos[&repo].head, head);
        assert!(finalize(&t, t.attempt_id.unwrap(), true).is_err());
        assert_eq!(fs::read(&coding)?, prepared);
        let moved = Target {
            run_id: None,
            attempt_id: None,
            ..t
        };
        let movement = finalize(&moved, Uuid::new_v4(), false)?;
        assert_eq!(movement, json!({"heads":{repo.to_string():head}}));
        assert_eq!(fs::read(&coding)?, prepared);
        let manual = finalize(&next, next.attempt_id.unwrap(), false)?;
        assert_eq!(manual["manifests"], json!([]));
        assert_eq!(finalize(&next, next.attempt_id.unwrap(), true)?, manual);
        assert_eq!(git(&checkout, &["rev-parse", "HEAD"])?, head);
        assert_eq!(git(&checkout, &["status", "--porcelain"])?, "?? pending");
        Ok(())
    }
}
