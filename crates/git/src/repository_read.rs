//! Typed, bounded local Git exploration. Callers resolve and authorise registered
//! repository/workspace roots. No checkout, subprocess, filters or object writes.
use std::{
    collections::{BTreeSet, HashMap},
    io::{ErrorKind, Read},
    mem::size_of,
    path::Path,
    time::{Duration, Instant},
};

use anyhow::{Result, ensure};
use git2::{AttrCheckFlags, AttrValue, Oid, Repository, Tree};
use hmac::{Hmac, Mac};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use utils::mcp_error::{Category, Diagnostic, Outcome};
use uuid::Uuid;

use crate::reference::{Content, MAX_REFERENCE_BYTES, allowed_path};

pub const OUTPUT: usize = 64 * 1024;
// Bound simultaneously retained allocations, not the number of objects visited.
const PATH_MEMORY: usize = 32 * 1024 * 1024;
const ATTRIBUTE_MEMORY: usize = 8 * 1024 * 1024;
const TEXT_BUFFER: usize = 4 * 1024 * 1024;
// A patch or line count can hold two inputs and Git's edit script at once.
const DIFF_BUFFER: usize = MAX_REFERENCE_BYTES;
pub const DEADLINE: Duration = Duration::from_secs(5);
pub const FINALIZE: Duration = Duration::from_secs(1);
const CURSOR_VERSION: u8 = 2;

struct Execution<'a> {
    started: Instant,
    duration: Duration,
    cancelled: &'a dyn Fn() -> bool,
    metadata_bytes: usize,
    #[cfg(test)]
    force_expired: Option<&'a dyn Fn() -> bool>,
}

impl Execution<'_> {
    fn expired(&self) -> bool {
        #[cfg(test)]
        if self.force_expired.is_some_and(|expired| expired()) {
            return true;
        }
        self.started.elapsed() >= self.duration
    }

    fn check_cancelled(&self) -> Result<()> {
        if (self.cancelled)() {
            return Err(unavailable("Repository query cancelled").into());
        }
        Ok(())
    }

    fn check_work(&self) -> Result<()> {
        self.check_cancelled()?;
        if self.expired() {
            return Err(no_progress());
        }
        Ok(())
    }

    fn check_finalize(&self) -> Result<()> {
        self.check_cancelled()?;
        if self.started.elapsed() >= self.duration.saturating_add(FINALIZE) {
            return Err(unavailable(
                "Repository query time_limit expired during final verification",
            )
            .into());
        }
        Ok(())
    }
}

fn unavailable(message: &'static str) -> Diagnostic {
    let mut diagnostic = Diagnostic::new(Category::Unavailable, Outcome::Failed);
    diagnostic.message = message;
    diagnostic
}

fn no_progress() -> anyhow::Error {
    unavailable("Repository query time_limit reached without progress; narrow the request").into()
}

fn charge_path(retained: &mut usize, path: &str) -> Result<()> {
    *retained += size_of::<String>() + path.len();
    if *retained > PATH_MEMORY {
        return Err(path_memory_error());
    }
    Ok(())
}

/// The public source is an allowlisted product resource, never a host path.
/// Keep the existing Project request shape intact for older clients.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum QueryRequest {
    Project(Request),
    Bundled(BundledRequest),
}

impl JsonSchema for QueryRequest {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "QueryRequest".into()
    }

    fn json_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({
            "type": "object",
            "anyOf": [generator.subschema_for::<Request>(), generator.subschema_for::<BundledRequest>()]
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BundledSource {
    Lvk,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BundledRequest {
    pub source: BundledSource,
    /// Omit to read the commit shipped with the running binary. Historical
    /// investigation may select an explicit commit; Workspace mode is rejected.
    pub target: Option<Target>,
    pub operation: Operation,
    /// Maximum result items per page, from 1 to 50 (default 20). The 64 KiB budget covers structuredContent, including exclusions. Duplicated and re-escaped JSON can make the transport payload roughly twice as large or more.
    #[serde(default = "default_limit")]
    #[schemars(range(min = 1, max = 50))]
    pub limit: usize,
    /// Repeat the original request with next_cursor to continue. Cursors expire on server restart.
    pub cursor: Option<String>,
    /// Optional response revision. Workspace reads are non-atomic; restart on a mismatch.
    pub expected_revision: Option<String>,
}

impl From<Request> for QueryRequest {
    fn from(request: Request) -> Self {
        Self::Project(request)
    }
}

impl QueryRequest {
    /// Safe input diagnostics are also available before the stdio HTTP hop.
    pub fn validate_grep(&self) -> Result<(), Diagnostic> {
        let op = match self {
            Self::Project(request) => &request.operation,
            Self::Bundled(request) => &request.operation,
        };
        if let Operation::Grep {
            query,
            syntax,
            case_sensitive,
            context_lines,
            filter,
            ..
        } = op
        {
            let _ = filter.matcher()?;
            let _ = grep_regex(query, syntax, *case_sensitive, *context_lines)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Request {
    /// Project UUID or key at the MCP entry point.
    #[schemars(with = "String")]
    pub project_id: Uuid,
    pub repository_id: Uuid,
    pub target: Target,
    pub operation: Operation,
    /// Maximum result items per page, from 1 to 50 (default 20). The 64 KiB budget covers structuredContent, including exclusions. Duplicated and re-escaped JSON can make the transport payload roughly twice as large or more.
    #[serde(default = "default_limit")]
    #[schemars(range(min = 1, max = 50))]
    pub limit: usize,
    /// Repeat the original request with next_cursor to continue. Cursors expire on server restart.
    pub cursor: Option<String>,
    /// Optional response revision. Workspace reads are non-atomic; restart on a mismatch.
    pub expected_revision: Option<String>,
}
fn default_limit() -> usize {
    20
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum Target {
    Commit { r#ref: String },
    Workspace { workspace_id: Uuid },
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Operation {
    /// List eligible file paths. Use filter.glob for glob exploration.
    List {
        #[serde(default)]
        filter: Filter,
    },
    /// Supply path/start_line/end_line or an ordered array of ranges. Lines start at 1 and end is inclusive.
    /// Results report range_index (1-based), actual_start_line, actual_end_line, total_lines and content revision.
    /// A line_fragment gives the half-open UTF-8 byte span and line_complete for a partial line.
    /// With next_cursor, repeat the original range arguments.
    Read {
        #[serde(default, skip_serializing_if = "String::is_empty")]
        path: String,
        #[serde(default)]
        start_line: usize,
        #[serde(default)]
        end_line: usize,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        ranges: Vec<ReadRange>,
    },
    /// Check complete, search_complete, exclusions and stop_reason before treating results as exhaustive.
    Grep {
        /// Search text or regular expression, 1–1024 UTF-8 bytes with no line breaks.
        query: String,
        syntax: Syntax,
        case_sensitive: bool,
        /// Return match content, matching paths or match counts per matching file.
        output: Output,
        #[serde(default)]
        #[schemars(range(max = 2))]
        context_lines: usize,
        #[serde(default)]
        filter: Filter,
    },
    /// Topological/time order, fixed head; base hides its reachable history.
    Log { base: Option<String> },
    /// Commit diff uses direct or merge_base. With no base, use the selected end's parent (root: empty tree).
    /// Supply parent when the selected end is a merge and base is omitted. Workspace diff uses worktree or
    /// workspace_target with end and parent omitted. workspace_target uses the recorded target's merge base.
    Diff {
        base: Option<String>,
        end: Option<String>,
        comparison: Comparison,
        parent: Option<usize>,
        path: Option<String>,
        /// For a pathless diff, summary returns one result and reports unscanned files on timeout. Files returns pageable line counts.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stats: Option<DiffStatsMode>,
    },
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReadRange {
    pub path: String,
    pub start_line: usize,
    pub end_line: usize,
    /// Content revision from a query_repository read or grep item, not the page revision.
    pub expected_revision: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Syntax {
    Literal,
    Regex,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Output {
    Content,
    Files,
    Count,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Comparison {
    Direct,
    MergeBase,
    Worktree,
    WorkspaceTarget,
}
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DiffStatsMode {
    Summary,
    Files,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Filter {
    pub directory_prefix: Option<String>,
    pub filename_contains: Option<String>,
    /// Repository-relative glob; * does not cross /, ** does. Case-sensitive.
    pub glob: Option<String>,
}
impl Filter {
    fn matcher(&self) -> Result<PathMatcher<'_>, Diagnostic> {
        if self
            .directory_prefix
            .as_ref()
            .is_some_and(|p| !allowed_path(p))
        {
            return Err(validation(
                "filter.directory_prefix must be a safe repository-relative directory",
            ));
        }
        if self
            .filename_contains
            .as_ref()
            .is_some_and(|p| p.is_empty() || p.len() > 255 || p.contains(['/', '\\', '\0']))
        {
            return Err(validation(
                "filter.filename_contains must be 1–255 bytes without path separators or NUL",
            ));
        }
        let glob = self
            .glob
            .as_ref()
            .map(|p| {
                if p.len() > 1024 || p.starts_with('/') || p.contains(['\\', '\0'])
                    || p.split('/').any(|x| x == "..")
                {
                    return Err(validation("filter.glob must be repository-relative, at most 1024 bytes, and contain no parent traversal, backslash or NUL"));
                }
                Ok(globset::GlobBuilder::new(p)
                    .literal_separator(true)
                    .build().map_err(|_| validation("filter.glob has invalid glob syntax"))?
                    .compile_matcher())
            })
            .transpose()?;
        Ok(PathMatcher {
            directory: self.directory_prefix.as_deref(),
            filename: self.filename_contains.as_deref(),
            glob,
        })
    }
}

struct PathMatcher<'a> {
    directory: Option<&'a str>,
    filename: Option<&'a str>,
    glob: Option<globset::GlobMatcher>,
}

fn inside(path: &str, directory: &str) -> bool {
    path.strip_prefix(directory)
        .is_some_and(|tail| tail.starts_with('/'))
}

impl PathMatcher<'_> {
    fn matches(&self, path: &str) -> bool {
        self.directory
            .is_none_or(|directory| inside(path, directory))
            && self
                .filename
                .is_none_or(|name| path.rsplit('/').next().unwrap_or(path).contains(name))
            && self.glob.as_ref().is_none_or(|glob| glob.is_match(path))
    }

    fn may_descend(&self, path: &str) -> bool {
        self.directory.is_none_or(|directory| {
            directory == path || inside(path, directory) || inside(directory, path)
        })
    }
}

struct Candidates {
    paths: Vec<String>,
    retained: usize,
    limit: usize,
}

impl Candidates {
    fn new(limit: usize) -> Self {
        Self {
            paths: Vec::new(),
            retained: 0,
            limit,
        }
    }

    fn push(&mut self, path: String) -> Result<()> {
        // Charge both the owned string buffers and spare Vec capacity.
        let retained = self.retained + path.capacity();
        let max_slots = self.limit.saturating_sub(retained) / size_of::<String>();
        if self.paths.len() >= max_slots {
            return Err(path_memory_error());
        }
        if self.paths.capacity() > max_slots {
            self.paths.shrink_to(max_slots);
            if self.paths.capacity() > max_slots {
                return Err(path_memory_error());
            }
        }
        if self.paths.len() == self.paths.capacity() {
            let increment = self.paths.len().max(4).min(max_slots - self.paths.len());
            self.paths
                .try_reserve_exact(increment)
                .map_err(|_| path_memory_error())?;
        }
        self.retained = retained;
        self.paths.push(path);
        Ok(())
    }

    fn finish(mut self) -> Vec<String> {
        self.paths.sort_unstable();
        self.paths.dedup();
        self.paths
    }
}

fn path_memory_error() -> anyhow::Error {
    unavailable("Repository path working set exceeds available query memory; narrow the request")
        .into()
}

fn validation(message: &'static str) -> Diagnostic {
    let mut diagnostic = Diagnostic::new(Category::Validation, Outcome::Failed);
    diagnostic.message = message;
    diagnostic
}

fn grep_regex(
    query: &str,
    syntax: &Syntax,
    case_sensitive: bool,
    context_lines: usize,
) -> Result<regex::Regex, Diagnostic> {
    if context_lines > 2 {
        return Err(validation("context_lines must be between 0 and 2"));
    }
    if query.is_empty() || query.len() > 1024 || query.contains(['\n', '\r']) {
        return Err(validation(
            "query must contain 1–1024 UTF-8 bytes without CR or LF",
        ));
    }
    let pattern = match syntax {
        Syntax::Literal => regex::escape(query),
        Syntax::Regex => query.to_owned(),
    };
    regex::RegexBuilder::new(&pattern)
        .case_insensitive(!case_sensitive)
        .size_limit(1024 * 1024)
        .dfa_size_limit(1024 * 1024)
        .build()
        .map_err(|_| {
            validation("query must be a valid regular expression within the grep complexity limit")
        })
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Cursor {
    signature: String,
    exclusions: usize,
    skip_empty: bool,
    partial_count: usize,
    version: u8,
    query: String,
    head: String,
    base: Option<String>,
    end: String,
    revision: String,
    file: usize,
    item: usize,
    byte: usize,
    content_revision: Option<String>,
    range_failed: bool,
}
impl Cursor {
    fn signature(&self) -> Result<String> {
        static KEY: std::sync::OnceLock<[u8; 16]> = std::sync::OnceLock::new();
        let key = KEY.get_or_init(|| *Uuid::new_v4().as_bytes());
        let fields = serde_json::to_vec(&(
            self.version,
            self.exclusions,
            self.skip_empty,
            self.partial_count,
            &self.query,
            &self.head,
            &self.base,
            &self.end,
            &self.revision,
            self.file,
            self.item,
            self.byte,
            &self.content_revision,
            self.range_failed,
        ))?;
        let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC key");
        mac.update(&fields);
        Ok(format!("{:x}", mac.finalize().into_bytes()))
    }

    fn encode(mut self) -> Result<String> {
        self.signature = self.signature()?;
        Ok(serde_json::to_string(&self)?)
    }
}
fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn resolve(repo: &Repository, value: &str) -> Result<Oid> {
    ensure!(
        !value.is_empty() && value.len() <= 1024 && !value.contains(['\0', '\n', '\r']),
        "Invalid ref"
    );
    // Do not expose revparse's expression/regex/reflog language as another
    // query engine. Only local named refs, HEAD and complete commit OIDs.
    if value == "HEAD" {
        return Ok(repo.head()?.peel_to_commit()?.id());
    }
    if value.len() == 40 && value.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Ok(repo.find_commit(Oid::from_str(value)?)?.id());
    }
    let names = if value.starts_with("refs/") {
        vec![value.to_owned()]
    } else {
        vec![
            format!("refs/heads/{value}"),
            format!("refs/remotes/{value}"),
            format!("refs/tags/{value}"),
        ]
    };
    for name in names {
        ensure!(
            git2::Reference::is_valid_name(&name),
            "Invalid local ref name"
        );
        match repo.find_reference(&name) {
            Ok(reference) => return Ok(reference.peel_to_commit()?.id()),
            Err(error) if error.code() == git2::ErrorCode::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    anyhow::bail!("Unknown local ref; supply a branch, tag, HEAD or full commit SHA")
}
// Callers pass an eligible source path or an internally derived .gitattributes path.
fn tree_entry(tree: Option<&Tree<'_>>, path: &str) -> Result<Option<git2::TreeEntry<'static>>> {
    let Some(tree) = tree else {
        return Ok(None);
    };
    match tree.get_path(Path::new(path)) {
        Ok(entry) => Ok(Some(entry)),
        Err(e) if e.code() == git2::ErrorCode::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn text_content(bytes: Vec<u8>) -> Content {
    if bytes.contains(&0) {
        return Content::Binary;
    }
    String::from_utf8(bytes).map_or(Content::Binary, Content::Text)
}

fn scan_tree(
    repo: &Repository,
    tree: Option<&Tree<'_>>,
    path: &str,
    cap: usize,
) -> Result<(Content, usize)> {
    let Some(entry) = tree_entry(tree, path)? else {
        return Ok((Content::Missing, 0));
    };
    if !matches!(entry.filemode(), 0o100644 | 0o100755) {
        return Ok((Content::Unsupported, 0));
    }
    scan_blob(repo, entry.id(), cap)
}

fn scan_blob(repo: &Repository, id: Oid, cap: usize) -> Result<(Content, usize)> {
    Ok(crate::snapshot::read_regular_blob(repo, id, cap, |bytes| {
        let content = if bytes.contains(&0) {
            Content::Binary
        } else {
            std::str::from_utf8(bytes)
                .map_or(Content::Binary, |text| Content::Text(text.to_owned()))
        };
        (content, bytes.len())
    })?
    .unwrap_or((Content::TooLarge, 0)))
}

fn scan_worktree(
    root: &Path,
    path: &str,
    cap: usize,
    execution: &Execution<'_>,
) -> Result<(Content, usize)> {
    let Some((mut file, size)) = utils::reference_file::open_regular(root, Path::new(path))? else {
        return Ok((Content::Missing, 0));
    };
    if size > cap as u64 {
        return Ok((Content::TooLarge, 0));
    }
    let mut bytes = Vec::with_capacity(size as usize);
    let mut chunk = [0u8; 32 * 1024];
    while bytes.len() <= cap {
        execution.check_cancelled()?;
        // The calling loop decides whether prior progress can be returned on expiry.
        if execution.expired() {
            return Err(no_progress());
        }
        let remaining = chunk.len().min(cap + 1 - bytes.len());
        match file.read(&mut chunk[..remaining]) {
            Ok(0) => {
                let length = bytes.len();
                return Ok((text_content(bytes), length));
            }
            Ok(count) => bytes.extend_from_slice(&chunk[..count]),
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(error) => return Err(error.into()),
        }
    }
    Ok((Content::TooLarge, 0))
}

fn tree_paths(
    tree: &Tree<'_>,
    matcher: &PathMatcher<'_>,
    execution: &Execution<'_>,
    limit: usize,
) -> Result<Vec<String>> {
    let mut candidates = Candidates::new(limit);
    let mut stopped = None;
    let walked = tree.walk(git2::TreeWalkMode::PreOrder, |root, entry| {
        let result = (|| {
            execution.check_work()?;
            let name = entry
                .name()
                .ok_or_else(|| validation("Non-UTF-8 repository path"))?;
            let path = format!("{root}{name}");
            if !allowed_path(&path)
                || (entry.kind() == Some(git2::ObjectType::Tree) && !matcher.may_descend(&path))
            {
                return Ok(git2::TreeWalkResult::Skip);
            }
            if matches!(entry.filemode(), 0o100644 | 0o100755) && matcher.matches(&path) {
                candidates.push(path)?;
            }
            Ok(git2::TreeWalkResult::Ok)
        })();
        result.unwrap_or_else(|error| {
            stopped = Some(error);
            git2::TreeWalkResult::Abort
        })
    });
    if let Some(error) = stopped {
        return Err(error);
    }
    walked?;
    Ok(candidates.finish())
}

/// One repository/index open per observation.
struct WorkspaceReader {
    root: std::path::PathBuf,
    repo: Repository,
    index: git2::Index,
}
impl WorkspaceReader {
    fn open(root: &Path, check: impl Fn() -> Result<()>) -> Result<Self> {
        let repo = Repository::open(root)?;
        let index = repo.index()?;
        check()?;
        Ok(Self {
            root: root.to_owned(),
            repo,
            index,
        })
    }

    fn scan(&self, path: &str, cap: usize, execution: &Execution<'_>) -> Result<(Content, usize)> {
        ensure!(allowed_path(path), "Private or invalid path");
        let stage_zero = self.index.get_path(Path::new(path), 0);
        if !stage_zero
            .as_ref()
            .is_some_and(|entry| matches!(entry.mode, 0o100644 | 0o100755))
            && (1..=3).any(|stage| {
                self.index
                    .get_path(Path::new(path), stage)
                    .is_some_and(|entry| matches!(entry.mode, 0o100644 | 0o100755))
            })
        {
            let entry =
                stage_zero.ok_or_else(|| anyhow::anyhow!("Untracked or conflicted path"))?;
            if !matches!(entry.mode, 0o100644 | 0o100755) {
                return Ok((Content::Unsupported, 0));
            }
        }
        scan_worktree(&self.root, path, cap, execution)
    }

    fn paths_and_revision(
        &self,
        matcher: Option<&PathMatcher<'_>>,
        check: impl Fn() -> Result<()>,
        limit: usize,
    ) -> Result<(Vec<String>, String)> {
        let mut candidates = Candidates::new(limit);
        let revision = self.observe_workspace(check, |path| {
            if matcher.is_none_or(|matcher| matcher.matches(path)) {
                candidates.push(path.to_owned())?;
            }
            Ok(())
        })?;
        Ok((candidates.finish(), revision))
    }

    fn observe_workspace(
        &self,
        check: impl Fn() -> Result<()>,
        mut on_path: impl FnMut(&str) -> Result<()>,
    ) -> Result<String> {
        let mut revision = self.start_observation(&check)?;
        // Observe the whole workspace even when the caller only collects matching paths.
        let mut observe = |path: &str, revision: &mut Sha256| -> Result<()> {
            if allowed_path(path) {
                self.observe_path(revision, path)?;
                on_path(path)?;
            }
            Ok(())
        };
        revision.update(b"index\0");
        for entry in self.index.iter() {
            check()?;
            let path = std::str::from_utf8(&entry.path)?;
            if matches!(entry.mode, 0o100644 | 0o100755) {
                observe(path, &mut revision)?;
            }
        }
        let mut options = git2::StatusOptions::new();
        options
            .include_untracked(true)
            .recurse_untracked_dirs(true)
            .include_ignored(false)
            .update_index(false);
        let statuses = self.repo.statuses(Some(&mut options))?;
        check()?;
        revision.update(b"status\0");
        for entry in statuses.iter() {
            check()?;
            if let Some(path) = entry.path() {
                observe(path, &mut revision)?;
            }
        }
        Ok(format!("{:x}", revision.finalize()))
    }

    fn start_observation(&self, check: impl Fn() -> Result<()>) -> Result<Sha256> {
        let mut h = Sha256::new();
        h.update(self.repo.head()?.peel_to_commit()?.id().as_bytes());
        if let Some(p) = self.index.path() {
            let mut file = std::fs::File::open(p)?;
            let mut buffer = [0; 32 * 1024];
            loop {
                check()?;
                let read = file.read(&mut buffer)?;
                if read == 0 {
                    break;
                }
                h.update(&buffer[..read]);
            }
        }
        Ok(h)
    }

    fn observe_path(&self, h: &mut Sha256, path: &str) -> Result<()> {
        // Metadata observation is non-atomic. ctime catches same-size restored-mtime edits.
        h.update(path.as_bytes());
        h.update([0]);
        match std::fs::symlink_metadata(self.root.join(path)) {
            Ok(m) => {
                h.update(format!(
                    "{}:{:?}:{:?}",
                    m.len(),
                    m.modified()?,
                    m.file_type()
                ));
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    h.update(format!(
                        "{}:{}:{}:{}",
                        m.ino(),
                        m.ctime(),
                        m.ctime_nsec(),
                        m.mode()
                    ));
                }
            }
            Err(e) if e.kind() == ErrorKind::NotFound => h.update(b"missing"),
            Err(e) => return Err(e.into()),
        }
        h.update([0]);
        Ok(())
    }

    fn observed_revision(
        &self,
        paths: impl IntoIterator<Item = impl AsRef<str>>,
        check: impl Fn() -> Result<()>,
    ) -> Result<String> {
        let mut h = self.start_observation(&check)?;
        for path in paths {
            check()?;
            self.observe_path(&mut h, path.as_ref())?;
        }
        Ok(format!("{:x}", h.finalize()))
    }

    fn scan_attribute(&self, path: &str, execution: &Execution<'_>) -> Result<(Content, usize)> {
        match scan_worktree(&self.root, path, DIFF_BUFFER, execution)? {
            (Content::Missing, _) => match self.index.get_path(Path::new(path), 0) {
                Some(entry) if matches!(entry.mode, 0o100644 | 0o100755) => {
                    scan_blob(&self.repo, entry.id, DIFF_BUFFER)
                }
                _ => Ok((Content::Missing, 0)),
            },
            content => Ok(content),
        }
    }
}

fn attribute_paths(path: &str) -> impl Iterator<Item = String> + '_ {
    std::iter::once(".gitattributes".to_owned()).chain(
        path.match_indices('/')
            .map(|(i, _)| format!("{}/.gitattributes", &path[..i])),
    )
}

/// Resolve only repository attributes for the selected diff source. An
/// isolated in-memory index lets libgit2 handle Git patterns and precedence
/// without a checkout or access through repository-configured attribute files.
struct DiffAttributes {
    repo: Repository,
    available: HashMap<String, bool>,
    retained: usize,
}

impl DiffAttributes {
    fn new() -> Result<Self> {
        let odb = git2::Odb::new()?;
        let _ = odb.add_new_mempack_backend(1)?;
        let repo = Repository::from_odb(odb)?;
        repo.set_index(&mut git2::Index::new()?)?;
        Ok(Self {
            repo,
            available: HashMap::new(),
            retained: 0,
        })
    }

    fn is_binary(
        &mut self,
        path: &str,
        charged: &mut usize,
        scan: impl Fn(&str) -> Result<(Content, usize)>,
    ) -> Result<bool, &'static str> {
        const UNAVAILABLE: &str = "attribute_unavailable";
        for attr_path in attribute_paths(path) {
            if !self.available.contains_key(&attr_path) {
                let (read, read_bytes) = scan(&attr_path).map_err(|_| UNAVAILABLE)?;
                *charged += read_bytes;
                let bytes = size_of::<String>() + attr_path.len() + charge(&read);
                if self.retained + bytes > ATTRIBUTE_MEMORY {
                    return Err(UNAVAILABLE);
                }
                let available = match read {
                    Content::Text(text) => {
                        self.insert(&attr_path, &text).map_err(|_| UNAVAILABLE)?;
                        true
                    }
                    Content::Missing => true,
                    _ => false,
                };
                self.retained += bytes;
                self.available.insert(attr_path.clone(), available);
            }
            if !self.available[&attr_path] {
                return Err(UNAVAILABLE);
            }
        }
        let attrs = self
            .repo
            .get_attr_bytes(
                Path::new(path),
                "diff",
                AttrCheckFlags::INDEX_ONLY | AttrCheckFlags::NO_SYSTEM,
            )
            .map_err(|_| UNAVAILABLE)?;
        match AttrValue::from_bytes(attrs) {
            AttrValue::False => Ok(true),
            AttrValue::True | AttrValue::Unspecified => Ok(false),
            // A named driver may change the binary policy or rely on a
            // text converter. Count only the known built-in text behavior.
            AttrValue::String(_) | AttrValue::Bytes(_) => Err(UNAVAILABLE),
        }
    }

    fn insert(&self, path: &str, text: &str) -> Result<()> {
        let id = self
            .repo
            .odb()?
            .write(git2::ObjectType::Blob, text.as_bytes())?;
        self.repo.index()?.add(&git2::IndexEntry {
            ctime: git2::IndexTime::new(0, 0),
            mtime: git2::IndexTime::new(0, 0),
            dev: 0,
            ino: 0,
            mode: 0o100644,
            uid: 0,
            gid: 0,
            file_size: text.len() as u32,
            id,
            flags: 0,
            flags_extended: 0,
            path: path.as_bytes().to_vec(),
        })?;
        Ok(())
    }
}
fn changed_paths(
    repo: &Repository,
    old: Option<&Tree<'_>>,
    new: &Tree<'_>,
    workspace: bool,
    execution: &Execution<'_>,
) -> Result<Vec<String>> {
    let mut options = git2::DiffOptions::new();
    options
        .include_untracked(true)
        .recurse_untracked_dirs(true)
        .include_typechange(true);
    let diff = if workspace {
        repo.diff_tree_to_workdir_with_index(old, Some(&mut options))?
    } else {
        repo.diff_tree_to_tree(old, Some(new), Some(&mut options))?
    };
    execution.check_work()?;
    let mut paths = BTreeSet::new();
    let mut retained = 0;
    for delta in diff.deltas() {
        execution.check_work()?;
        for file in [delta.old_file(), delta.new_file()] {
            if let Some(path) = file
                .path()
                .and_then(Path::to_str)
                .filter(|p| allowed_path(p))
            {
                if !paths.contains(path) {
                    charge_path(&mut retained, path)?;
                    paths.insert(path.to_owned());
                }
            }
        }
    }
    Ok(paths.into_iter().collect())
}

fn status(c: &Content) -> &'static str {
    match c {
        Content::Text(_) => "text",
        Content::Missing => "missing",
        Content::Binary => "binary",
        Content::TooLarge => "too_large",
        Content::Unsupported => "unsupported",
    }
}
fn advance_scalar(line: &str, byte: usize) -> usize {
    line[byte..]
        .chars()
        .next()
        .map_or(line.len() + 1, |c| byte + c.len_utf8())
}
fn charge(content: &Content) -> usize {
    match content {
        Content::Text(text) => text.len(),
        _ => 0,
    }
}

fn body(c: &Content) -> Option<&str> {
    match c {
        Content::Text(t) => Some(t),
        Content::Missing => Some(""),
        _ => None,
    }
}

fn diff_line_stats(old: &Content, new: &Content) -> Result<(usize, usize), &'static str> {
    if matches!((old, new), (Content::Missing, Content::Missing)) {
        return Err("unsafe_or_unreadable");
    }
    let old = body(old).ok_or_else(|| status(old))?;
    let new = body(new).ok_or_else(|| status(new))?;
    let mut options = git2::DiffOptions::new();
    options.context_lines(0);
    let patch = git2::Patch::from_buffers(
        old.as_bytes(),
        None,
        new.as_bytes(),
        None,
        Some(&mut options),
    )
    .map_err(|_| "line_count_unavailable")?;
    if patch.delta().flags().contains(git2::DiffFlags::BINARY) {
        return Err("binary");
    }
    patch
        .line_stats()
        .map(|(_, additions, deletions)| (additions, deletions))
        .map_err(|_| "line_count_unavailable")
}

#[derive(Default)]
struct DiffTotals {
    counted: usize,
    unavailable: usize,
    additions: usize,
    deletions: usize,
}

impl DiffTotals {
    fn add(&mut self, lines: Result<(usize, usize), &'static str>) {
        match lines {
            Ok((additions, deletions)) => {
                self.counted += 1;
                self.additions += additions;
                self.deletions += deletions;
            }
            Err(_) => self.unavailable += 1,
        }
    }

    fn summary(&self, changed: usize, position: usize, finished: bool) -> Value {
        let complete = finished && self.unavailable == 0;
        let known_lines = complete || self.counted > 0;
        json!({
            "scope":"allowed_paths",
            "files_changed":changed,
            "files_counted":self.counted,
            "files_with_unavailable_line_counts":self.unavailable,
            "files_unscanned":changed - position,
            "known_text_additions":known_lines.then_some(self.additions),
            "known_text_deletions":known_lines.then_some(self.deletions),
            "line_totals_complete":complete,
        })
    }
}

struct Page {
    remaining: usize,
    used: usize,
}

impl Page {
    fn push(&mut self, item: Value, items: &mut Vec<Value>) -> bool {
        let bytes = item.to_string().len() + 1;
        if self.remaining < bytes {
            return false;
        }
        self.remaining -= bytes;
        self.used += bytes;
        items.push(item);
        true
    }
}

// Byte cost inside a JSON string, excluding its quotes.
fn escaped_bytes(ch: char) -> usize {
    match ch {
        '"' | '\\' | '\n' | '\r' | '\t' | '\u{8}' | '\u{c}' => 2,
        '\0'..='\u{1f}' => 6,
        _ => ch.len_utf8(),
    }
}

fn fitting_prefix(text: &str, mut bytes: usize) -> &str {
    for (offset, ch) in text.char_indices() {
        let cost = escaped_bytes(ch);
        if cost > bytes {
            return &text[..offset];
        }
        bytes -= cost;
    }
    text
}

fn read_text(
    range: &ReadRange,
    text: &str,
    position: &mut Cursor,
    item: &mut Value,
    page: &Page,
    execution: &Execution<'_>,
) -> Result<()> {
    let current = hash(text.as_bytes());
    ensure!(
        position
            .content_revision
            .as_ref()
            .is_none_or(|prior| prior == &current),
        validation("Content revision mismatch; restart from first page")
    );
    item["revision"] = json!(current);
    let total = text.lines().count();
    item["total_lines"] = json!(total);
    if range
        .expected_revision
        .as_ref()
        .is_some_and(|expected| expected != &current)
    {
        item["status"] = json!("revision_mismatch");
        return Ok(());
    }
    if total == 0 {
        item["status"] = json!("empty");
        item["lines"] = json!([]);
        return Ok(());
    }
    if range.start_line > total {
        item["status"] = json!("range_out_of_bounds");
        return Ok(());
    }

    let start = position.item.max(range.start_line);
    let end = range.end_line.min(total);
    ensure!(start <= end, "Cursor outside requested range");
    item["status"] = json!("text");
    item["actual_start_line"] = json!(start);
    item["actual_end_line"] = json!(end); // Reserve the largest line number for this item.
    item["lines"] = json!([]);
    let mut remaining = page.remaining.saturating_sub(item.to_string().len() + 1);
    let mut lines = Vec::new();
    for (line_number, line) in (start..=end).zip(text.lines().skip(start - 1)) {
        execution.check_cancelled()?;
        if execution.expired() {
            break;
        }
        if position.byte == 0 {
            let cost = line
                .chars()
                .try_fold(remaining.saturating_sub(3), |left, ch| {
                    left.checked_sub(escaped_bytes(ch))
                });
            if let Some(left) = cost.filter(|_| remaining >= 3) {
                remaining = left;
                lines.push(line);
                continue;
            }
            if !lines.is_empty() || page.used > 0 {
                break;
            }
        }
        // Only fragment a line that requires a whole page, or is already fragmented.
        if page.used > 0 {
            break;
        }
        let byte = position.byte;
        let rest = line
            .get(byte..)
            .ok_or_else(|| validation("Cursor outside UTF-8 line"))?;
        item["actual_end_line"] = json!(line_number);
        item["line_fragment"] =
            json!({"start_byte":byte,"end_byte":line.len(),"line_complete":false});
        item["lines"] = json!([""]);
        let available = page.remaining.saturating_sub(item.to_string().len() + 1);
        let fragment = fitting_prefix(rest, available);
        ensure!(
            !fragment.is_empty(),
            unavailable("Repository query cannot fit a line fragment")
        );
        let next_byte = byte + fragment.len();
        let line_complete = next_byte == line.len();
        item["line_fragment"]["end_byte"] = json!(next_byte);
        item["line_fragment"]["line_complete"] = json!(line_complete);
        item["lines"] = json!([fragment]);
        position.item = line_number + usize::from(line_complete);
        position.byte = if line_complete { 0 } else { next_byte };
        position.content_revision = Some(current);
        return Ok(());
    }

    if !lines.is_empty() {
        position.item = start + lines.len();
        position.content_revision = Some(current);
        item["actual_end_line"] = json!(position.item - 1);
        item["lines"] = json!(lines);
    } else {
        // No segment was emitted. Keep the original continuation position.
        item["lines"] = Value::Null;
    }
    Ok(())
}

/// The root is selected from registered records, never from tool arguments.
pub fn read(root: &Path, request: &Request) -> Result<Value> {
    read_controlled(root, request, None, 0, Instant::now(), || false)
}

pub fn read_workspace_target(
    root: &Path,
    request: &Request,
    branch: &str,
    target: &str,
) -> Result<Value> {
    read_controlled(
        root,
        request,
        Some((branch, target)),
        0,
        Instant::now(),
        || false,
    )
}

pub fn read_controlled(
    root: &Path,
    request: &Request,
    branches: Option<(&str, &str)>,
    metadata_bytes: usize,
    started: Instant,
    cancelled: impl Fn() -> bool,
) -> Result<Value> {
    read_scoped(
        root,
        request,
        Execution {
            started,
            duration: DEADLINE,
            cancelled: &cancelled,
            metadata_bytes,
            #[cfg(test)]
            force_expired: None,
        },
        || {},
        branches,
    )
}

#[cfg(test)]
fn read_with_budget(
    root: &Path,
    request: &Request,
    duration: Duration,
    after_stats_paths: impl FnOnce(),
) -> Result<Value> {
    read_scoped(
        root,
        request,
        Execution {
            started: Instant::now(),
            duration,
            cancelled: &|| false,
            metadata_bytes: 0,
            force_expired: None,
        },
        after_stats_paths,
        None,
    )
}

fn read_scoped(
    root: &Path,
    request: &Request,
    execution: Execution<'_>,
    after_stats_paths: impl FnOnce(),
    branches: Option<(&str, &str)>,
) -> Result<Value> {
    let work_check = || execution.check_work();
    let final_check = || execution.check_finalize();
    work_check()?;
    ensure!((1..=50).contains(&request.limit), "limit must be 1..50");
    let stats_mode = match &request.operation {
        Operation::Diff {
            stats: Some(mode),
            path,
            ..
        } => {
            if path.is_some() {
                return Err(validation("diff stats requires an omitted path").into());
            }
            if *mode == DiffStatsMode::Summary && request.cursor.is_some() {
                return Err(validation(
                    "diff stats=summary uses one call; use stats=files to page",
                )
                .into());
            }
            Some(*mode)
        }
        _ => None,
    };
    let mut identity = request.clone();
    identity.cursor = None;
    identity.expected_revision = None;
    let query = hash(&serde_json::to_vec(&identity)?);
    let prior: Option<Cursor> = request
        .cursor
        .as_ref()
        .map(|s| {
            ensure!(s.len() <= 8192, "Invalid cursor");
            let c: Cursor = serde_json::from_str(s)
                .map_err(|_| validation("Invalid repository query cursor"))?;
            ensure!(
                c.version == CURSOR_VERSION && c.query == query && c.signature == c.signature()?,
                validation("Foreign cursor or query mismatch")
            );
            Ok(c)
        })
        .transpose()?;
    let workspace = matches!(request.target, Target::Workspace { .. });
    let reader = if workspace {
        Some(WorkspaceReader::open(root, work_check)?)
    } else {
        None
    };
    let standalone = if workspace {
        None
    } else {
        Some(Repository::open(root)?)
    };
    let repo = reader
        .as_ref()
        .map(|r| &r.repo)
        .or(standalone.as_ref())
        .unwrap();
    let endpoints = || -> Result<Option<(String, String)>> {
        if !matches!(
            request.operation,
            Operation::Diff {
                comparison: Comparison::WorkspaceTarget,
                ..
            }
        ) {
            return Ok(None);
        }
        let (branch, target) = branches
            .ok_or_else(|| validation("workspace_target requires a registered Workspace"))?;
        let head = repo.head()?;
        ensure!(
            workspace && head.is_branch() && head.shorthand() == Some(branch),
            "Workspace checkout branch changed"
        );
        let target = crate::GitService::find_branch(repo, target)?
            .get()
            .peel_to_commit()?
            .id();
        Ok(Some((
            head.peel_to_commit()?.id().to_string(),
            target.to_string(),
        )))
    };
    let fixed = endpoints()?;
    let head = if let Some(c) = &prior {
        Oid::from_str(&c.head)?
    } else {
        match &request.target {
            Target::Commit { r#ref } => resolve(repo, r#ref)?,
            Target::Workspace { .. } => repo.head()?.peel_to_commit()?.id(),
        }
    };
    let mut end = head;
    let mut base = None;
    if let Some(c) = &prior {
        end = Oid::from_str(&c.end)?;
        base = c.base.as_ref().map(|s| Oid::from_str(s)).transpose()?;
    } else {
        match &request.operation {
            Operation::Log { base: b } => {
                base = b.as_ref().map(|b| resolve(repo, b)).transpose()?;
            }
            Operation::Diff {
                base: b,
                end: e,
                comparison,
                parent,
                ..
            } => {
                ensure!(
                    workspace
                        == matches!(
                            comparison,
                            Comparison::Worktree | Comparison::WorkspaceTarget
                        ),
                    "Workspace diff requires worktree comparison; commit diff requires direct or merge_base"
                );
                ensure!(
                    !workspace || (e.is_none() && parent.is_none()),
                    "Workspace diff does not accept end/parent"
                );
                ensure!(
                    b.is_none() || parent.is_none(),
                    "Specify base or parent, not both"
                );
                if let Some(e) = e {
                    end = resolve(repo, e)?;
                }
                if let Some((_, target)) = &fixed {
                    ensure!(
                        b.is_none(),
                        "workspace_target uses the recorded target branch"
                    );
                    base = Some(repo.merge_base(head, Oid::from_str(target)?)?);
                } else if let Some(b) = b {
                    base = Some(resolve(repo, b)?);
                } else if workspace {
                    base = Some(head);
                } else {
                    let c = repo.find_commit(end)?;
                    ensure!(
                        c.parent_count() <= 1 || parent.is_some(),
                        "Merge commit requires explicit 1-based parent"
                    );
                    if c.parent_count() > 0 {
                        let p = parent.unwrap_or(1);
                        ensure!(p > 0 && p <= c.parent_count(), "Invalid parent");
                        base = Some(c.parent_id(p - 1)?);
                    } else {
                        ensure!(parent.is_none(), "Root commit has no parent");
                    }
                }
                if matches!(comparison, Comparison::MergeBase) {
                    base = Some(repo.merge_base(
                        base.ok_or_else(|| anyhow::anyhow!("merge_base requires a base"))?,
                        end,
                    )?);
                }
            }
            _ => {}
        }
    }
    let tree = repo.find_commit(end)?.tree()?;
    let old_tree = base.map(|b| repo.find_commit(b)?.tree()).transpose()?;
    let matcher = match &request.operation {
        Operation::List { filter } | Operation::Grep { filter, .. } => Some(filter.matcher()?),
        _ => None,
    };
    // Observe before diffing so an intervening edit cannot validate a stale page.
    let (all_paths, observed) = match (&reader, &matcher) {
        (Some(reader), matcher) => {
            reader.paths_and_revision(matcher.as_ref(), work_check, PATH_MEMORY)?
        }
        (None, Some(matcher)) => (
            tree_paths(&tree, matcher, &execution, PATH_MEMORY)?,
            head.to_string(),
        ),
        (None, None) => (Vec::new(), head.to_string()),
    };
    let stats_paths = stats_mode
        .map(|_| changed_paths(repo, old_tree.as_ref(), &tree, workspace, &execution))
        .transpose()?;
    after_stats_paths();
    let mut observed_attributes = BTreeSet::new();
    let mut retained_attributes = 0;
    if let (true, Some(paths)) = (workspace, &stats_paths) {
        for path in paths {
            for attr in attribute_paths(path) {
                work_check()?;
                if !observed_attributes.contains(&attr) {
                    charge_path(&mut retained_attributes, &attr)?;
                    observed_attributes.insert(attr);
                }
            }
        }
    }
    let attribute_revision = reader
        .as_ref()
        .filter(|_| !observed_attributes.is_empty())
        .map(|r| r.observed_revision(&observed_attributes, work_check))
        .transpose()?;
    let revision_observation = if let (true, Some(paths)) = (workspace, &stats_paths) {
        // The cursor position is an index into exactly this ordered path set.
        hash(&serde_json::to_vec(&(
            &observed,
            paths,
            &attribute_revision,
        ))?)
    } else {
        observed.clone()
    };
    let revision = hash(&serde_json::to_vec(&(
        request.project_id,
        request.repository_id,
        match request.target {
            Target::Workspace { workspace_id } => Some(workspace_id),
            _ => None,
        },
        head.to_string(),
        &fixed,
        revision_observation,
    ))?);
    ensure!(
        request
            .expected_revision
            .as_ref()
            .is_none_or(|r| *r == revision)
            && prior.as_ref().is_none_or(|c| c.revision == revision),
        "Revision mismatch; restart from first page"
    );
    let read_mode = matches!(request.operation, Operation::Read { .. });
    let initial = prior.unwrap_or(Cursor {
        signature: String::new(),
        exclusions: 0,
        skip_empty: false,
        partial_count: 0,
        version: CURSOR_VERSION,
        query,
        head: head.to_string(),
        base: base.map(|oid| oid.to_string()),
        end: end.to_string(),
        revision: revision.clone(),
        file: 0,
        item: 0,
        byte: 0,
        content_revision: None,
        range_failed: false,
    });
    let mut cursor = Cursor {
        signature: String::new(),
        ..initial.clone()
    };
    let mut position = (initial.file, initial.item);
    let mut skip_empty = initial.skip_empty;
    let mut partial_count = initial.partial_count;
    let mut items = Vec::new();
    let mut exclusions = Vec::new();
    let mut exclusions_total = initial.exclusions;
    let mut charged = 0;
    let mut scanned = 0;
    let mut matches_visited = 0;
    let mut stop = None;
    let mut stats = None;
    let live_end = workspace && !matches!(request.operation, Operation::Log { .. });
    let page_revision = hash(&serde_json::to_vec(&(
        &revision,
        &cursor.query,
        &cursor.head,
        &cursor.base,
        &cursor.end,
    ))?);
    // Reserve the largest counters and cursor this reply can produce before admitting any rows.
    let cursor_budget = Cursor {
        exclusions: usize::MAX,
        partial_count: usize::MAX,
        file: usize::MAX,
        item: usize::MAX,
        byte: usize::MAX,
        content_revision: read_mode.then(|| "0".repeat(64)),
        ..cursor.clone()
    }
    .encode()?;
    let max_source = match request.operation {
        Operation::Read { .. } | Operation::Grep { .. } => Some(TEXT_BUFFER),
        Operation::Diff { .. } => Some(DIFF_BUFFER),
        _ => None,
    };
    let operation = if read_mode {
        json!({"kind":"read"})
    } else {
        json!(request.operation)
    };
    let mut result = json!({
        "items": [], "exclusions": [], "complete": false, "search_complete": false,
        "exclusions_total": usize::MAX, "stop_reason": "output_byte_limit", "next_cursor": cursor_budget,
        "revision": revision, "page_revision": page_revision, "source_head": cursor.head,
        "end_commit": if live_end { None } else { Some(&cursor.end) },
        "end_kind": if live_end { "workspace_observation" } else { "commit" },
        "base_commit": cursor.base, "target": request.target, "operation": operation,
        "snapshot": if workspace { "live_metadata_observation_not_atomic" } else { "immutable_commit" },
        "private_paths_excluded": true,
        "budgets": {"item_limit": request.limit, "output_bytes": OUTPUT,
            "milliseconds": execution.duration.as_millis(), "maximum_source_bytes": max_source},
        "matches_visited": usize::MAX, "scan_bytes_charged": usize::MAX,
        "attempted_files": usize::MAX, "item_bytes": usize::MAX,
        "scan_elapsed_ms": u64::MAX, "elapsed_ms": u64::MAX,
    });
    if let Some((_, target)) = &fixed {
        result["target_commit"] = json!(target);
        result["target_branch"] = json!(branches.map(|(_, target)| target));
    }
    if stats_mode.is_some() {
        result["stats"] = DiffTotals {
            counted: usize::MAX,
            unavailable: usize::MAX,
            additions: usize::MAX,
            deletions: usize::MAX,
        }
        .summary(usize::MAX, 0, false);
    }
    let overhead = result.to_string().len() + execution.metadata_bytes;
    let mut page = Page {
        remaining: OUTPUT
            .checked_sub(overhead)
            .ok_or_else(|| validation("Repository query metadata exceeds output budget"))?,
        used: 0,
    };
    let scan = |path: &str, cap| {
        ensure!(allowed_path(path), "Private or invalid path");
        match &reader {
            Some(r) => r.scan(path, cap, &execution),
            None => scan_tree(repo, Some(&tree), path, cap),
        }
    };
    let scan_attribute = |path: &str| match &reader {
        Some(r) => r.scan_attribute(path, &execution),
        None => scan_tree(repo, Some(&tree), path, DIFF_BUFFER),
    };
    let scan_started = Instant::now();
    match &request.operation {
        Operation::Read {
            path,
            start_line,
            end_line,
            ranges,
        } => {
            let batch = !ranges.is_empty();
            if batch && !(path.is_empty() && *start_line == 0 && *end_line == 0) {
                return Err(validation("Supply either a single read or an array of ranges").into());
            }
            let single = [ReadRange {
                path: path.clone(),
                start_line: *start_line,
                end_line: *end_line,
                expected_revision: None,
            }];
            let selected = if batch { ranges.as_slice() } else { &single };
            ensure!(cursor.file <= selected.len(), "Cursor outside ranges");
            while let Some(range) = selected.get(cursor.file) {
                execution.check_cancelled()?;
                if execution.expired() {
                    stop = Some("time_limit");
                    break;
                }
                if items.len() >= request.limit {
                    stop = Some("item_limit");
                    break;
                }
                let supplied_path = (range.path.len() <= 4096).then_some(&range.path);
                let mut item = json!({"range_index":cursor.file + 1,"path":supplied_path,
                    "start_line":range.start_line,"end_line":range.end_line});
                let valid = allowed_path(&range.path)
                    && range.start_line > 0
                    && range.end_line >= range.start_line;
                if !batch && !valid {
                    return Err(validation("Invalid path or line range").into());
                }
                let listed = valid
                    && if workspace {
                        all_paths.binary_search(&range.path).is_ok()
                    } else {
                        tree.get_path(Path::new(&range.path))
                            .is_ok_and(|entry| matches!(entry.filemode(), 0o100644 | 0o100755))
                    };
                if !listed {
                    if !batch {
                        return Err(validation("Path is not a listed safe file").into());
                    }
                    item["status"] = json!("unsafe_or_unlisted");
                } else {
                    let source = scan(&range.path, TEXT_BUFFER);
                    execution.check_cancelled()?;
                    if execution.expired() {
                        stop = Some("time_limit");
                        break;
                    }
                    match source {
                        Ok((Content::Text(text), bytes)) => {
                            charged += bytes;
                            read_text(range, &text, &mut cursor, &mut item, &page, &execution)?;
                            if item.get("lines").is_some_and(Value::is_null) {
                                stop = Some(if execution.expired() {
                                    "time_limit"
                                } else {
                                    "output_byte_limit"
                                });
                                break;
                            }
                        }
                        Ok((content, bytes)) => {
                            charged += bytes;
                            if cursor.content_revision.is_some() {
                                return Err(validation(
                                    "Content revision mismatch; restart from first page",
                                )
                                .into());
                            }
                            item["status"] = json!(status(&content));
                        }
                        Err(error) => {
                            if cursor.content_revision.is_some() {
                                return Err(validation(
                                    "Content revision mismatch; restart from first page",
                                )
                                .into());
                            }
                            if !batch {
                                return Err(error);
                            }
                            item["status"] = json!("unsafe_or_unreadable");
                        }
                    }
                }
                if !batch && item["status"] == "range_out_of_bounds" {
                    return Err(validation("Range out of bounds").into());
                }
                let failed = item["status"] != "text" && item["status"] != "empty";
                let range_finished = item["status"] != "text"
                    || (cursor.byte == 0
                        && cursor.item
                            > range
                                .end_line
                                .min(item["total_lines"].as_u64().unwrap_or(0) as usize));
                ensure!(
                    range_finished || cursor.content_revision.is_some(),
                    "Partial read must carry a content revision"
                );
                if !page.push(item, &mut items) {
                    ensure!(cursor.item == 0, "Read row exceeded reserved output budget");
                    stop = Some("output_byte_limit");
                    break;
                }
                scanned += 1;
                cursor.range_failed |= batch && failed;
                if range_finished {
                    cursor.file += 1;
                    cursor.item = 0;
                    cursor.byte = 0;
                    cursor.content_revision = None;
                } else {
                    stop = Some(if execution.expired() {
                        "time_limit"
                    } else {
                        "output_byte_limit"
                    });
                    break;
                }
            }
        }
        Operation::Log { .. } => {
            let mut walk = repo.revwalk()?;
            walk.set_sorting(git2::Sort::TOPOLOGICAL | git2::Sort::TIME)?;
            walk.push(head)?;
            if let Some(base) = base {
                walk.hide(base)?;
            }
            for _ in 0..cursor.file {
                work_check()?;
                walk.next()
                    .ok_or_else(|| validation("Cursor outside history"))??;
            }
            for oid in walk {
                execution.check_cancelled()?;
                if execution.expired() {
                    stop = Some("time_limit");
                    break;
                }
                if items.len() >= request.limit {
                    stop = Some("item_limit");
                    break;
                }
                let oid = oid?;
                let c = repo.find_commit(oid)?;
                let item = json!({"sha":oid.to_string(),"parents":c.parent_ids().take(64).map(|p|p.to_string()).collect::<Vec<_>>(),"parent_count":c.parent_count(),"parents_truncated":c.parent_count()>64,"time":c.time().seconds(),"summary":c.summary().map(|s|s.chars().take(2000).collect::<String>()),"summary_truncated":c.summary().is_some_and(|s|s.chars().count()>2000)});
                if !page.push(item, &mut items) {
                    stop = Some("output_byte_limit");
                    break;
                }
                cursor.file += 1;
            }
        }
        op => {
            let mut diff_paths;
            let paths = if let Operation::Diff { path, .. } = op {
                if let Some(path) = path {
                    ensure!(allowed_path(path), "Private or invalid path");
                }
                diff_paths = match stats_paths {
                    Some(paths) => paths,
                    None => changed_paths(repo, old_tree.as_ref(), &tree, workspace, &execution)?,
                };
                if let Some(path) = path {
                    diff_paths.retain(|candidate| candidate == path);
                }
                &diff_paths
            } else {
                &all_paths
            };
            ensure!(position.0 <= paths.len(), "Cursor outside paths");
            let regex = if let Operation::Grep {
                query,
                syntax,
                case_sensitive,
                context_lines,
                ..
            } = op
            {
                Some(grep_regex(query, syntax, *case_sensitive, *context_lines)?)
            } else {
                None
            };
            let mut totals = DiffTotals::default();
            let mut attributes = stats_mode.map(|_| DiffAttributes::new()).transpose()?;
            'files: while position.0 < paths.len() {
                execution.check_cancelled()?;
                if stats_mode != Some(DiffStatsMode::Summary)
                    && regex.is_none()
                    && items.len() >= request.limit
                {
                    stop = Some("item_limit");
                    break;
                }
                if execution.expired() {
                    stop = Some("time_limit");
                    break;
                }
                let p = paths[position.0].as_str();
                if let (Some(mode), Some(attributes)) = (stats_mode, &mut attributes) {
                    scanned += 1;
                    let lines = match attributes.is_binary(p, &mut charged, scan_attribute) {
                        Ok(true) => Err("binary"),
                        Err(reason) => Err(reason),
                        Ok(false) => match (
                            scan_tree(repo, old_tree.as_ref(), p, DIFF_BUFFER),
                            scan(p, DIFF_BUFFER),
                        ) {
                            (Ok((before, old_bytes)), Ok((after, new_bytes))) => {
                                charged += old_bytes + new_bytes;
                                diff_line_stats(&before, &after)
                            }
                            _ => Err("unsafe_or_unreadable"),
                        },
                    };
                    execution.check_cancelled()?;
                    if execution.expired() {
                        stop = Some("time_limit");
                        break;
                    }
                    if mode == DiffStatsMode::Files {
                        let row = match lines {
                            Ok((additions, deletions)) => {
                                json!({"path":p,"status":"text","additions":additions,"deletions":deletions})
                            }
                            Err(reason) => {
                                json!({"path":p,"status":reason,"additions":null,"deletions":null})
                            }
                        };
                        if !page.push(row, &mut items) {
                            stop = Some("output_byte_limit");
                            break;
                        }
                    }
                    totals.add(lines);
                    position.0 += 1;
                    continue;
                }
                if matches!(op, Operation::List { .. })
                    || matches!(op, Operation::Diff { path: None, .. })
                {
                    if !page.push(json!({"path":p}), &mut items) {
                        stop = Some("output_byte_limit");
                        break;
                    }
                    position.0 += 1;
                    scanned += 1;
                    continue;
                }
                let source = scan(
                    p,
                    if regex.is_some() {
                        TEXT_BUFFER
                    } else {
                        DIFF_BUFFER
                    },
                );
                execution.check_cancelled()?;
                if execution.expired() {
                    stop = Some("time_limit");
                    break;
                }
                scanned += 1;
                let c = match source {
                    Ok((content, bytes)) => {
                        charged += bytes;
                        content
                    }
                    Err(_) => {
                        if !page.push(
                            json!({"path":p,"status":"unsafe_or_unreadable"}),
                            &mut exclusions,
                        ) {
                            stop = Some("output_byte_limit");
                            break;
                        }
                        exclusions_total += 1;
                        position = (position.0 + 1, 0);
                        skip_empty = false;
                        partial_count = 0;
                        continue;
                    }
                };
                if let Operation::Diff { path: Some(_), .. } = op {
                    let (old, bytes) = scan_tree(repo, old_tree.as_ref(), p, DIFF_BUFFER)?;
                    charged += bytes;
                    let patch = body(&old)
                        .zip(body(&c))
                        .map(|(a, b)| utils::diff::create_unified_diff(p, a, b));
                    execution.check_cancelled()?;
                    if execution.expired() {
                        stop = Some("time_limit");
                        break;
                    }
                    let old_mode = old_tree
                        .as_ref()
                        .and_then(|t| t.get_path(Path::new(p)).ok())
                        .map(|e| e.filemode());
                    let new_mode = if workspace {
                        None
                    } else {
                        tree.get_path(Path::new(p)).ok().map(|e| e.filemode())
                    };
                    let mut item = json!({"path":p,"old_status":status(&old),"new_status":status(&c),"old_git_mode":old_mode,"new_git_mode":new_mode,"text_equal":body(&old).zip(body(&c)).map(|(a,b)|a==b),"non_text_changes_require_review":true,"offset":0,"patch":null});
                    let mut next = 0;
                    if let Some(patch) = &patch {
                        let start = position.1;
                        let rest = patch
                            .get(start..)
                            .ok_or_else(|| validation("Cursor outside diff"))?;
                        item["offset"] = json!(patch[..start].chars().count());
                        item["patch"] = json!("");
                        let available = page.remaining.saturating_sub(item.to_string().len() + 1);
                        let prefix = fitting_prefix(rest, available);
                        if prefix.is_empty() && !rest.is_empty() {
                            stop = Some("output_byte_limit");
                            break;
                        }
                        next = start + prefix.len();
                        item["patch"] = json!(prefix);
                    }
                    if !page.push(item, &mut items) {
                        stop = Some("output_byte_limit");
                        break;
                    }
                    if patch.is_some_and(|patch| next < patch.len()) {
                        position.1 = next;
                        stop = Some("output_byte_limit");
                        break;
                    }
                    position = (position.0 + 1, 0);
                    continue;
                }
                let Content::Text(t) = c else {
                    if !page.push(json!({"path":p,"status":status(&c)}), &mut exclusions) {
                        stop = Some("output_byte_limit");
                        break;
                    }
                    exclusions_total += 1;
                    position.0 += 1;
                    position.1 = 0;
                    skip_empty = false;
                    partial_count = 0;
                    continue;
                };
                let revision = std::cell::OnceCell::new();
                if let Operation::Grep {
                    output,
                    context_lines,
                    ..
                } = op
                {
                    let re = regex.as_ref().unwrap();
                    // Resume at the previous match's end, preserving find_iter's
                    // non-overlap and adjacent-empty suppression. No prefix regex rescan.
                    if !matches!(output, Output::Files) || partial_count == 0 {
                        let mut offset = 0;
                        let mut previous = [""; 2];
                        let mut lines = t.lines().enumerate();
                        'lines: while let Some((n, line)) = lines.next() {
                            execution.check_cancelled()?;
                            if execution.expired() {
                                stop = Some("time_limit");
                                break 'files;
                            }
                            let before = previous;
                            previous = [previous[1], line];
                            let next_offset =
                                offset + t[offset..].find('\n').map_or(t.len() - offset, |i| i + 1);
                            if position.1 > offset + line.len() {
                                offset = next_offset;
                                continue;
                            }
                            if position.1 < offset {
                                position.1 = offset;
                                skip_empty = false;
                            }
                            let mut local = position.1 - offset;
                            ensure!(
                                line.is_char_boundary(local),
                                "Cursor outside Unicode boundary"
                            );
                            while local <= line.len() {
                                execution.check_cancelled()?;
                                if execution.expired() {
                                    stop = Some("time_limit");
                                    break 'files;
                                }
                                let Some(m) = re.find_at(line, local) else {
                                    break;
                                };
                                matches_visited += 1;
                                if skip_empty && m.is_empty() && m.start() == local {
                                    local = advance_scalar(line, local);
                                    position.1 = offset + local;
                                    skip_empty = false;
                                    continue;
                                }
                                if matches!(output, Output::Content) {
                                    if items.len() >= request.limit {
                                        stop = Some("item_limit");
                                        break 'files;
                                    }
                                    let before_len = n.min(*context_lines);
                                    let context_lines = before[before.len() - before_len..]
                                        .iter()
                                        .copied()
                                        .chain(std::iter::once(line))
                                        .chain(
                                            lines
                                                .clone()
                                                .take(*context_lines)
                                                .map(|(_, line)| line),
                                        );
                                    let context_truncated = context_lines
                                        .clone()
                                        .any(|line| line.chars().count() > 512);
                                    let context: Vec<_> = context_lines
                                        .map(|line| line.chars().take(512).collect::<String>())
                                        .collect();
                                    let item = json!({"revision":revision.get_or_init(|| hash(t.as_bytes())),"path":p,"line":n+1,"column":line[..m.start()].chars().count()+1,"end_column_exclusive":line[..m.end()].chars().count()+1,"matched":m.as_str().chars().take(1024).collect::<String>(),"matched_truncated":m.as_str().chars().count()>1024,"context_start_line":n-before_len+1,"context":context,"context_truncated":context_truncated});
                                    if !page.push(item, &mut items) {
                                        stop = Some("output_byte_limit");
                                        break 'files;
                                    }
                                } else {
                                    partial_count += 1;
                                }
                                if m.is_empty() {
                                    local = advance_scalar(line, m.end());
                                    skip_empty = false;
                                } else {
                                    local = m.end();
                                    skip_empty = true;
                                }
                                position.1 = offset + local;
                                if matches!(output, Output::Files) {
                                    break 'lines;
                                }
                            }
                            position.1 = next_offset.max(offset + line.len() + 1);
                            skip_empty = false;
                            offset = next_offset;
                        }
                    }
                    let row = match output {
                        Output::Files if partial_count > 0 => Some(json!({"path":p})),
                        Output::Count if partial_count > 0 => {
                            Some(json!({"path":p,"count":partial_count}))
                        }
                        _ => None,
                    };
                    if let Some(row) = row {
                        if items.len() >= request.limit {
                            stop = Some("item_limit");
                            break;
                        }
                        if !page.push(row, &mut items) {
                            stop = Some("output_byte_limit");
                            break;
                        }
                    }
                }

                position.0 += 1;
                position.1 = 0;
                skip_empty = false;
                partial_count = 0;
            }
            stats = match stats_mode {
                Some(DiffStatsMode::Summary) => {
                    Some(totals.summary(paths.len(), position.0, stop.is_none()))
                }
                Some(DiffStatsMode::Files) => {
                    Some(json!({"scope":"allowed_paths","files_changed":paths.len()}))
                }
                None => None,
            };
            cursor.file = position.0;
            cursor.item = position.1;
            cursor.exclusions = exclusions_total;
            cursor.skip_empty = skip_empty;
            cursor.partial_count = partial_count;
        }
    }
    let scan_elapsed_ms = scan_started.elapsed().as_millis();
    let progress = (cursor.file, cursor.item, cursor.byte)
        != (initial.file, initial.item, initial.byte)
        || cursor.partial_count != initial.partial_count
        || cursor.skip_empty != initial.skip_empty;
    if stop == Some("time_limit") && !progress {
        return Err(no_progress());
    }
    if stop == Some("output_byte_limit") && !progress {
        return Err(
            unavailable("Repository query cannot fit a result in its output budget").into(),
        );
    }
    if let Some(r) = &reader {
        let after = WorkspaceReader::open(root, final_check)?;
        ensure!(
            after.observe_workspace(final_check, |_| Ok(()))? == observed
                && attribute_revision
                    .as_ref()
                    .map(|_| after.observed_revision(&observed_attributes, final_check))
                    .transpose()?
                    == attribute_revision
                && r.repo.head()?.peel_to_commit()?.id() == head,
            "Workspace changed during read; restart from first page"
        );
    }
    if let Some((source, _)) = &fixed {
        ensure!(
            endpoints()? == fixed && source == &head.to_string(),
            "Workspace refs changed during diff"
        );
    }
    let next = stop
        .filter(|_| stats_mode != Some(DiffStatsMode::Summary))
        .map(|_| cursor.clone().encode())
        .transpose()?;
    if stop.is_none() && cursor.range_failed {
        stop = Some("range_failure");
    }
    result["items"] = json!(items);
    result["exclusions"] = json!(exclusions);
    result["complete"] = json!(stop.is_none());
    result["search_complete"] = json!(stop.is_none() && exclusions_total == 0);
    result["exclusions_total"] = json!(exclusions_total);
    result["stop_reason"] = json!(stop);
    result["next_cursor"] = json!(next);
    result["matches_visited"] = json!(matches_visited);
    result["scan_bytes_charged"] = json!(charged);
    result["attempted_files"] = json!(scanned);
    result["item_bytes"] = json!(page.used);
    result["scan_elapsed_ms"] = json!(scan_elapsed_ms);
    result["elapsed_ms"] = json!(execution.started.elapsed().as_millis());
    if let Some(stats) = stats {
        result["stats"] = stats;
    }
    ensure!(
        result.to_string().len() + execution.metadata_bytes <= OUTPUT,
        "Repository query response exceeds output budget"
    );
    final_check()?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    struct Fixture {
        temp: tempfile::TempDir,
        repo: Repository,
        root: Oid,
    }
    impl Fixture {
        fn new() -> Self {
            let temp = tempfile::tempdir().unwrap();
            let repo = Repository::init(temp.path()).unwrap();
            let root = commit(
                &repo,
                "refs/heads/main",
                &[],
                &[
                    ("src/入口.tsx", "import Board from './Board';\n<Board />\n"),
                    ("src/Board.tsx", "export default function Board() {}\n"),
                ],
            );
            repo.set_head("refs/heads/main").unwrap();
            repo.checkout_head(Some(git2::build::CheckoutBuilder::new().force()))
                .unwrap();
            Self { temp, repo, root }
        }
        fn read(&self, r: &Request) -> Value {
            read(self.temp.path(), r).unwrap()
        }
        fn request(&self, operation: Operation) -> Request {
            Request {
                project_id: Uuid::from_u128(1),
                repository_id: Uuid::from_u128(2),
                target: Target::Commit {
                    r#ref: "main".into(),
                },
                operation,
                limit: 1,
                cursor: None,
                expected_revision: None,
            }
        }
    }
    fn commit(repo: &Repository, reference: &str, parents: &[Oid], files: &[(&str, &str)]) -> Oid {
        let mut index = git2::Index::new().unwrap();
        for (p, t) in files {
            let entry = git2::IndexEntry {
                ctime: git2::IndexTime::new(0, 0),
                mtime: git2::IndexTime::new(0, 0),
                dev: 0,
                ino: 0,
                mode: 0o100644,
                uid: 0,
                gid: 0,
                file_size: t.len() as u32,
                id: repo.blob(t.as_bytes()).unwrap(),
                flags: 0,
                flags_extended: 0,
                path: p.as_bytes().to_vec(),
            };
            index.add(&entry).unwrap();
        }
        let tree = repo.find_tree(index.write_tree_to(repo).unwrap()).unwrap();
        let parents: Vec<_> = parents
            .iter()
            .map(|o| repo.find_commit(*o).unwrap())
            .collect();
        let refs: Vec<_> = parents.iter().collect();
        let sig = git2::Signature::new(
            "Fixture",
            "fixture@example.invalid",
            &git2::Time::new(12345, 0),
        )
        .unwrap();
        repo.commit(Some(reference), &sig, &sig, "fixture", &tree, &refs)
            .unwrap()
    }
    fn diff(
        base: Option<String>,
        end: Option<String>,
        comparison: Comparison,
        parent: Option<usize>,
        path: Option<&str>,
    ) -> Operation {
        Operation::Diff {
            base,
            end,
            comparison,
            parent,
            path: path.map(str::to_owned),
            stats: None,
        }
    }

    fn diff_stats(comparison: Comparison, base: Option<String>, mode: DiffStatsMode) -> Operation {
        Operation::Diff {
            base,
            end: None,
            comparison,
            parent: None,
            path: None,
            stats: Some(mode),
        }
    }

    #[test]
    fn diff_stats_matches_numstat_for_text_and_marks_non_text_counts_unavailable() {
        let f = Fixture::new();
        let oversized = "\0".repeat(MAX_REFERENCE_BYTES + 1);
        let before = commit(
            &f.repo,
            "refs/heads/main",
            &[f.root],
            &[
                (".env", "private-before"),
                ("delete.txt", "one\n"),
                ("edit.txt", "before\nsame\n"),
                ("改行.txt", "same"),
            ],
        );
        let after = commit(
            &f.repo,
            "refs/heads/main",
            &[before],
            &[
                (".env", "private-after"),
                ("add.txt", "first\nsecond"),
                ("edit.txt", "after\nsame\n"),
                ("改行.txt", "same\n"),
                ("nontext.bin", "\0data"),
                ("oversized.bin", &oversized),
            ],
        );
        let expected = std::process::Command::new("git")
            .arg("-C")
            .arg(f.temp.path())
            .args([
                "-c",
                "diff.algorithm=myers",
                "diff",
                "--numstat",
                "--no-renames",
                "--no-ext-diff",
                "--no-textconv",
            ])
            .arg(before.to_string())
            .arg(after.to_string())
            .args([
                "--",
                "add.txt",
                "delete.txt",
                "edit.txt",
                "改行.txt",
                "nontext.bin",
                "oversized.bin",
            ])
            .output()
            .unwrap();
        assert!(expected.status.success());
        let (expected_files, added, deleted) = String::from_utf8(expected.stdout)
            .unwrap()
            .lines()
            .map(|line| {
                let mut columns = line.split('\t');
                let additions = columns.next().unwrap().parse::<usize>().ok();
                let deletions = columns.next().unwrap().parse::<usize>().ok();
                (1, additions.unwrap_or(0), deletions.unwrap_or(0))
            })
            .fold((0, 0, 0), |a, b| (a.0 + b.0, a.1 + b.1, a.2 + b.2));
        assert_eq!((expected_files, added, deleted), (6, 4, 3));

        let mut request = f.request(diff_stats(
            Comparison::Direct,
            Some(before.to_string()),
            DiffStatsMode::Summary,
        ));
        // The default path-item limit of this fixture is one.
        let summary = f.read(&request);
        assert_eq!(summary["end_commit"], after.to_string());
        assert_eq!(summary["base_commit"], before.to_string());
        assert_eq!(summary["items"], json!([]));
        assert_eq!(summary["private_paths_excluded"], true);
        assert_eq!(
            summary["stats"],
            json!({
                "scope":"allowed_paths","files_changed":expected_files,
                "files_counted":4,"files_unscanned":0,"files_with_unavailable_line_counts":2,
                "known_text_additions":added,"known_text_deletions":deleted,"line_totals_complete":false,
            })
        );
        assert!(!summary.to_string().contains(".env"));
        let limited = read_after_progress(&f, &request);
        assert!(limited["stats"]["files_unscanned"].as_u64().unwrap() < 6);
        assert_eq!(limited["stats"]["line_totals_complete"], false);
        assert_eq!(limited["stop_reason"], "time_limit");
        assert!(limited["next_cursor"].is_null());

        request.operation = diff_stats(
            Comparison::Direct,
            Some(before.to_string()),
            DiffStatsMode::Files,
        );
        let rows = pages(&f, &mut request);
        assert_eq!(rows.len(), expected_files);
        assert_eq!(
            rows[0],
            json!({"path":"add.txt","status":"text","additions":2,"deletions":0})
        );
        assert_eq!(
            rows[1],
            json!({"path":"delete.txt","status":"text","additions":0,"deletions":1})
        );
        assert_eq!(
            rows[3],
            json!({"path":"nontext.bin","status":"binary","additions":null,"deletions":null})
        );
        assert_eq!(
            rows[4],
            json!({"path":"oversized.bin","status":"too_large","additions":null,"deletions":null})
        );
        assert_eq!(
            rows[5],
            json!({"path":"改行.txt","status":"text","additions":1,"deletions":1})
        );

        request.operation = diff_stats(
            Comparison::Direct,
            Some(after.to_string()),
            DiffStatsMode::Summary,
        );
        request.cursor = None;
        let empty = f.read(&request);
        assert_eq!(empty["stats"]["files_changed"], 0);
        assert_eq!(empty["stats"]["known_text_additions"], 0);
        assert_eq!(empty["stats"]["known_text_deletions"], 0);
        assert_eq!(empty["stats"]["line_totals_complete"], true);
    }

    #[cfg(unix)]
    #[test]
    fn diff_stats_honors_binary_attributes_and_binds_live_attribute_changes() {
        let f = Fixture::new();
        let before = commit(
            &f.repo,
            "refs/heads/main",
            &[f.root],
            &[
                (".gitattributes", "*.dat -diff\n"),
                (".gitignore", ".gitattributes\n"),
                ("sub/sample.dat", "before\n"),
                ("other.txt", "before\n"),
            ],
        );
        let after = commit(
            &f.repo,
            "refs/heads/main",
            &[before],
            &[
                (".gitattributes", "*.dat -diff\n"),
                (".gitignore", ".gitattributes\n"),
                ("sub/sample.dat", "after\n"),
                ("other.txt", "before\n"),
            ],
        );
        f.repo
            .checkout_head(Some(git2::build::CheckoutBuilder::new().force()))
            .unwrap();
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(f.temp.path())
            .args(["diff", "--numstat", "--no-ext-diff", "--no-textconv"])
            .arg(before.to_string())
            .arg(after.to_string())
            .args(["--", "sub/sample.dat"])
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, b"-\t-\tsub/sample.dat\n");
        let mut request = f.request(diff_stats(
            Comparison::Direct,
            Some(before.to_string()),
            DiffStatsMode::Files,
        ));
        let expected =
            json!({"path":"sub/sample.dat","status":"binary","additions":null,"deletions":null});
        assert_eq!(f.read(&request)["items"][0], expected);
        fs::write(f.temp.path().join(".gitattributes"), "*.dat diff\n").unwrap();
        // The fixed commit consults its own attributes, even with a different live rule.
        assert_eq!(f.read(&request)["items"][0], expected);
        request.operation = diff_stats(
            Comparison::Worktree,
            Some(before.to_string()),
            DiffStatsMode::Files,
        );
        request.target = Target::Workspace {
            workspace_id: Uuid::from_u128(3),
        };
        fs::write(f.temp.path().join("other.txt"), "after\n").unwrap();
        let first = f.read(&request);
        assert_eq!(first["items"][0]["path"], "other.txt");
        request.cursor = Some(first["next_cursor"].as_str().unwrap().to_owned());
        let second = f.read(&request);
        assert_eq!(
            second["items"][0],
            json!({"path":"sub/sample.dat","status":"text","additions":1,"deletions":1})
        );
        fs::write(f.temp.path().join(".gitattributes"), "*.dat -diff\n").unwrap();
        assert!(read(f.temp.path(), &request).is_err());
        request.cursor = None;
        let rows = pages(&f, &mut request);
        assert_eq!(rows[1], expected);
        request.cursor = None;
        let first = f.read(&request);
        request.cursor = Some(first["next_cursor"].as_str().unwrap().to_owned());
        // The nested rule is ignored and is not an eligible changed path.
        let nested = f.temp.path().join("sub/.gitattributes");
        fs::write(&nested, "*.dat diff\n").unwrap();
        assert!(read(f.temp.path(), &request).is_err());
        request.cursor = None;
        let rows = pages(&f, &mut request);
        assert_eq!(rows[1]["status"], "text");
        fs::write(nested, "*.dat diff=fixture-driver\n").unwrap();
        request.cursor = None;
        let rows = pages(&f, &mut request);
        assert_eq!(rows[1]["status"], "attribute_unavailable");
        assert!(rows[1]["additions"].is_null());
    }

    #[test]
    fn workspace_target_pins_remote_tracking_branch() {
        let f = Fixture::new();
        f.repo
            .reference("refs/remotes/origin/main", f.root, false, "fixture")
            .unwrap();
        let mut request = f.request(diff_stats(
            Comparison::WorkspaceTarget,
            None,
            DiffStatsMode::Summary,
        ));
        request.target = Target::Workspace {
            workspace_id: Uuid::from_u128(3),
        };
        let summary =
            read_workspace_target(f.temp.path(), &request, "main", "origin/main").unwrap();
        assert_eq!(summary["target_commit"], f.root.to_string());
        assert_eq!(summary["base_commit"], f.root.to_string());
    }

    #[cfg(unix)]
    #[test]
    fn worktree_diff_stats_includes_untracked_text_and_keeps_unsafe_content_unknown() {
        let f = Fixture::new();
        fs::write(f.temp.path().join("added.txt"), "untracked").unwrap();
        fs::remove_file(f.temp.path().join("src/Board.tsx")).unwrap();
        std::os::unix::fs::symlink(
            "never-read-this-target",
            f.temp.path().join("src/Board.tsx"),
        )
        .unwrap();
        let mut request = f.request(diff_stats(
            Comparison::Worktree,
            None,
            DiffStatsMode::Summary,
        ));
        request.target = Target::Workspace {
            workspace_id: Uuid::from_u128(3),
        };
        let summary = f.read(&request);
        assert_eq!(summary["source_head"], f.root.to_string());
        assert_eq!(summary["base_commit"], f.root.to_string());
        assert_eq!(summary["end_kind"], "workspace_observation");
        assert!(summary["end_commit"].is_null());
        assert_eq!(summary["snapshot"], "live_metadata_observation_not_atomic");
        assert_eq!(summary["stats"]["files_changed"], 2);
        assert_eq!(summary["stats"]["files_counted"], 1);
        assert_eq!(summary["stats"]["known_text_additions"], 1);
        assert_eq!(summary["stats"]["files_with_unavailable_line_counts"], 1);
        assert_eq!(summary["stats"]["line_totals_complete"], false);

        request.operation = diff_stats(Comparison::Worktree, None, DiffStatsMode::Files);
        let first = f.read(&request);
        assert_eq!(first["items"][0]["path"], "added.txt");
        request.cursor = Some(first["next_cursor"].as_str().unwrap().to_owned());
        let last = f.read(&request);
        assert_eq!(last["items"][0]["path"], "src/Board.tsx");
        assert!(last["items"][0]["additions"].is_null());
        assert!(!last.to_string().contains("never-read-this-target"));
        fs::write(f.temp.path().join("added.txt"), "changed").unwrap();
        assert!(read(f.temp.path(), &request).is_err());
    }

    #[test]
    fn worktree_diff_stats_rejects_path_changes_during_initial_observation() {
        let f = Fixture::new();
        commit(
            &f.repo,
            "refs/heads/main",
            &[f.root],
            &[("a.txt", "old\n"), ("b.txt", "old\n"), ("c.txt", "old\n")],
        );
        f.repo
            .checkout_head(Some(git2::build::CheckoutBuilder::new().force()))
            .unwrap();
        for name in ["b.txt", "c.txt"] {
            fs::write(f.temp.path().join(name), "new lines\n").unwrap();
        }
        let mut request = f.request(diff_stats(Comparison::Worktree, None, DiffStatsMode::Files));
        request.target = Target::Workspace {
            workspace_id: Uuid::from_u128(3),
        };
        let error = read_with_budget(f.temp.path(), &request, DEADLINE, || {
            fs::write(f.temp.path().join("a.txt"), "new on the first page\n").unwrap();
        })
        .unwrap_err();
        assert!(error.to_string().contains("Workspace changed during read"));

        let rows = pages(&f, &mut request);
        assert_eq!(
            rows.iter().map(|row| &row["path"]).collect::<Vec<_>>(),
            [&json!("a.txt"), &json!("b.txt"), &json!("c.txt")]
        );
    }

    fn grep(query: &str, syntax: Syntax, output: Output) -> Operation {
        Operation::Grep {
            query: query.into(),
            syntax,
            case_sensitive: true,
            output,
            context_lines: 1,
            filter: Filter::default(),
        }
    }
    fn pages(f: &Fixture, r: &mut Request) -> Vec<Value> {
        let mut all = Vec::new();
        for _ in 0..500 {
            let v = f.read(r);
            all.extend(v["items"].as_array().unwrap().clone());
            if v["complete"] == true {
                assert!(v["next_cursor"].is_null());
                return all;
            }
            assert!(v["stop_reason"].is_string());
            r.cursor = Some(v["next_cursor"].as_str().unwrap().into());
        }
        panic!("Search did not finish")
    }
    #[test]
    fn first_read_full_sha_reproduces_without_worktree_and_ignores_dirty() {
        let f = Fixture::new();
        fs::write(f.temp.path().join("src/入口.tsx"), "dirty\n").unwrap();
        let mut r = f.request(Operation::Read {
            ranges: vec![],
            path: "src/入口.tsx".into(),
            start_line: 1,
            end_line: 2,
        });
        let v = f.read(&r);
        assert_eq!(v["source_head"], f.root.to_string());
        assert!(
            v["items"][0]["lines"][0]
                .as_str()
                .unwrap()
                .contains("import Board")
        );
        r.target = Target::Commit {
            r#ref: v["source_head"].as_str().unwrap().into(),
        };
        fs::remove_dir_all(f.temp.path().join("src")).unwrap();
        assert_eq!(f.read(&r)["items"], v["items"]);
    }
    #[test]
    fn branch_movement_does_not_mix_pages_and_cursor_is_bound_and_authenticated() {
        let f = Fixture::new();
        let mut r = f.request(Operation::List {
            filter: Filter::default(),
        });
        let first = f.read(&r);
        r.cursor = Some(first["next_cursor"].as_str().unwrap().into());
        commit(
            &f.repo,
            "refs/heads/main",
            &[f.root],
            &[("other.txt", "new")],
        );
        let second = f.read(&r);
        assert_eq!(first["source_head"], second["source_head"]);
        assert_eq!(second["items"][0]["path"], "src/入口.tsx");
        let mut bad = r.clone();
        bad.repository_id = Uuid::from_u128(3);
        assert!(read(f.temp.path(), &bad).is_err());
        bad = r.clone();
        bad.operation = Operation::List {
            filter: Filter {
                glob: Some("*.txt".into()),
                ..Default::default()
            },
        };
        assert!(read(f.temp.path(), &bad).is_err());
        let mut c: Value = serde_json::from_str(r.cursor.as_ref().unwrap()).unwrap();
        c["end"] = json!(resolve(&f.repo, "main").unwrap().to_string());
        bad = r;
        bad.cursor = Some(c.to_string());
        assert!(read(f.temp.path(), &bad).is_err());
    }
    #[test]
    fn grep_unicode_empty_regex_files_count_and_context_continue_exactly() {
        let f = Fixture::new();
        let sha = commit(
            &f.repo,
            "refs/heads/main",
            &[f.root],
            &[("日本語.txt", "あaあ\r\nあ\n")],
        );
        let mut r = f.request(grep("あ", Syntax::Literal, Output::Content));
        let matches = pages(&f, &mut r);
        assert_eq!(matches.len(), 3);
        assert_eq!(matches[1]["column"], 3);
        assert_eq!(matches[2]["line"], 2);
        let mut r = f.request(grep("", Syntax::Regex, Output::Content));
        assert!(read(f.temp.path(), &r).is_err());
        r.operation = grep("(?:)", Syntax::Regex, Output::Content);
        let empty = pages(&f, &mut r);
        assert_eq!(empty.len(), 6); // 4 + 2 Unicode boundaries
        let mut r = f.request(grep("あ", Syntax::Regex, Output::Count));
        assert_eq!(f.read(&r)["items"][0]["count"], 3);
        r.operation = grep("A", Syntax::Literal, Output::Files);
        assert!(f.read(&r)["items"].as_array().unwrap().is_empty());
        if let Operation::Grep { case_sensitive, .. } = &mut r.operation {
            *case_sensitive = false;
        }
        assert_eq!(f.read(&r)["items"][0]["path"], "日本語.txt");
        assert_eq!(f.read(&r)["source_head"], sha.to_string());
        r.operation = grep("[", Syntax::Regex, Output::Content);
        assert!(read(f.temp.path(), &r).is_err());
    }

    #[test]
    fn grep_rejects_each_bad_argument_with_a_safe_diagnostic() {
        let f = Fixture::new();
        for (query, syntax, context_lines, glob, expected) in [
            ("valid".into(), Syntax::Literal, 3, None, "context_lines"),
            ("valid".into(), Syntax::Literal, 12, None, "context_lines"),
            (
                String::new(),
                Syntax::Literal,
                2,
                None,
                "1–1024 UTF-8 bytes",
            ),
            (
                "あ".repeat(342),
                Syntax::Literal,
                2,
                None,
                "1–1024 UTF-8 bytes",
            ),
            (
                "one\rtwo".into(),
                Syntax::Literal,
                2,
                None,
                "without CR or LF",
            ),
            (
                "one\ntwo".into(),
                Syntax::Literal,
                2,
                None,
                "without CR or LF",
            ),
            (
                "[hidden-query".into(),
                Syntax::Regex,
                2,
                None,
                "regular expression",
            ),
            (
                "valid".into(),
                Syntax::Literal,
                2,
                Some("[hidden-glob".into()),
                "filter.glob",
            ),
            (
                "valid".into(),
                Syntax::Literal,
                2,
                Some("../hidden-glob".into()),
                "filter.glob",
            ),
        ] {
            let request = f.request(Operation::Grep {
                query,
                syntax,
                context_lines,
                case_sensitive: true,
                output: Output::Files,
                filter: Filter {
                    glob,
                    ..Filter::default()
                },
            });
            let preflight = QueryRequest::from(request.clone())
                .validate_grep()
                .unwrap_err();
            let error = read(f.temp.path(), &request).unwrap_err();
            let server = error.downcast_ref::<Diagnostic>().unwrap();
            assert_eq!(preflight.message, server.message);
            assert_eq!(server.category, Category::Validation);
            assert!(server.message.contains(expected), "{server}");
            assert!(!server.message.contains("hidden-"));
        }
    }

    #[cfg(unix)]
    #[test]
    fn grep_counts_known_bytes_after_skipping_many_oversized_blobs_and_worktree_files() {
        let f = Fixture::new();
        let huge = "\0".repeat(TEXT_BUFFER + 1);
        let binary = "\0".repeat(2048);
        let paths: Vec<_> = (0..12).map(|i| format!("many/{i:03}.png")).collect();
        let mut files: Vec<_> = paths
            .iter()
            .map(|path| (path.as_str(), huge.as_str()))
            .collect();
        files.extend([
            ("many/actual.bin", binary.as_str()),
            ("many/zz.bin", "needle"),
        ]);
        commit(&f.repo, "refs/heads/main", &[f.root], &files);
        f.repo
            .checkout_head(Some(git2::build::CheckoutBuilder::new().force()))
            .unwrap();
        let mut request = f.request(Operation::Grep {
            query: "needle".into(),
            syntax: Syntax::Literal,
            case_sensitive: true,
            output: Output::Files,
            context_lines: 0,
            filter: Filter {
                directory_prefix: Some("many".into()),
                ..Filter::default()
            },
        });
        request.limit = 50;
        for target in [
            request.target.clone(),
            Target::Workspace {
                workspace_id: Uuid::from_u128(3),
            },
        ] {
            request.target = target;
            let value = f.read(&request);
            assert_eq!(value["items"], json!([{"path":"many/zz.bin"}]));
            assert_eq!(value["scan_bytes_charged"], binary.len() + "needle".len());
            assert_eq!(value["complete"], true);
            assert_eq!(value["search_complete"], false);
            assert_eq!(value["exclusions_total"], 13);
            assert_eq!(
                value["exclusions"][12],
                json!({"path":"many/actual.bin","status":"binary"})
            );
        }
    }

    #[test]
    fn sparse_grep_finishes_after_both_former_scan_limits() {
        let f = Fixture::new();
        let narrow = "other";
        let sizable = "x".repeat(320 * 1024);
        let many: Vec<_> = (0..1100).map(|i| format!("files/{i:04}.txt")).collect();
        let wide: Vec<_> = (0..60).map(|i| format!("bytes/{i:03}.txt")).collect();
        let mut files: Vec<_> = many.iter().map(|path| (path.as_str(), narrow)).collect();
        files.extend(wide.iter().map(|path| (path.as_str(), sizable.as_str())));
        files.extend([("files/zz.txt", "needle"), ("bytes/zz.txt", "needle")]);
        commit(&f.repo, "refs/heads/main", &[f.root], &files);

        let mut slowest_ms = 0;
        for dir in ["files", "bytes"] {
            for output in [Output::Content, Output::Files, Output::Count] {
                for (needle, count) in [("absent", 0), ("needle", 1)] {
                    let request = f.request(Operation::Grep {
                        query: needle.into(),
                        output: output.clone(),
                        syntax: Syntax::Literal,
                        case_sensitive: true,
                        context_lines: 0,
                        filter: Filter {
                            directory_prefix: Some(dir.into()),
                            ..Default::default()
                        },
                    });
                    let value = f.read(&request);
                    slowest_ms = slowest_ms.max(value["elapsed_ms"].as_u64().unwrap());
                    assert_eq!(value["complete"], true);
                    assert_eq!(value["search_complete"], true);
                    assert!(value["next_cursor"].is_null(), "{dir} {needle} {output:?}");
                    assert_eq!(value["items"].as_array().unwrap().len(), count);
                    if dir == "files" {
                        assert_eq!(value["attempted_files"], 1101);
                    } else {
                        assert!(value["scan_bytes_charged"].as_u64().unwrap() > 16 * 1024 * 1024);
                    }
                }
            }
        }
        println!("sparse_grep max engine time: {slowest_ms} ms across 12 calls");
    }

    #[test]
    fn exclusion_only_pages_reserve_complete_response_budget() {
        let f = Fixture::new();
        let leaf = "b".repeat(215);
        let names: Vec<_> = (0..320).map(|i| format!("binary/{i:03}-{leaf}")).collect();
        let files: Vec<_> = names.iter().map(|name| (name.as_str(), "\0")).collect();
        commit(&f.repo, "refs/heads/main", &[f.root], &files);
        let mut request = f.request(grep("absent", Syntax::Literal, Output::Count));
        let mut exclusions = Vec::new();
        for page_number in 0..4 {
            let page = f.read(&request);
            assert!(page.to_string().len() <= OUTPUT);
            assert_eq!(page["items"], json!([]));
            assert_eq!(page["search_complete"], false);
            exclusions.extend(
                page["exclusions"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|item| item["path"].as_str().unwrap().to_owned()),
            );
            assert_eq!(page["exclusions_total"], exclusions.len());
            let Some(next) = page["next_cursor"].as_str() else {
                assert!(page_number > 0);
                assert_eq!(page["complete"], true);
                break;
            };
            assert_eq!(page["stop_reason"], "output_byte_limit");
            request.cursor = Some(next.into());
        }
        assert_eq!(exclusions, names);
    }

    #[test]
    fn diff_patch_pages_preserve_unicode_and_offsets() {
        let f = Fixture::new();
        let old = "before\n";
        let new = "é🐱\tnew\n".repeat(9_000);
        let base = commit(&f.repo, "refs/heads/main", &[f.root], &[("wide.txt", old)]);
        commit(&f.repo, "refs/heads/main", &[base], &[("wide.txt", &new)]);
        let mut request = f.request(diff(
            Some(base.to_string()),
            None,
            Comparison::Direct,
            None,
            Some("wide.txt"),
        ));
        let mut patch = String::new();
        for page_number in 0..8 {
            let page = f.read(&request);
            assert!(page.to_string().len() <= OUTPUT);
            let row = &page["items"][0];
            assert_eq!(row["offset"], patch.chars().count());
            patch.push_str(row["patch"].as_str().unwrap());
            let Some(next) = page["next_cursor"].as_str() else {
                assert!(page_number > 0);
                assert_eq!(page["complete"], true);
                break;
            };
            assert_eq!(page["stop_reason"], "output_byte_limit");
            request.cursor = Some(next.into());
        }
        assert_eq!(
            patch,
            utils::diff::create_unified_diff("wide.txt", old, &new)
        );
    }

    #[test]
    fn deadline_without_progress_is_an_explicit_error() {
        let f = Fixture::new();
        let request = f.request(Operation::List {
            filter: Filter::default(),
        });
        let error = read_with_budget(f.temp.path(), &request, Duration::ZERO, || {}).unwrap_err();
        let diagnostic = error.downcast_ref::<Diagnostic>().unwrap();
        assert_eq!(diagnostic.category, Category::Unavailable);
        assert!(
            diagnostic
                .message
                .contains("time_limit reached without progress")
        );
    }

    #[test]
    fn repository_query_checks_cancellation_during_enumeration() {
        let f = Fixture::new();
        let request = f.request(Operation::List {
            filter: Filter::default(),
        });
        let checks = std::cell::Cell::new(0);
        let error = read_controlled(f.temp.path(), &request, None, 0, Instant::now(), || {
            checks.set(checks.get() + 1);
            checks.get() == 3
        })
        .unwrap_err();
        let diagnostic = error.downcast_ref::<Diagnostic>().unwrap();
        assert_eq!(diagnostic.category, Category::Unavailable);
        assert_eq!(diagnostic.message, "Repository query cancelled");
    }

    fn read_after_progress(f: &Fixture, request: &Request) -> Value {
        // Move the mocked deadline check through preprocessing into the operation loop.
        for checks_before_timeout in 1..512 {
            let checks = std::cell::Cell::new(0);
            let expired = || {
                checks.set(checks.get() + 1);
                checks.get() >= checks_before_timeout
            };
            let result = read_scoped(
                f.temp.path(),
                request,
                Execution {
                    started: Instant::now(),
                    duration: DEADLINE,
                    cancelled: &|| false,
                    metadata_bytes: 0,
                    force_expired: Some(&expired),
                },
                || {},
                None,
            );
            if let Ok(value) = result
                && value["stop_reason"] == "time_limit"
            {
                return value;
            }
        }
        panic!("fixture never reached the deadline after making progress")
    }
    #[test]
    fn scoped_tree_and_workspace_enumeration_charge_only_matching_paths() {
        let f = Fixture::new();
        let names: Vec<_> = (0..24)
            .map(|i| format!("unrelated/long-filename-{i:03}.txt"))
            .collect();
        let mut files: Vec<_> = names.iter().map(|name| (name.as_str(), "other")).collect();
        files.extend([
            ("src[a]/wanted.txt", "match"),
            ("src[a]/other.txt", "other"),
        ]);
        let commit = commit(&f.repo, "refs/heads/main", &[f.root], &files);
        let tree = f.repo.find_commit(commit).unwrap().tree().unwrap();
        f.repo
            .checkout_head(Some(git2::build::CheckoutBuilder::new().force()))
            .unwrap();
        fs::write(f.temp.path().join("src[a]/wanted-new.txt"), "match").unwrap();
        let reader = WorkspaceReader::open(f.temp.path(), || Ok(())).unwrap();
        let execution = Execution {
            started: Instant::now(),
            duration: DEADLINE,
            cancelled: &|| false,
            metadata_bytes: 0,
            force_expired: None,
        };
        let check = || execution.check_work();
        let budget = 224;
        let unrestricted = Filter::default();
        let unrestricted = unrestricted.matcher().unwrap();
        assert!(tree_paths(&tree, &unrestricted, &execution, budget).is_err());
        assert!(
            reader
                .paths_and_revision(Some(&unrestricted), check, budget)
                .is_err()
        );

        for filter in [
            Filter {
                directory_prefix: Some("src[a]".into()),
                ..Default::default()
            },
            Filter {
                filename_contains: Some("wanted".into()),
                ..Default::default()
            },
            Filter {
                glob: Some("**/wanted*.txt".into()),
                ..Default::default()
            },
        ] {
            let directory = filter.directory_prefix.is_some();
            let matcher = filter.matcher().unwrap();
            let committed = tree_paths(&tree, &matcher, &execution, budget).unwrap();
            let (workspace, before) = reader
                .paths_and_revision(Some(&matcher), check, budget)
                .unwrap();
            assert!(committed.iter().any(|path| path == "src[a]/wanted.txt"));
            assert!(workspace.iter().any(|path| path == "src[a]/wanted-new.txt"));
            assert_eq!(committed.len(), if directory { 2 } else { 1 });
            assert_eq!(workspace.len(), if directory { 3 } else { 2 });
            let unrelated = f.temp.path().join(&names[0]);
            let original = fs::read_to_string(&unrelated).unwrap();
            fs::write(&unrelated, "changed outside the filter").unwrap();
            assert_ne!(
                reader
                    .paths_and_revision(Some(&matcher), check, budget)
                    .unwrap()
                    .1,
                before
            );
            fs::write(&unrelated, original).unwrap();
        }
    }

    #[test]
    fn workspace_untracked_staging_and_content_changes_invalidate_continuation() {
        let f = Fixture::new();
        fs::write(f.temp.path().join("untracked.txt"), "untracked\n").unwrap();
        let mut r = f.request(Operation::List {
            filter: Filter::default(),
        });
        r.target = Target::Workspace {
            workspace_id: Uuid::from_u128(3),
        };
        let before = f.read(&r);
        r.cursor = Some(before["next_cursor"].as_str().unwrap().into());
        fs::write(f.temp.path().join("src/Board.tsx"), "changed\n").unwrap();
        assert!(read(f.temp.path(), &r).is_err());
        r.cursor = None;
        let items = pages(&f, &mut r);
        assert!(items.iter().any(|i| i["path"] == "untracked.txt"));
        r.cursor = None;
        r.operation = Operation::Read {
            ranges: vec![],
            path: "untracked.txt".into(),
            start_line: 1,
            end_line: 1,
        };
        let v = f.read(&r);
        assert_eq!(v["items"][0]["lines"][0], "untracked");
        r.expected_revision = Some(v["revision"].as_str().unwrap().into());
        let mut index = f.repo.index().unwrap();
        index.add_path(Path::new("untracked.txt")).unwrap();
        index.write().unwrap();
        assert!(read(f.temp.path(), &r).is_err());
    }
    #[test]
    fn direct_non_ancestor_merge_base_root_merge_parent_and_old_interval() {
        let f = Fixture::new();
        let a = commit(&f.repo, "refs/heads/a", &[f.root], &[("old.txt", "a\n")]);
        let b = commit(&f.repo, "refs/heads/b", &[f.root], &[("new.txt", "b\n")]);
        let merge = commit(
            &f.repo,
            "refs/heads/merged",
            &[a, b],
            &[("merged.txt", "merge\n")],
        );
        fs::write(f.temp.path().join("dirty.txt"), "dirty\n").unwrap();
        let mut r = f.request(diff(
            Some(a.to_string()),
            Some(b.to_string()),
            Comparison::Direct,
            None,
            None,
        ));
        r.limit = 50;
        let v = f.read(&r);
        assert_eq!(v["base_commit"], a.to_string());
        assert_eq!(v["end_commit"], b.to_string());
        assert!(!v.to_string().contains("dirty.txt"));
        assert_eq!(v["items"].as_array().unwrap().len(), 2);
        r.operation = diff(
            Some(a.to_string()),
            Some(b.to_string()),
            Comparison::MergeBase,
            None,
            None,
        );
        assert_eq!(f.read(&r)["base_commit"], f.root.to_string());
        r.operation = diff(
            None,
            Some(merge.to_string()),
            Comparison::Direct,
            None,
            None,
        );
        assert!(read(f.temp.path(), &r).is_err());
        r.operation = diff(
            None,
            Some(merge.to_string()),
            Comparison::Direct,
            Some(2),
            None,
        );
        assert_eq!(f.read(&r)["base_commit"], b.to_string());
        r.operation = diff(
            None,
            Some(f.root.to_string()),
            Comparison::Direct,
            None,
            None,
        );
        assert!(f.read(&r)["base_commit"].is_null());
        r.operation = diff(
            None,
            Some(a.to_string()),
            Comparison::Direct,
            None,
            Some("old.txt"),
        );
        let patch = f.read(&r);
        assert_eq!(patch["base_commit"], f.root.to_string());
        assert!(patch["items"][0]["patch"].as_str().unwrap().contains("+a"));
        r.operation = diff(
            Some(a.to_string()),
            Some(b.to_string()),
            Comparison::Direct,
            None,
            Some("old.txt"),
        );
        assert_eq!(f.read(&r)["items"][0]["new_status"], "missing");
        r.target = Target::Workspace {
            workspace_id: Uuid::from_u128(3),
        };
        assert!(read(f.temp.path(), &r).is_err());
        r.operation = diff(
            Some(f.root.to_string()),
            None,
            Comparison::Worktree,
            None,
            None,
        );
        assert!(
            f.read(&r)["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|i| i["path"] == "dirty.txt")
        );
    }
    #[test]
    fn unrelated_roots_direct_diff_and_explicit_missing_merge_base() {
        let f = Fixture::new();
        let other = commit(
            &f.repo,
            "refs/heads/unrelated",
            &[],
            &[("other", "other\n")],
        );
        let mut r = f.request(diff(
            Some(f.root.to_string()),
            Some(other.to_string()),
            Comparison::Direct,
            None,
            None,
        ));
        assert!(!f.read(&r)["items"].as_array().unwrap().is_empty());
        r.operation = diff(
            Some(f.root.to_string()),
            Some(other.to_string()),
            Comparison::MergeBase,
            None,
            None,
        );
        assert!(read(f.temp.path(), &r).is_err());
        r.operation = diff(
            None,
            Some(f.root.to_string()),
            Comparison::Direct,
            Some(1),
            None,
        );
        assert!(read(f.temp.path(), &r).is_err());
    }
    #[test]
    fn regex_continuations_match_find_iter_including_adjacent_empty_suppression() {
        let f = Fixture::new();
        let text = "aaあaa\r\nあ\n\n";
        commit(&f.repo, "refs/heads/main", &[f.root], &[("text", text)]);
        for pattern in [
            "a*", "(?:)", "^|$", "a+z|.", "\\b", "aa|(?:)", "a?|あ", "a.*|$",
        ] {
            let re = regex::Regex::new(pattern).unwrap();
            let expected: Vec<_> = text
                .lines()
                .enumerate()
                .flat_map(|(n, l)| {
                    re.find_iter(l).map(move |m| {
                        json!([
                            n + 1,
                            l[..m.start()].chars().count() + 1,
                            l[..m.end()].chars().count() + 1,
                            m.as_str()
                        ])
                    })
                })
                .collect();
            let mut r = f.request(grep(pattern, Syntax::Regex, Output::Content));
            let actual: Vec<_> = pages(&f, &mut r)
                .into_iter()
                .map(|i| {
                    json!([
                        i["line"],
                        i["column"],
                        i["end_column_exclusive"],
                        i["matched"]
                    ])
                })
                .collect();
            assert_eq!(actual, expected, "{pattern}");
            let r = f.request(grep(pattern, Syntax::Regex, Output::Count));
            assert_eq!(f.read(&r)["items"][0]["count"], expected.len(), "{pattern}");
        }
    }
    #[test]
    fn count_finishes_past_the_old_match_limit_and_resumes_after_deadline() {
        let f = Fixture::new();
        let text = "x".repeat(150_000);
        commit(&f.repo, "refs/heads/main", &[f.root], &[("text", &text)]);
        let mut request = f.request(grep("x", Syntax::Literal, Output::Count));
        let full = f.read(&request);
        assert_eq!(full["complete"], true);
        assert_eq!(full["items"][0]["count"], text.len());

        let partial = read_after_progress(&f, &request);
        assert_eq!(partial["items"], json!([]));
        request.cursor = Some(partial["next_cursor"].as_str().unwrap().into());
        let last = f.read(&request);
        assert_eq!(last["complete"], true);
        assert_eq!(last["items"][0]["count"], text.len());
    }
    #[test]
    fn ref_selectors_do_not_expose_revparse_expressions_or_regex() {
        let f = Fixture::new();
        for invalid in [
            "HEAD~1",
            "main^{/fixture}",
            "main:src/Board.tsx",
            "main@{0}",
            "main..main",
            "https://example.invalid/repo",
        ] {
            let mut r = f.request(Operation::Log { base: None });
            r.target = Target::Commit {
                r#ref: invalid.into(),
            };
            assert!(read(f.temp.path(), &r).is_err(), "{invalid}");
        }
        f.repo
            .tag_lightweight("v1", f.repo.find_commit(f.root).unwrap().as_object(), false)
            .unwrap();
        assert_eq!(resolve(&f.repo, "v1").unwrap(), f.root);
        assert_eq!(resolve(&f.repo, "refs/heads/main").unwrap(), f.root);
    }
    #[test]
    fn log_fixed_head_and_base_with_equal_timestamps() {
        let f = Fixture::new();
        let a = commit(&f.repo, "refs/heads/main", &[f.root], &[("a", "a")]);
        let b = commit(&f.repo, "refs/heads/main", &[a], &[("b", "b")]);
        let mut r = f.request(Operation::Log { base: None });
        let first = f.read(&r);
        assert_eq!(first["items"][0]["sha"], b.to_string());
        r.cursor = Some(first["next_cursor"].as_str().unwrap().into());
        commit(&f.repo, "refs/heads/main", &[b], &[("c", "c")]);
        let rest = pages(&f, &mut r);
        assert_eq!(rest.len(), 2);
        assert_eq!(rest[0]["sha"], a.to_string());
        assert_eq!(rest[1]["sha"], f.root.to_string());
        let mut r = f.request(Operation::Log {
            base: Some(a.to_string()),
        });
        r.target = Target::Commit {
            r#ref: b.to_string(),
        };
        let all = pages(&f, &mut r);
        assert_eq!(all.len(), 1);
    }
    #[test]
    fn private_binary_huge_symlink_gitlink_and_invalid_ranges() {
        let f = Fixture::new();
        let huge = "x".repeat(TEXT_BUFFER + 1);
        let sha = commit(
            &f.repo,
            "refs/heads/main",
            &[f.root],
            &[
                (".env", "secret"),
                ("secrets/token", "secret"),
                ("key.pem", "secret"),
                ("binary", "\0"),
                ("large", &huge),
                ("safe", "ok\n"),
            ],
        );
        let tree = f.repo.find_commit(sha).unwrap().tree().unwrap();
        let mut builder = f.repo.treebuilder(Some(&tree)).unwrap();
        builder
            .insert("link", f.repo.blob(b"safe").unwrap(), 0o120000)
            .unwrap();
        builder.insert("module", f.root, 0o160000).unwrap();
        let oid = builder.write().unwrap();
        let sig = git2::Signature::now("fixture", "fixture@example.invalid").unwrap();
        f.repo
            .commit(
                Some("refs/heads/types"),
                &sig,
                &sig,
                "types",
                &f.repo.find_tree(oid).unwrap(),
                &[],
            )
            .unwrap();
        let mut r = f.request(Operation::List {
            filter: Filter::default(),
        });
        r.target = Target::Commit {
            r#ref: "types".into(),
        };
        r.limit = 50;
        let paths = f.read(&r)["items"].clone();
        assert_eq!(paths.as_array().unwrap().len(), 3);
        for path in [
            ".env",
            "../safe",
            "secrets/token",
            "link",
            "module",
            "/etc/passwd",
            "key.pem",
        ] {
            r.operation = Operation::Read {
                ranges: vec![],
                path: path.into(),
                start_line: 1,
                end_line: 1,
            };
            assert!(read(f.temp.path(), &r).is_err());
        }
        for (path, status) in [("binary", "binary"), ("large", "too_large")] {
            r.operation = Operation::Read {
                ranges: vec![],
                path: path.into(),
                start_line: 1,
                end_line: 1,
            };
            assert_eq!(f.read(&r)["items"][0]["status"], status);
        }
        for (start, end) in [(0, 1), (2, 1), (2, 3)] {
            r.operation = Operation::Read {
                ranges: vec![],
                path: "safe".into(),
                start_line: start,
                end_line: end,
            };
            assert!(read(f.temp.path(), &r).is_err());
        }
        r.operation = Operation::Read {
            ranges: vec![],
            path: "safe".into(),
            start_line: 1,
            end_line: 200,
        };
        assert_eq!(
            f.read(&r)["items"][0],
            json!({"range_index":1,"path":"safe","start_line":1,"end_line":200,"actual_start_line":1,"actual_end_line":1,
                "total_lines":1,"revision":hash(b"ok\n"),"status":"text","lines":["ok"]})
        );
        r.operation = Operation::List {
            filter: Filter {
                glob: Some("[".into()),
                ..Default::default()
            },
        };
        assert!(read(f.temp.path(), &r).is_err());
        r.operation = Operation::List {
            filter: Filter {
                glob: Some("s*".into()),
                ..Default::default()
            },
        };
        assert_eq!(f.read(&r)["items"][0]["path"], "safe");
    }
    #[test]
    fn kanban_style_import_and_usage_evidence_in_two_first_reads() {
        let f = Fixture::new();
        let mut r = f.request(grep("Board", Syntax::Literal, Output::Content));
        r.limit = 20;
        let v = f.read(&r);
        assert_eq!(v["complete"], true);
        let items = v["items"].as_array().unwrap();
        assert!(
            items
                .iter()
                .any(|i| i["line"] == 1 && i["path"] == "src/入口.tsx")
        );
        assert!(items.iter().any(|i| i["line"] == 2));
        r.operation = Operation::Read {
            ranges: vec![],
            path: "src/Board.tsx".into(),
            start_line: 1,
            end_line: 1,
        };
        assert!(
            f.read(&r)["items"][0]["lines"][0]
                .as_str()
                .unwrap()
                .contains("function Board")
        );
    }
    #[test]
    fn batch_reads_preserve_range_order_revisions_failures_and_output() {
        let f = Fixture::new();
        let legacy: Operation = serde_json::from_value(
            json!({"kind":"read","path":"src/入口.tsx","start_line":1,"end_line":1}),
        )
        .unwrap();
        let old = f.read(&f.request(legacy));
        let revision = old["items"][0]["revision"].clone();
        let mut ranges = vec![
            json!({"path":"src/入口.tsx","start_line":1,"end_line":1,"expected_revision":revision});
            9
        ];
        let mut request =
            f.request(serde_json::from_value(json!({"kind":"read","ranges":ranges})).unwrap());
        request.limit = 20;
        let full = f.read(&request);
        assert_eq!(full["items"].as_array().unwrap().len(), 9);
        assert_eq!(full["complete"], true);
        assert_eq!(full["items"][0]["lines"], old["items"][0]["lines"]);
        ranges[0]["expected_revision"] = json!("stale");
        ranges[1]["path"] = json!(".git/config");
        ranges[2]["path"] = json!("missing");
        ranges[3]["start_line"] = json!(3);
        ranges[3]["end_line"] = json!(200);
        ranges[4]["start_line"] = json!(2);
        ranges[4]["end_line"] = json!(200);
        request.operation = serde_json::from_value(json!({"kind":"read","ranges":ranges})).unwrap();
        let partial = f.read(&request);
        assert_eq!(partial["items"][0]["status"], "revision_mismatch");
        assert_eq!(partial["items"][1]["status"], "unsafe_or_unlisted");
        assert_eq!(partial["items"][2]["status"], "unsafe_or_unlisted");
        assert_eq!(partial["items"][3]["status"], "range_out_of_bounds");
        assert_eq!(partial["items"][4]["actual_end_line"], 2);
        assert_eq!(partial["items"][4]["total_lines"], 2);
        assert_eq!(partial["items"][4]["lines"], json!(["<Board />"]));
        assert_eq!(partial["complete"], false);
        assert!(partial["next_cursor"].is_null());
        request.limit = 2;
        let rows = limited_read_pages(&f, &mut request, false);
        assert_eq!(rows.len(), 9);
        assert_eq!(rows[0]["status"], "revision_mismatch");
        request.cursor = None;
        request.limit = 20;
        request.operation=serde_json::from_value(json!({"kind":"read","path":"src/入口.tsx","start_line":1,"end_line":1,"ranges":[{"path":"src/入口.tsx","start_line":1,"end_line":1}]})).unwrap();
        assert!(read(f.temp.path(), &request).is_err());
        fs::write(f.temp.path().join("src/入口.tsx"), "x".repeat(40000)).unwrap();
        request.target = Target::Workspace {
            workspace_id: Uuid::from_u128(3),
        };
        request.operation=serde_json::from_value(json!({"kind":"read","ranges":[{"path":"src/入口.tsx","start_line":1,"end_line":1},{"path":"src/入口.tsx","start_line":1,"end_line":1}]})).unwrap();
        let bounded = f.read(&request);
        assert_eq!(bounded["items"].as_array().unwrap().len(), 1);
        assert_eq!(bounded["stop_reason"], "output_byte_limit");
        request.cursor = Some(bounded["next_cursor"].as_str().unwrap().into());
        let next = f.read(&request);
        assert_eq!(next["items"][0]["range_index"], 2);
        assert_eq!(next["complete"], true);
        request.cursor = None;
        request.target = Target::Commit {
            r#ref: "main".into(),
        };
        assert_eq!(f.read(&request)["complete"], true);
    }

    fn limited_read_pages(f: &Fixture, request: &mut Request, complete: bool) -> Vec<Value> {
        let mut items = Vec::new();
        for _ in 0..64 {
            let page = f.read(request);
            assert!(page.to_string().len() <= OUTPUT);
            assert!(page["operation"].get("ranges").is_none());
            items.extend(page["items"].as_array().unwrap().iter().cloned());
            let Some(cursor) = page["next_cursor"].as_str() else {
                assert_eq!(page["complete"], complete);
                if !complete {
                    assert_eq!(page["stop_reason"], "range_failure");
                }
                return items;
            };
            request.cursor = Some(cursor.into());
        }
        panic!("read did not finish")
    }

    #[test]
    fn read_pages_reconstruct_unicode_and_escaped_fragments_and_keep_eof() {
        let f = Fixture::new();
        let long = "é🐱\t\r\u{1f}\\".repeat(80_000);
        let lines = "short\n".repeat(220);
        let mixed = format!("{lines}{long}\nlast\n");
        commit(&f.repo, "refs/heads/main", &[f.root], &[("mixed", &mixed)]);
        let mut request = f.request(Operation::Read {
            path: "mixed".into(),
            start_line: 1,
            end_line: 220,
            ranges: vec![],
        });
        let first = f.read(&request);
        assert_eq!(first["complete"], true);
        assert_eq!(first["items"][0]["lines"].as_array().unwrap().len(), 220);

        request.limit = 20;
        request.operation = Operation::Read {
            path: "mixed".into(),
            start_line: 219,
            end_line: 990,
            ranges: vec![],
        };
        let rows = limited_read_pages(&f, &mut request, true);
        let mut joined = String::new();
        for row in rows.iter().filter(|row| row.get("line_fragment").is_some()) {
            assert_eq!(row["actual_start_line"], 221);
            let fragment = &row["line_fragment"];
            assert_eq!(fragment["start_byte"], joined.len());
            joined.push_str(row["lines"][0].as_str().unwrap());
            assert_eq!(fragment["end_byte"], joined.len());
            assert_eq!(fragment["line_complete"], joined.len() == long.len());
            assert_eq!(row["revision"], hash(mixed.as_bytes()));
        }
        assert_eq!(joined, long);
        assert_eq!(rows[0]["lines"], json!(["short", "short"]));
        assert_eq!(rows.last().unwrap()["actual_end_line"], 222);
        assert_eq!(rows.last().unwrap()["lines"], json!(["last"]));

        f.repo
            .checkout_head(Some(git2::build::CheckoutBuilder::new().force()))
            .unwrap();
        request.cursor = None;
        request.target = Target::Workspace {
            workspace_id: Uuid::from_u128(3),
        };
        request.operation = Operation::Read {
            path: "mixed".into(),
            start_line: 221,
            end_line: 221,
            ranges: vec![],
        };
        request.cursor = Some(f.read(&request)["next_cursor"].as_str().unwrap().into());
        fs::write(f.temp.path().join("mixed"), mixed.replace("last", "edit")).unwrap();
        assert!(
            read(f.temp.path(), &request)
                .unwrap_err()
                .to_string()
                .contains("Revision mismatch")
        );
    }

    #[test]
    fn line_reads_report_an_existing_empty_file_in_both_forms() {
        let f = Fixture::new();
        commit(&f.repo, "refs/heads/main", &[f.root], &[("empty", "")]);
        for op in [
            json!({"kind":"read","path":"empty","start_line":1,"end_line":10}),
            json!({"kind":"read","ranges":[{"path":"empty","start_line":1,"end_line":10}]}),
        ] {
            let value = f.read(&f.request(serde_json::from_value(op).unwrap()));
            let row = &value["items"][0];
            assert_eq!(value["complete"], true);
            assert_eq!(row["status"], "empty");
            assert_eq!(row["total_lines"], 0);
            assert_eq!(row["lines"], json!([]));
        }
    }
}

#[cfg(test)]
mod more_tests {
    use std::fs;

    use super::*;
    #[test]
    fn escaped_output_budget_and_in_file_continuation_lose_no_hits() {
        let temp = tempfile::tempdir().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let line = format!("needle{}", "猫\t\"".repeat(150));
        let text = (0..100).map(|_| format!("{line}\n")).collect::<String>();
        let mut builder = repo.treebuilder(None).unwrap();
        builder
            .insert("large.txt", repo.blob(text.as_bytes()).unwrap(), 0o100644)
            .unwrap();
        let tree = repo.find_tree(builder.write().unwrap()).unwrap();
        let sig = git2::Signature::now("fixture", "fixture@example.invalid").unwrap();
        let sha = repo
            .commit(Some("refs/heads/main"), &sig, &sig, "large", &tree, &[])
            .unwrap();
        let mut r:Request=serde_json::from_value(json!({"project_id":Uuid::from_u128(1),"repository_id":Uuid::from_u128(2),"target":{"mode":"commit","ref":"main"},"operation":{"kind":"grep","query":"needle","syntax":"literal","case_sensitive":true,"output":"content","context_lines":2},"limit":50})).unwrap();
        let mut lines = Vec::new();
        let mut saw_output_limit = false;
        loop {
            let v = read(temp.path(), &r).unwrap();
            assert!(v["item_bytes"].as_u64().unwrap() <= OUTPUT as u64);
            let bytes: usize = v["items"]
                .as_array()
                .unwrap()
                .iter()
                .chain(v["exclusions"].as_array().unwrap())
                .map(|i| i.to_string().len() + 1)
                .sum();
            assert_eq!(v["item_bytes"], bytes);
            lines.extend(
                v["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|i| i["line"].as_u64().unwrap()),
            );
            saw_output_limit |= v["stop_reason"] == "output_byte_limit";
            if v["complete"] == true {
                break;
            }
            r.cursor = Some(v["next_cursor"].as_str().unwrap().into());
        }
        assert!(saw_output_limit);
        assert_eq!(lines, (1..=100).collect::<Vec<_>>());
        r.cursor = None;
        r.expected_revision = Some(
            read(temp.path(), &r).unwrap()["revision"]
                .as_str()
                .unwrap()
                .into(),
        );
        r.target = Target::Commit {
            r#ref: sha.to_string(),
        };
        r.operation = Operation::Read {
            ranges: vec![],
            path: "large.txt".into(),
            start_line: 1,
            end_line: 1,
        };
        assert_eq!(read(temp.path(), &r).unwrap()["items"][0]["lines"][0], line);
    }
    #[cfg(unix)]
    #[test]
    fn live_parent_symlink_never_reads_external_content() {
        let temp = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        fs::create_dir(temp.path().join("src")).unwrap();
        fs::write(temp.path().join("src/file"), "safe\n").unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(Path::new("src/file")).unwrap();
        index.write().unwrap();
        let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
        let sig = git2::Signature::now("fixture", "fixture@example.invalid").unwrap();
        repo.commit(Some("HEAD"), &sig, &sig, "safe", &tree, &[])
            .unwrap();
        fs::write(outside.path().join("file"), "outside-private\n").unwrap();
        fs::rename(temp.path().join("src"), temp.path().join("saved")).unwrap();
        std::os::unix::fs::symlink(outside.path(), temp.path().join("src")).unwrap();
        let r:Request=serde_json::from_value(json!({"project_id":Uuid::from_u128(1),"repository_id":Uuid::from_u128(2),"target":{"mode":"workspace","workspace_id":Uuid::from_u128(3)},"operation":{"kind":"read","path":"src/file","start_line":1,"end_line":1}})).unwrap();
        assert!(read(temp.path(), &r).is_err());
    }
}

#[cfg(test)]
mod measurements {
    use super::*;
    /// Compare whole-repository sparse grep against the same fixed source at both worker slots.
    #[test]
    #[ignore]
    fn measure_sparse_grep_concurrent() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let sha = resolve(&Repository::open(&root).unwrap(), "HEAD")
            .unwrap()
            .to_string();
        let start = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            for needle in [
                concat!("lvk694_0f5ba17a", "__no_match__b6d8279"),
                concat!("fn ", "measure_repository_exploration()"),
            ] {
                let root = &root;
                let sha = &sha;
                let start = &start;
                scope.spawn(move || {
                    let request = Request {
                        project_id: Uuid::from_u128(1), repository_id: Uuid::from_u128(2),
                        target: Target::Commit { r#ref: sha.clone() },
                        operation: Operation::Grep {
                            query: needle.into(), syntax: Syntax::Literal, case_sensitive: true,
                            output: Output::Count, context_lines: 0, filter: Filter::default(),
                        },
                        limit: 20, cursor: None, expected_revision: None,
                    };
                    start.wait();
                    let value = read(root, &request).unwrap();
                    assert_eq!(value["complete"], true);
                    assert!(value["next_cursor"].is_null());
                    println!("{}", json!({"sha":sha,"calls":1,"items":value["items"].as_array().unwrap().len(),
                        "attempted_files":value["attempted_files"],"scan_bytes_charged":value["scan_bytes_charged"],
                        "elapsed_ms":value["elapsed_ms"],"exclusions":value["exclusions_total"],"structured_bytes":value.to_string().len()}));
                });
            }
        });
    }

    /// Explicit contributor measurement. Reads this checkout's committed HEAD only.
    /// No transport/network latency is measured by this engine-level harness.
    #[test]
    #[ignore]
    fn measure_repository_exploration() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let repo = Repository::open(&root).unwrap();
        let sha = resolve(&repo, "HEAD").unwrap().to_string();
        let grep = |q: &str, dir: &str, file: Option<&str>, syntax: Syntax| Operation::Grep {
            query: q.into(),
            syntax,
            case_sensitive: true,
            output: Output::Content,
            context_lines: 1,
            filter: Filter {
                directory_prefix: Some(dir.into()),
                filename_contains: file.map(str::to_owned),
                glob: None,
            },
        };
        let range = |path: &str, start, end| Operation::Read {
            ranges: vec![],
            path: path.into(),
            start_line: start,
            end_line: end,
        };
        let operations = vec![
            grep(
                "LocalProjectKanban",
                "packages/local-web/src/routes",
                None,
                Syntax::Literal,
            ),
            range(
                "packages/local-web/src/routes/_app.projects.$projectId.tsx",
                1,
                8,
            ),
            range(
                "packages/web-core/src/pages/kanban/LocalProjectKanban.tsx",
                1,
                5,
            ),
            grep(
                "KanbanContainer",
                "packages/web-core/src/pages/kanban",
                Some("ProjectKanban.tsx"),
                Syntax::Literal,
            ),
            range(
                "packages/web-core/src/pages/kanban/ProjectKanban.tsx",
                1,
                15,
            ),
            range(
                "packages/web-core/src/pages/kanban/ProjectKanban.tsx",
                109,
                115,
            ),
            grep(
                "KanbanBoard|KanbanGrid",
                "packages/web-core/src/features/kanban/ui",
                Some("KanbanContainer.tsx"),
                Syntax::Regex,
            ),
            range(
                "packages/web-core/src/features/kanban/ui/KanbanContainer.tsx",
                50,
                65,
            ),
            range(
                "packages/web-core/src/features/kanban/ui/KanbanContainer.tsx",
                1094,
                1145,
            ),
        ];
        let started = Instant::now();
        let mut calls = 0;
        let mut bytes = 0;
        let mut evidence = Vec::new();
        for operation in operations {
            let mut request = Request {
                project_id: Uuid::from_u128(1),
                repository_id: Uuid::from_u128(2),
                target: Target::Commit { r#ref: sha.clone() },
                operation,
                limit: 20,
                cursor: None,
                expected_revision: None,
            };
            loop {
                let v = read(&root, &request).unwrap();
                calls += 1;
                bytes += v.to_string().len();
                assert_eq!(v["source_head"], sha);
                assert_eq!(v["exclusions_total"], 0);
                evidence.push(json!({"kind":v["operation"]["kind"],"items":v["items"].as_array().unwrap().len(),"bytes":v.to_string().len(),"engine_ms":v["elapsed_ms"],"complete":v["complete"]}));
                if v["complete"] == true {
                    break;
                }
                request.cursor = Some(v["next_cursor"].as_str().unwrap().into());
            }
        }
        println!(
            "{}",
            json!({"scenario":"Kanban route/import/usage trace","sha":sha,"execution":"in_process_shared_engine","logical_tool_calls":calls,"wire_round_trips":null,"response_bytes":bytes,"wall_ms":started.elapsed().as_millis(),"completed":true,"pages":evidence})
        );
    }
}
