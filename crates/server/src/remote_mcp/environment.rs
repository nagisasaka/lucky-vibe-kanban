//! Trusted runtime access. Direct paths have an operational boundary, not an OS sandbox.
use std::path::{Component, Path, PathBuf};

use utils::mcp_error::Category;

macro_rules! preflight {
    ($category:expr, $condition:expr, $message:expr $(,)?) => {
        if !$condition {
            return Err(super::errors::rejection_with_message($category, $message));
        }
    };
}
pub(super) use preflight;

/// Only call before a runtime side effect has been attempted.
pub(super) fn preflight_error(error: anyhow::Error) -> anyhow::Error {
    super::errors::diagnostic(&error, false).into()
}
use rmcp::model::Tool;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use ts_rs::TS;
use uuid::Uuid;

use super::{Remote, auth::Principal, read::arguments};

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, TS)]
#[serde(deny_unknown_fields)]
pub struct RuntimeAccessSettings {
    pub files_enabled: bool,
    pub execution_enabled: bool,
    pub file_roots: Vec<PathBuf>,
}
impl Default for RuntimeAccessSettings {
    fn default() -> Self {
        Self {
            files_enabled: true,
            execution_enabled: true,
            file_roots: vec!["/".into()],
        }
    }
}
impl RuntimeAccessSettings {
    pub fn validate_paths(&self) -> anyhow::Result<()> {
        preflight!(
            Category::Validation,
            !self.file_roots.is_empty() && self.file_roots.len() <= 64,
            "Configure 1 to 64 file roots"
        );
        preflight!(
            Category::Validation,
            self.file_roots
                .iter()
                .all(|root| root.is_absolute()
                    && !root.components().any(|c| c == Component::ParentDir)),
            "File root must be absolute without traversal"
        );
        Ok(())
    }
    pub fn validate(&mut self) -> anyhow::Result<()> {
        self.validate_paths()?;
        for root in &mut self.file_roots {
            *root = root.canonicalize()?;
            preflight!(
                Category::Validation,
                root.is_dir(),
                "File root must be a directory"
            );
        }
        self.file_roots.sort();
        self.file_roots.dedup();
        Ok(())
    }
}

pub(super) struct Environment {
    pub settings: RuntimeAccessSettings,
    pub settings_pool: Option<sqlx::SqlitePool>,
    #[cfg(target_os = "linux")]
    pub processes: super::environment_process::ProcessRegistry,
}
impl Environment {
    pub fn managed(pool: sqlx::SqlitePool) -> Self {
        Self {
            settings: Default::default(),
            settings_pool: Some(pool),
            #[cfg(target_os = "linux")]
            processes: Default::default(),
        }
    }
    #[cfg(test)]
    pub fn new(mut settings: RuntimeAccessSettings) -> anyhow::Result<Self> {
        settings.validate()?;
        Ok(Self {
            settings,
            settings_pool: None,
            #[cfg(target_os = "linux")]
            processes: Default::default(),
        })
    }
    pub(super) async fn current_settings(&self) -> anyhow::Result<RuntimeAccessSettings> {
        if let Some(pool) = &self.settings_pool {
            Ok(super::environment_settings::load(pool).await?.2)
        } else {
            Ok(self.settings.clone())
        }
    }
}

fn tool(
    name: &str,
    description: &str,
    properties: Value,
    required: &[&str],
    mutation: bool,
    scope: &str,
) -> Tool {
    serde_json::from_value(json!({"name":name,"description":description,"inputSchema":{"type":"object","properties":properties,"required":required,"additionalProperties":false},"annotations":{"readOnlyHint":!mutation,"destructiveHint":mutation,"idempotentHint":name != "self_restart","openWorldHint":mutation},"_meta":{"securitySchemes":[{"type":"oauth2","scopes":if scope == "lvk:runtime:read" {vec!["lvk:read",scope]} else {vec!["lvk:read","lvk:runtime:read",scope]} }]}})).expect("runtime schema")
}
pub(super) fn tools() -> Vec<Tool> {
    let text = json!({"type":"string"});
    let uuid = json!({"type":"string","format":"uuid"});
    vec![
        #[cfg(all(target_os = "linux", feature = "developer-runtime"))]
        tool(
            "self_restart",
            "LVK developer tool. Apply a new backend bundle and restart the LVK development instance. The response acknowledges the start of the restart. Reconnect to check completion.",
            json!({"bundle":{"type":"string","description":"Authorized new backend bundle. Reconnect normally to verify the restarted instance."}}),
            &["bundle"],
            true,
            "lvk:runtime:execute",
        ),
        tool(
            "query_filesystem",
            "Read the LVK server filesystem. List directories, read files, find paths with glob and search contents with grep.\n\nSupports Workspace files, binary data, reading large files in chunks and reading from the end of a file.\n\nUse `query_repository` to explore repository source code, inspect commits or read Git history and diffs.",
            json!({
                "project_id":uuid,
                "action":{"enum":["list","read","glob","grep"],"description":"list returns immediate directory entries in name order. read opens a regular file. glob finds files under a directory, and grep searches their contents. Recursive search from ordinary directory roots skips procfs and sysfs. Explicit virtual filesystem directories support list and glob. Glob can cross mounts of the same filesystem type and skips other filesystem types. Individual regular virtual files support read. Traversal accepts regular files and directories and does not follow symlinks."},
                "path":{"type":"string","description":"Absolute file or directory path within a configured file root."},
                "max_bytes":{"type":"integer","minimum":1,"maximum":524288,"default":16384,"description":"read only. Maximum source bytes to return. Virtual files support a bounded read from the beginning and report whether EOF was reached."},
                "binary":{"type":"boolean","description":"read only. Return base64 even for UTF-8 text."},
                "tail":{"type":"boolean","description":"read only. Start near the observed end of a regular file. Omit offset and cursor. Virtual files do not support tail."},
                "offset":{"type":"integer","minimum":0,"description":"list: pass next_offset with snapshot. read: byte offset, mutually exclusive with tail and cursor. Virtual files do not support offset."},
                "cursor":{"oneOf":[{"type":"object"},{"type":"string"}],"description":"read: pass the cursor object; virtual files do not support cursors. glob/grep: pass next_cursor with the original Project, path and search options. Directory traversal observes live contents. grep fixes each file's initial byte range and permits appends; simultaneous rewrites outside the checked ranges may go undetected."},
                "limit":{"type":"integer","minimum":1,"description":"list: entries (default 100, capped at 500). glob/grep: items (default 20, capped at 50), with an approximate 64 KiB budget for items and exclusions. Cursor and response metadata are additional. Inspect complete, search_complete, exclusions, and stop_reason."},
                "snapshot":{"type":"object","description":"list only. Pass the previous snapshot with next_offset; restart when the directory changes."},
                "filter":{"type":"object","additionalProperties":false,"description":"glob/grep only. Filters are relative to the directory in path.","properties":{
                    "glob":{"type":"string","description":"Case-sensitive glob. * stays within a path component; ** can cross directory separators."},
                    "directory_prefix":{"type":"string","description":"Restrict the search to files within this relative directory."},
                    "filename_contains":{"type":"string","description":"Case-sensitive substring of the filename."}
                }},
                "query":{"type":"string","description":"Required for grep. Literal text or regular expression, 1–1024 UTF-8 bytes without a line break. NUL excludes the file as binary. Invalid UTF-8 is replaced with U+FFFD and reported as invalid_utf8."},
                "syntax":{"enum":["literal","regex"],"description":"Required for grep. Treat query as literal text or a regular expression."},
                "case_sensitive":{"type":"boolean","description":"Required for grep. Whether to match case."},
                "output":{"enum":["content","files","count"],"description":"Required for grep. content returns each match with one-based lines and Unicode scalar columns (exclusive end column); files returns matching paths; count returns non-overlapping match counts per matching file."},
                "context_lines":{"type":"integer","minimum":0,"maximum":2,"default":0,"description":"grep only. Number of preceding and following lines to include for each content match."}
            }),
            &["action", "path"],
            false,
            "lvk:runtime:read",
        ),
        tool(
            "change_filesystem",
            "Write directly to a specified file on the LVK server or delete files and directories, including directories recursively.\n\nDirect changes to Git worktrees inside Workspaces are prohibited. Use a Workspace agent for those changes. In local interactive Workspaces you can edit AGENTS.md at the Workspace root and working files under `.lvk/local/` directly. Published snapshots of remote Workspaces are read-only.",
            json!({
                "project_id":uuid,
                "request_id":{"type":"string","format":"uuid","description":"Reuse the same request ID and input after a lost response. Consult get_operation for the durable receipt before deciding how to proceed."},
                "purpose":text,
                "action":{"enum":["write","delete"],"description":"write creates or atomically replaces a UTF-8 regular file within an existing parent directory. delete removes a regular file or empty directory. Both follow file roots, OS permissions, and Workspace protections."},
                "path":{"type":"string","description":"Absolute path within a configured file root. Symlinks are not followed. External, direct-folder and execution-only Workspace roots are protected. Deleting an ancestor of a protected path is refused."},
                "content":{"type":"string","description":"Required for write. The shared HTTP request limit is 4 MiB, including the JSON envelope."},
                "expected":{"type":"object","description":"Optional existing target identity from a previous snapshot for a best-effort conflict check."},
                "recursive":{"type":"boolean","default":false,"description":"delete only. Recursively remove a directory within the explicitly selected starting mount. Mounted descendants and branches whose mount boundary cannot be verified are preserved and reported as partial failures. Other branches can still be deleted."}
            }),
            &["request_id", "purpose", "action", "path"],
            true,
            "lvk:write",
        ),
        tool(
            "observe_process",
            "List and inspect processes on the LVK server. For processes started with run_process, standard output and standard error can also be read. For saved Workspace execution logs, use get_run(section=evidence).",
            json!({
                "project_id":uuid,
                "action":{"enum":["list","inspect","output"],"description":"list and inspect observe same-UID processes. output reads capture from an owned process started with run_process. Requires runtime read scope and enabled execution, independent of file permissions, roots, and current working directory."},
                "after_pid":{"type":"integer","minimum":0,"description":"For list, pass next_after_pid from the previous page."},
                "limit":{"type":"integer","minimum":1,"description":"For list, processes (default 50, capped at 100). For output, bytes (default 16384, capped at 65536)."},
                "identity":{"type":"string","description":"Process identity for inspect, as returned by list. Identity alone does not attest health or build provenance."},
                "process_id":{"type":"string","description":"Owned managed process ID for output."},
                "stream":{"enum":["stdout","stderr"],"description":"Captured stream for output. Output is volatile and may contain secrets."},
                "offset":{"type":"integer","minimum":0,"description":"Byte offset for output. Continue with next_offset."}
            }),
            &["action"],
            false,
            "lvk:runtime:read",
        ),
        tool(
            "run_process",
            "Run a command on the LVK server synchronously or asynchronously. Synchronous calls wait up to 30 seconds for completion and results. You can also set a maximum process lifetime.\n\nThe working directory cannot be inside a Workspace. Processes are not sandboxed.\n\nUse `observe_process` to check a process or read its output, `stop_process` to stop it and `self_restart` to restart LVK itself.",
            json!({
                "project_id":uuid,"request_id":uuid,"purpose":text,
                "executable":{"type":"string","description":"Absolute executable path or bare command name resolved using the inherited server PATH and standard OS lookup."},
                "args":{"type":"array","items":{"type":"string"},"description":"Arguments passed directly to the executable. Omit for no arguments."},
                "cwd":{"type":["string","null"],"default":"/","description":"Absolute working directory. Omit or use null for /."},
                "wait":{"type":"boolean","default":true,"description":"True (default) waits up to 30 seconds total for startup, exit and output. False returns after startup confirmation."},
                "lifetime_seconds":{"type":["integer","null"],"minimum":1,"default":null,"description":"Positive lifetime in seconds, independent of the response deadline. Omit or use null for unlimited lifetime. Expiry and stop_process target only the one PID started here. Descendants started through a wrapper may remain running."}
            }),
            &["request_id", "purpose", "executable"],
            true,
            "lvk:runtime:execute",
        ),
        tool(
            "stop_process",
            "Stop one process on the LVK server and confirm its exit. Use an observed process identity or an owned managed process ID. Sends SIGTERM by default and SIGKILL with force=true. Protected processes, including LVK, cannot be stopped. Waits up to 30 seconds after target and permission checks. Check get_operation and observe_process if the outcome is unconfirmed.",
            json!({"project_id":uuid,"request_id":uuid,"purpose":text,"identity":text,"force":{"type":"boolean","default":false}}),
            &["request_id", "purpose", "identity"],
            true,
            "lvk:runtime:execute",
        ),
    ]
}

pub(super) async fn workspace_paths(remote: &Remote) -> anyhow::Result<Vec<PathBuf>> {
    let paths: Vec<String> =
        sqlx::query_scalar("SELECT container_ref FROM workspaces WHERE container_ref IS NOT NULL")
            .fetch_all(&remote.pool)
            .await?;
    paths.into_iter().map(workspace_path).collect()
}

pub(super) fn workspace_path(container_ref: String) -> anyhow::Result<PathBuf> {
    let path = PathBuf::from(container_ref);
    match path.canonicalize() {
        Ok(path) => Ok(path),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && path.is_absolute() => {
            Ok(path)
        }
        Err(error) => Err(error.into()),
    }
}

#[cfg(target_os = "linux")]
async fn file_change_protected_paths(remote: &Remote) -> anyhow::Result<Vec<PathBuf>> {
    // Use the same stored placement and name fallback as Repo::worktree_dir.
    // Only resolve the container path. A missing worktree is still reserved.
    let paths: Vec<(String, Option<String>)> = sqlx::query_as(
        "SELECT w.container_ref, COALESCE(wr.worktree_name, r.name)
         FROM workspaces w
         JOIN workspace_repos wr ON wr.workspace_id = w.id
         JOIN repos r ON r.id = wr.repo_id
         WHERE w.container_ref IS NOT NULL AND w.container_ownership = 'managed'
           AND w.workspace_kind = 'worktree' AND w.usage = 'interactive'

         UNION ALL

         SELECT container_ref, NULL
         FROM workspaces
         WHERE container_ref IS NOT NULL AND
           (container_ownership = 'external' OR workspace_kind = 'direct_folder'
            OR usage = 'execution_only'
            OR EXISTS (SELECT 1 FROM workspace_assignments a WHERE a.workspace_id=workspaces.id))",
    )
    .fetch_all(&remote.pool)
    .await?;
    paths
        .into_iter()
        .map(|(container_ref, placement)| {
            let mut path = workspace_path(container_ref)?;
            if let Some(placement) = placement {
                path.push(placement);
            }
            Ok(path)
        })
        .collect()
}

pub(super) fn protect_workspace(
    target: &Path,
    workspaces: &[PathBuf],
    ancestors: bool,
) -> anyhow::Result<()> {
    preflight!(
        Category::Permission,
        !workspaces
            .iter()
            .any(|w| target.starts_with(w) || (ancestors && w.starts_with(target))),
        "Managed Workspace target refused; use its Workspace agent and existing controls"
    );
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Run {
    request_id: Uuid,
    purpose: String,
    executable: String,
    #[serde(default)]
    args: Vec<String>,
    cwd: Option<PathBuf>,
    #[serde(default = "wait_by_default")]
    wait: bool,
    lifetime_seconds: Option<u64>,
}
fn wait_by_default() -> bool {
    true
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Stop {
    request_id: Uuid,
    purpose: String,
    identity: String,
    #[serde(default)]
    force: bool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    request_id: Uuid,
    purpose: String,
    action: String,
    path: PathBuf,
    content: Option<String>,
    expected: Option<Value>,
    #[serde(default)]
    recursive: bool,
}

// Reuse durable attribution after server restart; a managed child never becomes unowned.
async fn stop_identity(
    remote: &Remote,
    owner: &str,
    project: Option<Uuid>,
    identity: &str,
) -> anyhow::Result<String> {
    use sqlx::Row;
    let row = sqlx::query("SELECT principal, project_id, result FROM remote_mcp_operations WHERE operation='run_process' AND json_valid(result) AND (json_extract(result,'$.identity')=? OR json_extract(result,'$.run_id')=?) ORDER BY created_at DESC LIMIT 1").bind(identity).bind(identity).fetch_optional(&remote.pool).await?;
    let Some(row) = row else {
        return Ok(identity.to_owned());
    };
    preflight!(
        Category::Permission,
        row.try_get::<&str, _>("principal")? == owner
            && row.try_get::<Option<Uuid>, _>("project_id")? == project,
        "Managed process belongs to another Project or owner"
    );
    let result: Value = serde_json::from_str(row.try_get::<&str, _>("result")?)?;
    Ok(result["identity"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("Managed identity unavailable; reobserve"))?
        .to_owned())
}

pub(super) async fn call(
    remote: &Remote,
    principal: &Principal,
    name: &str,
    mut input: Value,
    started: tokio::time::Instant,
) -> anyhow::Result<Value> {
    let deadline = started + std::time::Duration::from_secs(30);
    preflight!(
        Category::Permission,
        principal.allows("lvk:read") && principal.allows("lvk:runtime:read"),
        "Runtime read permission required"
    );
    let environment = remote
        .environment
        .as_ref()
        .ok_or_else(|| {
            super::errors::rejection_with_message(
                Category::Unavailable,
                "Runtime access unavailable",
            )
        })?
        .clone();
    let settings = environment
        .current_settings()
        .await
        .map_err(preflight_error)?;
    if name == "get_settings" {
        preflight!(
            Category::Validation,
            input == json!({"scope":"runtime"}),
            "Invalid capability arguments"
        );
        return Ok(
            json!({"scope":"runtime","settings":settings,"file_write_tools":true,"os_write_sandbox":false,"execution_cwd":"absolute, independent of file roots; managed Workspace cwd refused only at launch","output_persistence":"bounded memory; unavailable after restart","reference_data_only":true}),
        );
    }
    let project = input
        .as_object_mut()
        .and_then(|v| v.remove("project_id"))
        .map(serde_json::from_value::<Uuid>)
        .transpose()?;
    if let Some(id) = project {
        remote.require_project(id).await?;
    }
    let files = matches!(name, "query_filesystem" | "change_filesystem");
    preflight!(
        Category::Permission,
        if files {
            settings.files_enabled
        } else {
            settings.execution_enabled
        },
        if files {
            "Direct file access disabled by administrator"
        } else {
            "Program execution disabled by administrator"
        }
    );
    let mutation = matches!(
        name,
        "change_filesystem" | "run_process" | "stop_process" | "self_restart"
    );
    if mutation {
        preflight!(
            Category::Permission,
            principal.allows(if files {
                "lvk:write"
            } else {
                "lvk:runtime:execute"
            }),
            "Runtime mutation permission required"
        );
    }
    #[cfg(not(target_os = "linux"))]
    anyhow::bail!("Runtime access requires Linux");
    #[cfg(target_os = "linux")]
    {
        use super::{environment_files as fs, environment_process as ps};
        #[cfg(feature = "developer-runtime")]
        if name == "self_restart" {
            let args: super::self_restart::Bundle = arguments(input)?;
            return super::self_restart::start(args.bundle);
        }
        let owner = remote.principal_key(principal);
        let process_owner = json!([owner, project]).to_string();
        if name == "query_filesystem" {
            let action = input
                .as_object_mut()
                .and_then(|v| v.remove("action"))
                .and_then(|v| v.as_str().map(str::to_owned))
                .ok_or_else(|| {
                    super::errors::rejection_with_message(
                        Category::Validation,
                        "File action required",
                    )
                })?;
            let path = input["path"].as_str().ok_or_else(|| {
                super::errors::rejection_with_message(
                    Category::Validation,
                    "Absolute path required",
                )
            })?;
            let (root, relative) = fs::resolve(&settings.file_roots, Path::new(path))?;
            let absolute = root.join(&relative);
            if matches!(action.as_str(), "glob" | "grep") {
                input
                    .as_object_mut()
                    .expect("validated object")
                    .remove("path");
            } else {
                input["path"] = json!(relative);
            }
            return tokio::task::spawn_blocking(move || {
                let mut result = match action.as_str() {
                    "list" => fs::list(&root, input)?,
                    "read" => fs::read(&root, input)?,
                    "glob" | "grep" => super::environment_search::search(
                        &root,
                        &relative,
                        action == "grep",
                        project,
                        input,
                    )?,
                    _ => anyhow::bail!("Unknown file query action"),
                };
                result["path"] = json!(absolute);
                Ok(result)
            })
            .await?;
        }
        if name == "observe_process" {
            let action = input
                .as_object_mut()
                .and_then(|v| v.remove("action"))
                .and_then(|v| v.as_str().map(str::to_owned))
                .ok_or_else(|| {
                    super::errors::rejection_with_message(
                        Category::Validation,
                        "Process action required",
                    )
                })?;
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct List {
                #[serde(default)]
                after_pid: u32,
                #[serde(default = "list_limit")]
                limit: usize,
            }
            fn list_limit() -> usize {
                50
            }
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Inspect {
                identity: String,
            }
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Output {
                process_id: String,
                stream: String,
                #[serde(default)]
                offset: u64,
                #[serde(default = "output_limit")]
                limit: usize,
            }
            fn output_limit() -> usize {
                16384
            }
            return match action.as_str() {
                "list" => {
                    let a: List = arguments(input)?;
                    preflight!(
                        Category::Validation,
                        a.limit > 0,
                        "Process list limit must be positive"
                    );
                    ps::list(a.after_pid, a.limit.min(100))
                }
                "inspect" => {
                    let a: Inspect = arguments(input)?;
                    ps::inspect(&a.identity)
                }
                "output" => {
                    let a: Output = arguments(input)?;
                    preflight!(
                        Category::Validation,
                        a.limit > 0,
                        "Output page limit must be positive"
                    );
                    environment.processes.output(
                        &process_owner,
                        &a.process_id,
                        &a.stream,
                        a.offset,
                        a.limit.min(65536),
                    )
                }
                _ => anyhow::bail!("Unknown process observation action"),
            };
        }
        preflight!(Category::Validation, mutation, "Unknown runtime operation");
        let mut wait = false;
        let (request, purpose, target, stop_target) = match name {
            "change_filesystem" => {
                let a: Change = arguments(input.clone())?;
                preflight!(
                    Category::Validation,
                    matches!(a.action.as_str(), "write" | "delete"),
                    "Unknown file change action"
                );
                preflight!(
                    Category::Validation,
                    a.action != "write" || a.content.is_some(),
                    "Write content required"
                );
                preflight!(
                    Category::Validation,
                    a.action != "delete" || a.content.is_none(),
                    "Delete cannot include content"
                );
                preflight!(
                    Category::Validation,
                    a.action != "write" || !a.recursive,
                    "Write cannot be recursive"
                );
                fs::resolve(&settings.file_roots, &a.path)?;
                (
                    a.request_id,
                    a.purpose,
                    json!({"action":a.action,"path":a.path}),
                    None,
                )
            }
            "run_process" => {
                let a: Run = arguments(input.clone())?;
                wait = a.wait;
                preflight!(
                    Category::Validation,
                    !a.executable.is_empty()
                        && !a.executable.contains('\0')
                        && (Path::new(&a.executable).is_absolute() || !a.executable.contains('/')),
                    "Executable must be an absolute path or a bare command name"
                );
                preflight!(
                    Category::Validation,
                    a.cwd.as_ref().is_none_or(|cwd| cwd.is_absolute()
                        && !cwd.components().any(|c| c == Component::ParentDir)),
                    "cwd must be absolute without traversal"
                );
                (
                    a.request_id,
                    a.purpose,
                    json!({"cwd":a.cwd,"executable":a.executable,"argument_count":a.args.len()}),
                    None,
                )
            }
            _ => {
                let a: Stop = arguments(input.clone())?;
                (
                    a.request_id,
                    a.purpose,
                    json!({"identity":a.identity,"force":a.force}),
                    Some((a.identity, a.force)),
                )
            }
        };
        preflight!(
            Category::Validation,
            !purpose.trim().is_empty() && purpose.len() <= 1000,
            "Purpose required (at most 1000 bytes)"
        );
        // Resolve the target before starting the receipt wait. Keep any rejection
        // as the operation result so the same request ID can still read it back.
        let stop_target = match stop_target {
            Some((identity, force)) => Some((
                stop_identity(remote, &owner, project, &identity)
                    .await
                    .map_err(preflight_error)
                    .and_then(|identity| {
                        environment
                            .processes
                            .prepare_stop(&process_owner, &identity)
                    }),
                force,
            )),
            None => None,
        };
        let owned = remote.clone();
        let operation = name.to_owned();
        let original = json!({"project_id":project,"arguments":input});
        let observer = environment.clone();
        let observer_owner = process_owner.clone();
        let operations = remote.operations();
        let principal_key = owner.clone();
        let targets =
            json!({"purpose":purpose,"target":target,"arguments":"omitted; input hash retained"});
        let execute = move |operation_id, confirmation_deadline| async move {
            let result = async {
                let current = environment
                    .current_settings()
                    .await
                    .map_err(preflight_error)?;
                preflight!(
                    Category::Permission,
                    if operation == "change_filesystem" {
                        current.files_enabled && current.file_roots == settings.file_roots
                    } else {
                        current.execution_enabled
                    },
                    "Runtime permission changed; submit a new deliberate request"
                );
                match operation.as_str() {
                    "change_filesystem" => {
                        let a: Change = arguments(input)?;
                        let paths = file_change_protected_paths(&owned)
                            .await
                            .map_err(preflight_error)?;
                        tokio::task::spawn_blocking(move || {
                            fs::change(
                                &settings.file_roots,
                                &paths,
                                &a.action,
                                &a.path,
                                a.content.as_deref(),
                                a.expected.as_ref(),
                                a.recursive,
                            )
                        })
                        .await?
                        .map_err(|error| {
                            anyhow::Error::from(super::errors::diagnostic(&error, false))
                        })
                    }
                    "run_process" => {
                        let a: Run = arguments(input)?;
                        let workspaces = workspace_paths(&owned).await.map_err(preflight_error)?;
                        environment
                            .processes
                            .run_audited(
                                &process_owner,
                                a.executable.into(),
                                a.args,
                                a.cwd.unwrap_or_else(|| PathBuf::from("/")),
                                a.lifetime_seconds,
                                Some((owned.pool.clone(), owner.clone(), operation_id)),
                                workspaces,
                            )
                            .await
                    }
                    _ => {
                        let (prepared, force) = stop_target.expect("stop target resolved");
                        let (result, handle) = prepared?.signal(force)?;
                        let Some(handle) = handle else {
                            return Ok(result);
                        };
                        use super::operations::{Observation, confirm};
                        let (status, mut result) = confirm(confirmation_deadline, || {
                            let mut result = result.clone();
                            let observed = match ps::pidfd_exited(&handle) {
                                Ok(true) => {
                                    result["stopped"] = json!(true);
                                    Observation::Reached(result)
                                }
                                Ok(false) => Observation::Pending(result),
                                Err(_) => Observation::Unconfirmed(result),
                            };
                            std::future::ready(observed)
                        })
                        .await;
                        if status != "succeeded" {
                            result["status"] = json!(status);
                        }
                        Ok(result)
                    }
                }
            }
            .await;
            match result {
                Ok(value) if value["status"] == "failed" => ("failed", value),
                Ok(value) if value["status"] == "uncertain" => ("uncertain", value),
                Ok(value) => ("succeeded", value),
                Err(error) => {
                    let diagnostic = super::errors::diagnostic(&error, true);
                    let mut message = super::errors::message(&error);
                    if let Some(path) = error.downcast_ref::<ps::SpawnSearchPath>() {
                        message = format!("{message} ({path})");
                    }
                    (
                        if diagnostic.outcome == utils::mcp_error::Outcome::Failed {
                            "failed"
                        } else {
                            "uncertain"
                        },
                        json!({"message":message,"error":diagnostic.value()}),
                    )
                }
            }
        };
        if name == "stop_process" {
            return remote
                .submit_confirmed(
                    &principal_key,
                    request,
                    project,
                    name,
                    original,
                    targets,
                    execute,
                )
                .await;
        }
        if name != "run_process" {
            let receipt = operations
                .submit_and_wait(
                    principal_key,
                    request,
                    project,
                    name.to_owned(),
                    original,
                    targets,
                    move |id| execute(id, deadline),
                )
                .await?;
            return Ok(remote.receipt_value(receipt));
        }
        let (receipt, timed_out) = operations
            .submit_and_wait_until(
                &principal_key,
                request,
                project,
                name,
                original,
                targets,
                deadline,
                execute,
            )
            .await?;
        let mut response = receipt.map_or_else(
            || json!({"request_id":request,"operation":name}),
            |receipt| remote.receipt_value(receipt),
        );
        if response["status"] != "succeeded" {
            if timed_out {
                super::operations::mark_timeout(&mut response, "run_process");
                response["outcome"] = json!("unknown");
            }
            if timed_out || response["status"] == "uncertain" {
                response["read_back"] = json!("get_operation");
                response["recovery"] = json!("get_operation");
            }
        } else if wait {
            let observed = match response["result"]["run_id"].as_str() {
                Some(id) => {
                    observer
                        .processes
                        .wait_output(&observer_owner, id, deadline)
                        .await
                }
                None => None,
            };
            let status = match observed {
                Some((process, timed_out)) => {
                    let unknown = process["state"] == "unknown";
                    response["process"] = process;
                    if unknown {
                        "unavailable"
                    } else if timed_out {
                        "timed_out"
                    } else {
                        "completed"
                    }
                }
                None => "unavailable",
            };
            response["wait_status"] = json!(status);
            if status != "completed" {
                response["read_back"] = json!("observe_process");
            }
            if status == "unavailable" {
                response["observation"] =
                    json!({"state":"unknown","observed_at":chrono::Utc::now()});
            }
        }
        Ok(response)
    }
}

#[cfg(test)]
mod error_contract_tests {
    use super::*;

    #[test]
    fn remote_process_contract_distinguishes_file_roots_from_sandbox() {
        let tools = tools();
        let process = tools
            .iter()
            .find(|tool| tool.name == "run_process")
            .unwrap();
        let description = process.description.as_deref().unwrap();
        assert!(description.contains("Processes are not sandboxed."));
        assert!(description.contains("up to 30 seconds"));
        assert!(description.contains("`stop_process` to stop it"));
        let schema = serde_json::to_value(&process.input_schema).unwrap();
        assert_eq!(
            schema["required"],
            json!(["request_id", "purpose", "executable"])
        );
        assert_eq!(schema["properties"]["cwd"]["default"], "/");
        assert_eq!(
            schema["properties"]["cwd"]["type"],
            json!(["string", "null"])
        );
        assert_eq!(schema["properties"]["wait"]["default"], true);
        let lifetime = &schema["properties"]["lifetime_seconds"];
        assert_eq!(lifetime["type"], json!(["integer", "null"]));
        assert_eq!(lifetime["minimum"], 1);
        assert!(lifetime.get("maximum").is_none());
        assert!(
            lifetime["description"]
                .as_str()
                .unwrap()
                .contains("one PID")
        );
        assert!(schema["properties"]["args"].get("maxItems").is_none());
        assert!(!description.contains("resource coordination"));
        assert!(tools.iter().any(|tool| tool.name == "query_filesystem"));
    }

    #[test]
    fn preflight_rejections_preserve_category_and_safe_explanation() {
        let error = RuntimeAccessSettings {
            file_roots: vec![],
            ..Default::default()
        }
        .validate_paths()
        .unwrap_err();
        let diagnostic = super::super::errors::diagnostic(&error, true);
        assert_eq!(diagnostic.category, Category::Validation);
        assert_eq!(diagnostic.outcome, utils::mcp_error::Outcome::Failed);
        assert_eq!(
            super::super::errors::message(&error),
            "Configure 1 to 64 file roots"
        );

        let error = protect_workspace(
            Path::new("/managed/file"),
            &[PathBuf::from("/managed")],
            false,
        )
        .unwrap_err();
        let diagnostic = super::super::errors::diagnostic(&error, true);
        assert_eq!(diagnostic.category, Category::Permission);
        assert_eq!(diagnostic.outcome, utils::mcp_error::Outcome::Failed);
    }

    #[test]
    fn preflight_io_classification_does_not_expose_private_diagnostics() {
        let error = preflight_error(std::io::Error::other("private-token /host/path").into());
        let diagnostic = super::super::errors::diagnostic(&error, true);
        assert_eq!(diagnostic.outcome, utils::mcp_error::Outcome::Failed);
        assert!(!diagnostic.value().to_string().contains("private-token"));
        // The same generic error after a possible side effect must stay unknown.
        let diagnostic =
            super::super::errors::diagnostic(&anyhow::anyhow!("process_pid_unavailable"), true);
        assert_eq!(diagnostic.outcome, utils::mcp_error::Outcome::Unknown);
    }
}
