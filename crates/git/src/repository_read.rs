//! Typed, bounded local Git exploration. Callers resolve and authorise registered
//! repository/workspace roots. No checkout, subprocess, filters or object writes.
use std::{
    collections::{BTreeSet, HashMap},
    io::{BufReader, ErrorKind, Read},
    path::Path,
    time::Instant,
};

use anyhow::{Result, ensure};
use git2::{AttrCheckFlags, AttrValue, Oid, Repository, Tree};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use utils::mcp_error::{Category, Diagnostic, Outcome};
use uuid::Uuid;

use crate::reference::{Content, MAX_REFERENCE_BYTES, allowed_path};

pub const OUTPUT: usize = 64 * 1024;
const PAGE_BYTES: usize = OUTPUT - 4 * 1024;
// A patch or line count can hold two inputs and Git's edit script at once.
const DIFF_BUFFER: usize = MAX_REFERENCE_BYTES;
const CURSOR_VERSION: u8 = 5;

mod text;
use text::{GrepScan, ReadScan, Scan, TextInput};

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
    /// Result items per page (default 20, capped at 50). Item and exclusion data is paged around 64 KiB.
    #[serde(default = "default_limit")]
    #[schemars(range(min = 1))]
    pub limit: usize,
    /// Repeat the original request with next_cursor. Restart on a revision mismatch.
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
    /// Result items per page (default 20, capped at 50). Item and exclusion data is paged around 64 KiB.
    #[serde(default = "default_limit")]
    #[schemars(range(min = 1))]
    pub limit: usize,
    /// Repeat the original request with next_cursor. Restart on a revision mismatch.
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
    /// Long lines are truncated at a UTF-8 boundary and report line_truncated and original_line_bytes.
    /// Invalid UTF-8 is replaced per line and reported as invalid_utf8. NUL marks the file binary.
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
    /// Invalid UTF-8 is replaced per line and reported as invalid_utf8. NUL marks the file binary.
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
    /// Fixed HEAD in topological/time order. All filters must match. Time is committer
    /// time, not publication time (use Auto-merge history for official publication).
    /// Author, committer and message use case-sensitive literal substrings of 1–1024
    /// UTF-8 bytes without NUL, CR or LF. Non-UTF-8 fields never match.
    /// Signatures return name/email (up to 256 characters each, null for invalid UTF-8)
    /// and truncated. Commit metadata may mention private paths. Check next_cursor
    /// until complete, including a possible empty final page.
    Log {
        /// Exclude the base and all its ancestors, including through merge parents.
        base: Option<String>,
        /// Follow only the first parent of each commit (default false).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        first_parent: bool,
        /// Inclusive committer time, RFC 3339 with explicit time zone.
        #[serde(skip_serializing_if = "Option::is_none")]
        since: Option<String>,
        /// Exclusive committer time, RFC 3339 with explicit time zone.
        #[serde(skip_serializing_if = "Option::is_none")]
        until: Option<String>,
        /// Match the original author name or email.
        #[serde(skip_serializing_if = "Option::is_none")]
        author: Option<String>,
        /// Match the original committer name or email.
        #[serde(skip_serializing_if = "Option::is_none")]
        committer: Option<String>,
        /// Match the full subject and body. Only the summary (up to 2000 characters) is returned.
        #[serde(skip_serializing_if = "Option::is_none")]
        message: Option<String>,
        /// Exact eligible repository-relative regular file. Compare content and mode with
        /// the first parent even for merges (empty tree for roots). Renames count as
        /// deletion and addition, with no tracking across names.
        #[serde(skip_serializing_if = "Option::is_none")]
        path: Option<String>,
    },
    /// Commit diff uses direct or merge_base. With no base, use the selected end's parent (root: empty tree).
    /// Supply parent when the selected end is a merge and base is omitted. Workspace diff uses worktree or
    /// workspace_target with end and parent omitted. workspace_target uses the recorded target's merge base.
    Diff {
        base: Option<String>,
        end: Option<String>,
        comparison: Comparison,
        parent: Option<usize>,
        path: Option<String>,
        /// For a pathless diff, summary aggregates all eligible paths. Files returns pageable line counts.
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
        self.matcher_with_directory(allowed_path)
    }

    /// Compile the common search filter using the caller's directory policy.
    pub fn matcher_with_directory(
        &self,
        allowed_directory: impl Fn(&str) -> bool,
    ) -> Result<PathMatcher<'_>, Diagnostic> {
        if self
            .directory_prefix
            .as_ref()
            .is_some_and(|path| !allowed_directory(path))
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

pub struct PathMatcher<'a> {
    directory: Option<&'a str>,
    filename: Option<&'a str>,
    glob: Option<globset::GlobMatcher>,
}

fn inside(path: &str, directory: &str) -> bool {
    path.strip_prefix(directory)
        .is_some_and(|tail| tail.starts_with('/'))
}

impl PathMatcher<'_> {
    pub fn matches(&self, path: impl AsRef<Path>) -> bool {
        let path = path.as_ref();
        let text = path.to_string_lossy();
        self.directory
            .is_none_or(|directory| inside(&text, directory))
            && self
                .filename
                .is_none_or(|name| text.rsplit('/').next().unwrap_or(&text).contains(name))
            && self.glob.as_ref().is_none_or(|glob| glob.is_match(path))
    }

    pub fn may_descend(&self, path: &str) -> bool {
        self.directory.is_none_or(|directory| {
            directory == path || inside(path, directory) || inside(directory, path)
        })
    }
}

fn validation(message: &'static str) -> Diagnostic {
    let mut diagnostic = Diagnostic::new(Category::Validation, Outcome::Failed);
    diagnostic.message = message;
    diagnostic
}

pub fn grep_regex(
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
    exclusions: usize,
    version: u8,
    query: String,
    head: String,
    base: Option<String>,
    end: String,
    revision: String,
    file: usize,
    item: usize,
    // Grep resumes at a raw line offset and a byte boundary in that line's lossy text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    match_byte: Option<usize>,
    content_revision: Option<String>,
    range_failed: bool,
}
impl Cursor {
    fn encode(&self) -> Result<String> {
        Ok(serde_json::to_string(self)?)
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
fn resolve_pinned(repo: &Repository, selector: &str, pinned: Option<&str>) -> Result<Oid> {
    let Some(pinned) = pinned else {
        return resolve(repo, selector);
    };
    ensure!(pinned.len() == 40, validation("Invalid cursor commit OID"));
    let pinned = Oid::from_str(pinned)?;
    // Symbolic selectors keep the commit resolved on the first page.
    if selector.len() == 40 && selector.bytes().all(|b| b.is_ascii_hexdigit()) {
        ensure!(
            Oid::from_str(selector)? == pinned,
            validation("Cursor commit does not match the requested OID")
        );
    }
    Ok(repo.find_commit(pinned)?.id())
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

fn log_bound(value: Option<&str>) -> Result<Option<(i64, u32, &str)>, Diagnostic> {
    value
        .map(|raw| {
            let time = chrono::DateTime::parse_from_rfc3339(raw)
                .map_err(|_| validation("since and until require RFC 3339 with a time zone"))?;
            // Chrono validates the whole timestamp but skips digits past nanoseconds.
            // Keep leading zeros for lexical comparison and drop insignificant trailing zeros.
            let remainder = raw
                .split_once('.')
                .and_then(|(_, fraction)| fraction.split_once(|c: char| !c.is_ascii_digit()))
                .and_then(|(digits, _)| digits.get(9..))
                .unwrap_or_default()
                .trim_end_matches('0');
            Ok((time.timestamp(), time.timestamp_subsec_nanos(), remainder))
        })
        .transpose()
}

fn signature_matches(signature: &git2::Signature<'_>, query: &str) -> bool {
    signature.name().is_some_and(|name| name.contains(query))
        || signature.email().is_some_and(|email| email.contains(query))
}

fn log_signature(signature: &git2::Signature<'_>) -> Value {
    let name = signature.name().map(|s| grep_excerpt(s, 256));
    let email = signature.email().map(|s| grep_excerpt(s, 256));
    json!({
        "name": name.map(|(s, _)| s),
        "email": email.map(|(s, _)| s),
        "truncated": name.is_some_and(|(_, cut)| cut) || email.is_some_and(|(_, cut)| cut),
    })
}

fn log_path_matches(commit: &git2::Commit<'_>, path: Option<&str>) -> Result<bool> {
    let Some(path) = path else { return Ok(true) };
    let regular_file = |tree: &Tree<'_>| -> Result<_> {
        Ok(tree_entry(Some(tree), path)?
            .filter(|entry| matches!(entry.filemode(), 0o100644 | 0o100755))
            .map(|entry| (entry.id(), entry.filemode())))
    };
    let parent = if commit.parent_count() == 0 {
        None
    } else {
        regular_file(&commit.parent(0)?.tree()?)?
    };
    Ok(regular_file(&commit.tree()?)? != parent)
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

fn scan_worktree(root: &Path, path: &str, cap: usize) -> Result<(Content, usize)> {
    let Some((file, size)) = utils::reference_file::open_regular(root, Path::new(path))? else {
        return Ok((Content::Missing, 0));
    };
    if size > cap as u64 {
        return Ok((Content::TooLarge, 0));
    }
    let mut bytes = Vec::with_capacity(size as usize);
    file.take(cap as u64 + 1).read_to_end(&mut bytes)?;
    let length = bytes.len();
    if length > cap {
        return Ok((Content::TooLarge, 0));
    }
    Ok((text_content(bytes), length))
}

fn tree_paths(tree: &Tree<'_>, matcher: &PathMatcher<'_>) -> Result<Vec<String>> {
    let mut paths = Vec::new();
    let mut stopped = None;
    let walked = tree.walk(git2::TreeWalkMode::PreOrder, |root, entry| {
        let result = (|| {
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
                paths.push(path);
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
    paths.sort_unstable();
    Ok(paths)
}

/// One repository/index open per observation.
struct WorkspaceReader {
    root: std::path::PathBuf,
    repo: Repository,
    index: git2::Index,
}
impl WorkspaceReader {
    fn open(root: &Path) -> Result<Self> {
        let repo = Repository::open(root)?;
        let index = repo.index()?;
        Ok(Self {
            root: root.to_owned(),
            repo,
            index,
        })
    }

    fn regular_path(&self, path: &str) -> Result<bool> {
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
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn scan(&self, path: &str, cap: usize) -> Result<(Content, usize)> {
        if !self.regular_path(path)? {
            return Ok((Content::Unsupported, 0));
        }
        scan_worktree(&self.root, path, cap)
    }

    fn contains(&self, path: &str) -> Result<bool> {
        let path = Path::new(path);
        if self
            .index
            .get_path(path, 0)
            .is_some_and(|entry| matches!(entry.mode, 0o100644 | 0o100755))
        {
            return Ok(true);
        }
        match self.repo.status_file(path) {
            Ok(status) => Ok(!status.is_empty() && !status.is_ignored()),
            Err(error)
                if matches!(
                    error.code(),
                    git2::ErrorCode::NotFound | git2::ErrorCode::Ambiguous
                ) =>
            {
                Ok(false)
            }
            Err(error) => Err(error.into()),
        }
    }

    fn observe_workspace(&self, mut on_path: impl FnMut(&str)) -> Result<String> {
        let mut revision = self.start_observation()?;
        // Observe the whole workspace even when the caller only collects matching paths.
        let mut observe = |path: &str, revision: &mut Sha256| -> Result<()> {
            if allowed_path(path) {
                self.observe_path(revision, path)?;
                on_path(path);
            }
            Ok(())
        };
        revision.update(b"index\0");
        for entry in self.index.iter() {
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
        revision.update(b"status\0");
        for entry in statuses.iter() {
            if let Some(path) = entry.path() {
                observe(path, &mut revision)?;
            }
        }
        Ok(format!("{:x}", revision.finalize()))
    }

    fn start_observation(&self) -> Result<Sha256> {
        let mut h = Sha256::new();
        h.update(self.repo.head()?.peel_to_commit()?.id().as_bytes());
        if let Some(p) = self.index.path() {
            let mut file = std::fs::File::open(p)?;
            let mut buffer = [0; 32 * 1024];
            loop {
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
    ) -> Result<String> {
        let mut h = self.start_observation()?;
        for path in paths {
            self.observe_path(&mut h, path.as_ref())?;
        }
        Ok(format!("{:x}", h.finalize()))
    }

    fn scan_attribute(&self, path: &str) -> Result<(Content, usize)> {
        match scan_worktree(&self.root, path, DIFF_BUFFER)? {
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
                let available = match read {
                    Content::Text(text) => {
                        self.insert(&attr_path, &text).map_err(|_| UNAVAILABLE)?;
                        true
                    }
                    Content::Missing => true,
                    _ => false,
                };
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
    selected_path: Option<&str>,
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
    let mut paths = BTreeSet::new();
    for delta in diff.deltas() {
        for file in [delta.old_file(), delta.new_file()] {
            if let Some(path) = file
                .path()
                .and_then(Path::to_str)
                .filter(|p| allowed_path(p) && selected_path.is_none_or(|path| *p == path))
            {
                paths.insert(path.to_owned());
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
/// Iterate non-overlapping matches with the whole line available to anchors and
/// word boundaries. A continuation starts at the first unreturned match.
pub fn grep_matches_from<'a>(
    regex: &'a regex::Regex,
    line: &'a str,
    mut offset: usize,
) -> impl Iterator<Item = regex::Match<'a>> {
    let mut skip_empty = false;
    std::iter::from_fn(move || {
        while offset <= line.len() {
            let found = regex.find_at(line, offset)?;
            if skip_empty && found.is_empty() && found.start() == offset {
                offset = advance_scalar(line, offset);
                skip_empty = false;
                continue;
            }
            skip_empty = !found.is_empty();
            offset = if found.is_empty() {
                advance_scalar(line, found.end())
            } else {
                found.end()
            };
            return Some(found);
        }
        None
    })
}

/// Truncate the display by Unicode scalars without changing match coordinates.
pub fn grep_excerpt(text: &str, limit: usize) -> (&str, bool) {
    match text.char_indices().nth(limit) {
        Some((end, _)) => (&text[..end], true),
        None => (text, false),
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

    fn summary(&self, changed: usize) -> Value {
        let complete = self.unavailable == 0;
        let known_lines = complete || self.counted > 0;
        json!({
            "scope":"allowed_paths",
            "files_changed":changed,
            "files_counted":self.counted,
            "files_with_unavailable_line_counts":self.unavailable,
            "known_text_additions":known_lines.then_some(self.additions),
            "known_text_deletions":known_lines.then_some(self.deletions),
            "line_totals_complete":complete,
        })
    }
}

#[derive(Clone, Default)]
pub struct Page {
    used: usize,
}

impl Page {
    pub fn push(&mut self, item: Value, items: &mut Vec<Value>) -> bool {
        let bytes = item.to_string().len() + 1;
        if self.used > 0 && self.used + bytes > PAGE_BYTES {
            return false;
        }
        self.used += bytes;
        items.push(item);
        true
    }
}

// Share the existing path, mode and object checks with the bounded readers.
fn scan_text<T>(
    reader: Option<&WorkspaceReader>,
    repo: &Repository,
    tree: &Tree<'_>,
    path: &str,
    scan: impl FnOnce(TextInput<'_>) -> Result<Scan<T>>,
) -> Result<Scan<T>> {
    ensure!(allowed_path(path), "Private or invalid path");
    if let Some(reader) = reader {
        if !reader.regular_path(path)? {
            return Ok(Scan::excluded("unsupported"));
        }
        let Some((file, _)) = utils::reference_file::open_regular(&reader.root, Path::new(path))?
        else {
            return Ok(Scan::excluded("missing"));
        };
        return scan(TextInput::File(BufReader::new(file)));
    }
    let Some(entry) = tree_entry(Some(tree), path)? else {
        return Ok(Scan::excluded("missing"));
    };
    if !matches!(entry.filemode(), 0o100644 | 0o100755) {
        return Ok(Scan::excluded("unsupported"));
    }
    let blob = repo.find_blob(entry.id())?;
    let mut result = scan(TextInput::Blob(blob.content()))?;
    // libgit2 materializes the whole blob, including one excluded as binary.
    result.bytes = blob.content().len();
    Ok(result)
}

/// The root is selected from registered records, never from tool arguments.
pub fn read(root: &Path, request: &Request) -> Result<Value> {
    read_scoped(root, request, None, || {})
}

pub fn read_workspace_target(
    root: &Path,
    request: &Request,
    branch: &str,
    target: &str,
) -> Result<Value> {
    read_scoped(root, request, Some((branch, target)), || {})
}

fn read_scoped(
    root: &Path,
    request: &Request,
    branches: Option<(&str, &str)>,
    after_stats_paths: impl FnOnce(),
) -> Result<Value> {
    let started = Instant::now();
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
                c.version == CURSOR_VERSION && c.query == query,
                validation("Foreign cursor or query mismatch")
            );
            Ok(c)
        })
        .transpose()?;
    let workspace = matches!(request.target, Target::Workspace { .. });
    let reader = if workspace {
        Some(WorkspaceReader::open(root)?)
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
    let head = match &request.target {
        Target::Commit { r#ref } => {
            resolve_pinned(repo, r#ref, prior.as_ref().map(|c| c.head.as_str()))?
        }
        Target::Workspace { .. } => repo.head()?.peel_to_commit()?.id(),
    };
    let pinned_base = prior.as_ref().and_then(|c| c.base.as_deref());
    let mut end = head;
    let mut selected_base = None;
    match &request.operation {
        Operation::Log { base, .. } => {
            selected_base = base
                .as_ref()
                .map(|base| resolve_pinned(repo, base, pinned_base))
                .transpose()?;
        }
        Operation::Diff {
            base,
            end: requested_end,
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
                !workspace || (requested_end.is_none() && parent.is_none()),
                "Workspace diff does not accept end/parent"
            );
            ensure!(
                base.is_none() || parent.is_none(),
                "Specify base or parent, not both"
            );
            if let Some(selector) = requested_end {
                end = resolve_pinned(repo, selector, prior.as_ref().map(|c| c.end.as_str()))?;
            }
            selected_base = if let Some((_, target)) = &fixed {
                ensure!(
                    base.is_none(),
                    "workspace_target uses the recorded target branch"
                );
                Some(repo.merge_base(head, Oid::from_str(target)?)?)
            } else if let Some(base) = base {
                Some(resolve_pinned(repo, base, pinned_base)?)
            } else if workspace {
                Some(head)
            } else {
                let commit = repo.find_commit(end)?;
                ensure!(
                    commit.parent_count() <= 1 || parent.is_some(),
                    "Merge commit requires explicit 1-based parent"
                );
                if commit.parent_count() == 0 {
                    ensure!(parent.is_none(), "Root commit has no parent");
                    None
                } else {
                    let parent = parent.unwrap_or(1);
                    ensure!(
                        parent > 0 && parent <= commit.parent_count(),
                        "Invalid parent"
                    );
                    Some(commit.parent_id(parent - 1)?)
                }
            };
        }
        _ => {}
    }
    let source_head = head.to_string();
    let selected_base_oid = selected_base.map(|oid| oid.to_string());
    let end_oid = end.to_string();
    ensure!(
        prior.as_ref().is_none_or(|c| c.head == source_head
            && c.base == selected_base_oid
            && c.end == end_oid),
        validation("Cursor comparison endpoints changed; restart from first page")
    );
    let base = if matches!(
        request.operation,
        Operation::Diff {
            comparison: Comparison::MergeBase,
            ..
        }
    ) {
        Some(repo.merge_base(
            selected_base.ok_or_else(|| anyhow::anyhow!("merge_base requires a base"))?,
            end,
        )?)
    } else {
        selected_base
    };
    let tree = repo.find_commit(end)?.tree()?;
    let old_tree = base.map(|b| repo.find_commit(b)?.tree()).transpose()?;
    let matcher = match &request.operation {
        Operation::List { filter } | Operation::Grep { filter, .. } => Some(filter.matcher()?),
        _ => None,
    };
    let single;
    let read_ranges = if let Operation::Read {
        path,
        start_line,
        end_line,
        ranges,
    } = &request.operation
    {
        if ranges.is_empty() {
            single = [ReadRange {
                path: path.clone(),
                start_line: *start_line,
                end_line: *end_line,
                expected_revision: None,
            }];
            Some(single.as_slice())
        } else {
            ensure!(
                path.is_empty() && *start_line == 0 && *end_line == 0,
                validation("Supply either a single read or an array of ranges")
            );
            Some(ranges.as_slice())
        }
    } else {
        None
    };
    // Observe before diffing so an intervening edit cannot validate a stale page.
    let mut all_paths = Vec::new();
    let observed = match (&reader, &matcher) {
        (Some(reader), matcher) => {
            let revision = reader.observe_workspace(|path| {
                if matcher
                    .as_ref()
                    .is_some_and(|matcher| matcher.matches(path))
                {
                    all_paths.push(path.to_owned());
                }
            })?;
            all_paths.sort_unstable();
            all_paths.dedup();
            revision
        }
        (None, matcher) => {
            if let Some(matcher) = matcher {
                all_paths = tree_paths(&tree, matcher)?;
            }
            source_head.clone()
        }
    };
    let stats_paths = stats_mode
        .map(|_| changed_paths(repo, old_tree.as_ref(), &tree, workspace, None))
        .transpose()?;
    after_stats_paths();
    let mut observed_attributes = BTreeSet::new();
    if let (true, Some(paths)) = (workspace, &stats_paths) {
        for path in paths {
            for attr in attribute_paths(path) {
                observed_attributes.insert(attr);
            }
        }
    }
    let attribute_revision = reader
        .as_ref()
        .filter(|_| !observed_attributes.is_empty())
        .map(|r| r.observed_revision(&observed_attributes))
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
        &source_head,
        &fixed,
        revision_observation,
    ))?);
    let base_commit = base.map(|oid| oid.to_string());
    let page_revision = hash(&serde_json::to_vec(&(
        &revision,
        &query,
        &source_head,
        &selected_base_oid,
        &base_commit,
        &end_oid,
    ))?);
    ensure!(
        request
            .expected_revision
            .as_ref()
            .is_none_or(|expected| *expected == revision)
            && prior.as_ref().is_none_or(|c| c.revision == page_revision),
        "Revision mismatch; restart from first page"
    );
    let mut cursor = prior.unwrap_or(Cursor {
        exclusions: 0,
        version: CURSOR_VERSION,
        query,
        head: source_head,
        base: selected_base_oid,
        end: end_oid,
        revision: page_revision.clone(),
        file: 0,
        item: 0,
        match_byte: None,
        content_revision: None,
        range_failed: false,
    });
    ensure!(
        cursor.exclusions <= cursor.file,
        validation("Cursor outside query position")
    );
    let mut items = Vec::new();
    let mut exclusions = Vec::new();
    let mut charged = 0;
    let mut scanned = 0;
    let mut matches_visited = 0;
    let mut stop = None;
    let mut stats = None;
    let mut page = Page::default();
    let scan = |path: &str, cap| {
        ensure!(allowed_path(path), "Private or invalid path");
        match &reader {
            Some(r) => r.scan(path, cap),
            None => scan_tree(repo, Some(&tree), path, cap),
        }
    };
    let scan_attribute = |path: &str| match &reader {
        Some(r) => r.scan_attribute(path),
        None => scan_tree(repo, Some(&tree), path, DIFF_BUFFER),
    };
    let scan_started = Instant::now();
    match &request.operation {
        Operation::Read { ranges, .. } => {
            let batch = !ranges.is_empty();
            let selected = read_ranges.expect("read ranges");
            ensure!(
                cursor.file < selected.len()
                    && (cursor.item > 0) == cursor.content_revision.is_some(),
                validation("Cursor outside ranges")
            );
            'ranges: while let Some(range) = selected.get(cursor.file) {
                if items.len() >= request.limit {
                    stop = Some("item_limit");
                    break;
                }
                let group = &selected[cursor.file..];
                let count = group
                    .iter()
                    .take(request.limit - items.len())
                    .take_while(|next| next.path == range.path)
                    .count();
                let group = &group[..count];
                let valid_range =
                    |range: &ReadRange| range.start_line > 0 && range.end_line >= range.start_line;
                let valid_path = allowed_path(&range.path);
                ensure!(
                    batch || (valid_path && valid_range(range)),
                    validation("Invalid path or line range")
                );
                let listed = valid_path
                    && group.iter().any(valid_range)
                    && if let Some(reader) = &reader {
                        reader.contains(&range.path)?
                    } else {
                        tree.get_path(Path::new(&range.path))
                            .is_ok_and(|entry| matches!(entry.filemode(), 0o100644 | 0o100755))
                    };
                let source = if listed {
                    scanned += 1;
                    match scan_text(reader.as_ref(), repo, &tree, &range.path, |input| {
                        ReadScan::scan(input, group, &cursor, PAGE_BYTES.saturating_sub(page.used))
                    }) {
                        Ok(scan) => scan.charge(&mut charged),
                        Err(error) if !batch && cursor.content_revision.is_none() => {
                            return Err(error);
                        }
                        Err(_) => Err("unsafe_or_unreadable"),
                    }
                } else {
                    if !batch {
                        return Err(validation("Path is not a listed safe file").into());
                    }
                    Err("unsafe_or_unlisted")
                };

                for (index, range) in group.iter().enumerate() {
                    let supplied_path = (range.path.len() <= 4096).then_some(&range.path);
                    let mut item = json!({"range_index":cursor.file + 1,"path":supplied_path,
                        "start_line":range.start_line,"end_line":range.end_line});
                    let next_line = if !valid_range(range) {
                        item["status"] = json!("unsafe_or_unlisted");
                        None
                    } else {
                        match &source {
                            Ok((info, scan)) => scan.item(
                                index,
                                info,
                                range,
                                &cursor,
                                &mut item,
                                PAGE_BYTES.saturating_sub(page.used),
                            )?,
                            Err(status) => {
                                ensure!(
                                    cursor.content_revision.is_none(),
                                    validation(
                                        "Content revision mismatch; restart from first page"
                                    )
                                );
                                item["status"] = json!(status);
                                None
                            }
                        }
                    };
                    if !batch && item["status"] == "range_out_of_bounds" {
                        return Err(validation("Range out of bounds").into());
                    }
                    let failed = item["status"] != "text" && item["status"] != "empty";
                    let next_revision =
                        next_line.map(|_| item["revision"].as_str().unwrap().to_owned());
                    if !page.push(item, &mut items) {
                        stop = Some("output_byte_limit");
                        break 'ranges;
                    }
                    cursor.range_failed |= batch && failed;
                    if let Some(next_line) = next_line {
                        cursor.item = next_line;
                        cursor.content_revision = next_revision;
                        stop = Some("output_byte_limit");
                        break 'ranges;
                    }
                    cursor.file += 1;
                    cursor.item = 0;
                    cursor.content_revision = None;
                }
            }
        }
        Operation::Grep {
            query,
            syntax,
            case_sensitive,
            context_lines,
            output,
            ..
        } => {
            let regex = grep_regex(query, syntax, *case_sensitive, *context_lines)?;
            ensure!(
                cursor.file < all_paths.len() || (cursor.file == 0 && all_paths.is_empty()),
                validation("Cursor outside paths")
            );
            while let Some(path) = all_paths.get(cursor.file) {
                scanned += 1;
                let source = match scan_text(reader.as_ref(), repo, &tree, path, |input| {
                    GrepScan::scan(
                        input,
                        &regex,
                        output,
                        *context_lines,
                        &cursor,
                        request.limit - items.len() + 1,
                    )
                }) {
                    Ok(scan) => scan.charge(&mut charged),
                    Err(_) => Err("unsafe_or_unreadable"),
                };
                match source {
                    Ok((info, grep)) if matches!(output, Output::Content) => {
                        let (visited, pending) = grep.emit(
                            &info,
                            path,
                            &mut cursor,
                            &mut page,
                            &mut items,
                            request.limit,
                        )?;
                        matches_visited += visited;
                        if pending.is_some() {
                            stop = pending;
                            break;
                        }
                    }
                    Ok((info, grep)) if grep.count > 0 => {
                        matches_visited += grep.count;
                        if items.len() >= request.limit {
                            stop = Some("item_limit");
                            break;
                        }
                        let mut row = json!({"path":path,"invalid_utf8":info.invalid_utf8});
                        if matches!(output, Output::Count) {
                            row["count"] = json!(grep.count);
                        }
                        if !page.push(row, &mut items) {
                            stop = Some("output_byte_limit");
                            break;
                        }
                    }
                    Ok(_) => {}
                    Err(status) => {
                        ensure!(
                            cursor.content_revision.is_none(),
                            validation("Content revision mismatch; restart from first page")
                        );
                        if !page.push(json!({"path":path,"status":status}), &mut exclusions) {
                            stop = Some("output_byte_limit");
                            break;
                        }
                        cursor.exclusions += 1;
                    }
                }
                cursor.file += 1;
                cursor.item = 0;
                cursor.match_byte = None;
                cursor.content_revision = None;
            }
        }
        Operation::Log {
            first_parent,
            since,
            until,
            author,
            committer,
            message,
            path,
            ..
        } => {
            let since = log_bound(since.as_deref())?;
            let until = log_bound(until.as_deref())?;
            if let (Some(start), Some(end)) = (since, until) {
                ensure!(start <= end, validation("since must not be after until"));
            }
            for query in [author, committer, message].into_iter().flatten() {
                ensure!(
                    (1..=1024).contains(&query.len()) && !query.contains(['\0', '\r', '\n']),
                    validation("Log search terms require 1–1024 UTF-8 bytes without NUL, CR or LF")
                );
            }
            ensure!(
                path.as_deref().is_none_or(allowed_path),
                validation("Private or invalid path")
            );
            let mut walk = repo.revwalk()?;
            walk.set_sorting(git2::Sort::TOPOLOGICAL | git2::Sort::TIME)?;
            if *first_parent {
                walk.simplify_first_parent()?;
            }
            walk.push(head)?;
            if let Some(base) = base {
                walk.hide(base)?;
            }
            for _ in 0..cursor.file {
                walk.next()
                    .ok_or_else(|| validation("Cursor outside history"))??;
            }
            for oid in walk {
                if items.len() >= request.limit {
                    stop = Some("item_limit");
                    break;
                }
                let oid = oid?;
                let c = repo.find_commit(oid)?;
                // Commit times can go backwards or forwards along the same parent chain.
                let time = (c.time().seconds(), 0, "");
                if since.is_some_and(|start| time < start)
                    || until.is_some_and(|end| time >= end)
                    || author
                        .as_deref()
                        .is_some_and(|q| !signature_matches(&c.author(), q))
                    || committer
                        .as_deref()
                        .is_some_and(|q| !signature_matches(&c.committer(), q))
                    || message
                        .as_deref()
                        .is_some_and(|q| !c.message().is_some_and(|s| s.contains(q)))
                    || !log_path_matches(&c, path.as_deref())?
                {
                    // The cursor counts consumed revwalk entries, including non-matches.
                    cursor.file += 1;
                    continue;
                }
                // With skewed commit times libgit2's hide walk can miss a distant
                // ancestor. Once the first-parent chain intersects base's history,
                // every remaining commit is also excluded.
                if *first_parent
                    && let Some(base) = base
                    && (oid == base || repo.graph_descendant_of(base, oid)?)
                {
                    break;
                }
                let summary = c.summary().map(|s| grep_excerpt(s, 2000));
                let item = json!({
                    "sha": oid.to_string(),
                    "parents": c.parent_ids().take(64).map(|p| p.to_string()).collect::<Vec<_>>(),
                    "parent_count": c.parent_count(),
                    "parents_truncated": c.parent_count() > 64,
                    "time": time.0,
                    "author": log_signature(&c.author()),
                    "committer": log_signature(&c.committer()),
                    "summary": summary.map(|(s, _)| s),
                    "summary_truncated": summary.is_some_and(|(_, cut)| cut),
                });
                if !page.push(item, &mut items) {
                    stop = Some("output_byte_limit");
                    break;
                }
                cursor.file += 1;
            }
        }
        op @ (Operation::List { .. } | Operation::Diff { .. }) => {
            let diff_paths;
            let paths = if let Operation::Diff { path, .. } = op {
                let path = path.as_deref();
                ensure!(path.is_none_or(allowed_path), "Private or invalid path");
                diff_paths = match stats_paths {
                    Some(paths) => paths,
                    None => changed_paths(repo, old_tree.as_ref(), &tree, workspace, path)?,
                };
                &diff_paths
            } else {
                &all_paths
            };
            ensure!(
                cursor.file < paths.len()
                    || (cursor.file == 0 && cursor.item == 0 && paths.is_empty()),
                validation("Cursor outside paths")
            );
            let mut totals = DiffTotals::default();
            let mut attributes = stats_mode.map(|_| DiffAttributes::new()).transpose()?;
            while cursor.file < paths.len() {
                if stats_mode != Some(DiffStatsMode::Summary) && items.len() >= request.limit {
                    stop = Some("item_limit");
                    break;
                }
                let p = paths[cursor.file].as_str();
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
                    cursor.file += 1;
                    continue;
                }
                if matches!(op, Operation::List { .. })
                    || matches!(op, Operation::Diff { path: None, .. })
                {
                    if !page.push(json!({"path":p}), &mut items) {
                        stop = Some("output_byte_limit");
                        break;
                    }
                    cursor.file += 1;
                    scanned += 1;
                    continue;
                }
                let source = scan(p, DIFF_BUFFER);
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
                        cursor.exclusions += 1;
                        cursor.file += 1;
                        cursor.item = 0;
                        continue;
                    }
                };
                let (old, bytes) = scan_tree(repo, old_tree.as_ref(), p, DIFF_BUFFER)?;
                charged += bytes;
                let patch = body(&old)
                    .zip(body(&c))
                    .map(|(a, b)| utils::diff::create_unified_diff(p, a, b));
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
                    let start = cursor.item;
                    let rest = patch
                        .get(start..)
                        .ok_or_else(|| validation("Cursor outside diff"))?;
                    item["offset"] = json!(patch[..start].chars().count());
                    let prefix = &rest[..rest.floor_char_boundary(PAGE_BYTES)];
                    next = start + prefix.len();
                    item["patch"] = json!(prefix);
                }
                if !page.push(item, &mut items) {
                    stop = Some("output_byte_limit");
                    break;
                }
                if patch.is_some_and(|patch| next < patch.len()) {
                    cursor.item = next;
                    stop = Some("output_byte_limit");
                    break;
                }
                cursor.file += 1;
                cursor.item = 0;
            }
            stats = match stats_mode {
                Some(DiffStatsMode::Summary) => Some(totals.summary(paths.len())),
                Some(DiffStatsMode::Files) => {
                    Some(json!({"scope":"allowed_paths","files_changed":paths.len()}))
                }
                None => None,
            };
        }
    }
    let scan_elapsed_ms = scan_started.elapsed().as_millis();
    if let Some(r) = &reader {
        let after = WorkspaceReader::open(root)?;
        ensure!(
            after.observe_workspace(|_| {})? == observed
                && attribute_revision
                    .as_ref()
                    .map(|_| after.observed_revision(&observed_attributes))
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
    let next = stop.map(|_| cursor.encode()).transpose()?;
    if stop.is_none() && cursor.range_failed {
        stop = Some("range_failure");
    }
    let max_source = match request.operation {
        Operation::Diff { .. } => Some(DIFF_BUFFER),
        _ => None,
    };
    let operation = match &request.operation {
        Operation::Read { .. } => json!({"kind":"read"}),
        Operation::Log { base, .. } => json!({"kind":"log","base":base}),
        operation => json!(operation),
    };
    let live_end = workspace && !matches!(request.operation, Operation::Log { .. });
    let mut result = json!({
        "items": items, "exclusions": exclusions, "complete": stop.is_none(),
        "search_complete": stop.is_none() && cursor.exclusions == 0,
        "exclusions_total": cursor.exclusions, "stop_reason": stop, "next_cursor": next,
        "revision": revision, "page_revision": page_revision, "source_head": cursor.head,
        "end_commit": if live_end { None } else { Some(&cursor.end) },
        "end_kind": if live_end { "workspace_observation" } else { "commit" },
        "base_commit": base_commit, "target": request.target, "operation": operation,
        "snapshot": if workspace { "live_metadata_observation_not_atomic" } else { "immutable_commit" },
        "private_paths_excluded": true,
        "budgets": {"item_limit": request.limit, "output_bytes": OUTPUT, "maximum_source_bytes": max_source},
        "matches_visited": matches_visited, "scan_bytes_charged": charged,
        "attempted_files": scanned, "item_bytes": page.used,
        "scan_elapsed_ms": scan_elapsed_ms, "elapsed_ms": started.elapsed().as_millis(),
    });
    if let Some((_, target)) = &fixed {
        result["target_commit"] = json!(target);
        result["target_branch"] = json!(branches.map(|(_, target)| target));
    }
    if let Some(stats) = stats {
        result["stats"] = json!(stats);
    }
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
        let files: Vec<_> = files
            .iter()
            .map(|(path, text)| (*path, text.as_bytes()))
            .collect();
        commit_bytes(repo, reference, parents, &files)
    }

    fn commit_bytes(
        repo: &Repository,
        reference: &str,
        parents: &[Oid],
        files: &[(&str, &[u8])],
    ) -> Oid {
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
                id: repo.blob(t).unwrap(),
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
                "files_counted":4,"files_with_unavailable_line_counts":2,
                "known_text_additions":added,"known_text_deletions":deleted,"line_totals_complete":false,
            })
        );
        assert!(!summary.to_string().contains(".env"));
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
    fn diff_stats_counts_files_across_more_than_eight_mib_of_attributes() {
        let f = Fixture::new();
        let base = commit(&f.repo, "refs/heads/main", &[f.root], &[]);
        let comments = "# attribute fixture\n".repeat(24_000);
        let mut files = Vec::new();
        for directory in 0..18 {
            files.push((
                format!("{directory}/.gitattributes"),
                format!("# directory {directory}\n*.txt diff\n{comments}"),
            ));
            files.push((format!("{directory}/added.txt"), "new line\n".into()));
        }
        let files: Vec<_> = files
            .iter()
            .map(|(path, text)| (path.as_str(), text.as_str()))
            .collect();
        commit(&f.repo, "refs/heads/main", &[base], &files);
        let request = f.request(diff_stats(
            Comparison::Direct,
            Some(base.to_string()),
            DiffStatsMode::Summary,
        ));
        let value = f.read(&request);
        assert_eq!(value["stats"]["files_counted"], 18);
        assert_eq!(value["stats"]["known_text_additions"], 18);
        assert_eq!(value["stats"]["line_totals_complete"], true);
    }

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
        let error = read_scoped(f.temp.path(), &request, None, || {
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
    fn branch_movement_keeps_pinned_pages_and_checks_cursor_endpoints() {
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
        bad.target = Target::Commit {
            r#ref: f.root.to_string(),
        };
        bad.cursor = None;
        let fixed = f.read(&bad);
        let mut cursor: Value =
            serde_json::from_str(fixed["next_cursor"].as_str().unwrap()).unwrap();
        cursor["head"] = json!(resolve(&f.repo, "main").unwrap().to_string());
        bad.cursor = Some(cursor.to_string());
        assert!(
            read(f.temp.path(), &bad)
                .unwrap_err()
                .to_string()
                .contains("requested OID")
        );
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
    fn grep_excludes_large_binary_and_stops_reading_fd_at_nul() {
        let f = Fixture::new();
        let early = "\0".repeat(5 * 1024 * 1024);
        let late = format!(
            "needle\n{}\0{}",
            "x".repeat(5 * 1024 * 1024),
            "unread".repeat(2000)
        );
        let files = [
            ("many/early.bin", early.as_str()),
            ("many/late.bin", late.as_str()),
            ("many/zz.txt", "needle"),
        ];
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
            let bytes = if matches!(target, Target::Workspace { .. }) {
                1 + late.find('\0').unwrap() + 1
            } else {
                early.len() + late.len()
            };
            request.target = target;
            for output in [Output::Content, Output::Files, Output::Count] {
                let Operation::Grep { output: active, .. } = &mut request.operation else {
                    unreachable!()
                };
                *active = output;
                let value = f.read(&request);
                assert_eq!(value["items"].as_array().unwrap().len(), 1);
                assert_eq!(value["items"][0]["path"], "many/zz.txt");
                assert_eq!(value["scan_bytes_charged"], bytes + "needle".len());
                assert_eq!(value["complete"], true);
                assert_eq!(value["search_complete"], false);
                assert_eq!(value["exclusions_total"], 2);
                assert_eq!(
                    value["exclusions"][1],
                    json!({"path":"many/late.bin","status":"binary"})
                );
            }
            let read_request = Request {
                operation: Operation::Read {
                    path: "many/late.bin".into(),
                    start_line: 1,
                    end_line: 1,
                    ranges: vec![],
                },
                ..request.clone()
            };
            assert_eq!(f.read(&read_request)["items"][0]["status"], "binary");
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
    fn exclusions_page_without_dropping_paths() {
        let f = Fixture::new();
        let leaf = "b".repeat(215);
        let names: Vec<_> = (0..320).map(|i| format!("binary/{i:03}-{leaf}")).collect();
        let files: Vec<_> = names.iter().map(|name| (name.as_str(), "\0")).collect();
        commit(&f.repo, "refs/heads/main", &[f.root], &files);
        let mut request = f.request(grep("absent", Syntax::Literal, Output::Count));
        let mut exclusions = Vec::new();
        for page_number in 0..4 {
            let page = f.read(&request);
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
    fn list_and_read_share_workspace_revision_even_for_filtered_paths() {
        let f = Fixture::new();
        commit(
            &f.repo,
            "refs/heads/main",
            &[f.root],
            &[("src[a]/wanted.txt", "match"), ("outside.txt", "other")],
        );
        f.repo
            .checkout_head(Some(git2::build::CheckoutBuilder::new().force()))
            .unwrap();
        fs::write(f.temp.path().join("src[a]/wanted-new.txt"), "match").unwrap();
        let mut request = f.request(Operation::List {
            filter: Filter {
                directory_prefix: Some("src[a]".into()),
                glob: Some("**/wanted*.txt".into()),
                ..Default::default()
            },
        });
        request.limit = 20;
        assert_eq!(
            f.read(&request)["items"],
            json!([{"path":"src[a]/wanted.txt"}])
        );
        request.target = Target::Workspace {
            workspace_id: Uuid::from_u128(3),
        };
        let first = f.read(&request);
        assert_eq!(
            first["items"],
            json!([{"path":"src[a]/wanted-new.txt"},{"path":"src[a]/wanted.txt"}])
        );
        let mut read_request = request.clone();
        read_request.operation = Operation::Read {
            path: "src[a]/wanted.txt".into(),
            start_line: 1,
            end_line: 1,
            ranges: vec![],
        };
        read_request.expected_revision = Some(first["revision"].as_str().unwrap().to_owned());
        let result = f.read(&read_request);
        assert_eq!(result["revision"], first["revision"]);
        assert_eq!(result["items"][0]["lines"], json!(["match"]));
        fs::write(
            f.temp.path().join("outside.txt"),
            "changed outside the filter",
        )
        .unwrap();
        assert_ne!(f.read(&request)["revision"], first["revision"]);
        assert!(
            read(f.temp.path(), &read_request)
                .unwrap_err()
                .to_string()
                .contains("Revision mismatch")
        );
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
    fn count_finishes_past_the_old_match_limit() {
        let f = Fixture::new();
        let text = "x".repeat(150_000);
        commit(&f.repo, "refs/heads/main", &[f.root], &[("text", &text)]);
        let request = f.request(grep("x", Syntax::Literal, Output::Count));
        let full = f.read(&request);
        assert_eq!(full["complete"], true);
        assert_eq!(full["items"][0]["count"], text.len());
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
            let mut r = f.request(log(json!({})));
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
    fn log(mut fields: Value) -> Operation {
        fields["kind"] = json!("log");
        serde_json::from_value(fields).unwrap()
    }

    fn history(f: &Fixture, fields: Value) -> Vec<String> {
        pages(f, &mut f.request(log(fields)))
            .into_iter()
            .map(|item| item["sha"].as_str().unwrap().to_owned())
            .collect()
    }

    fn timed_commit(f: &Fixture, parents: &[Oid], seconds: i64) -> Oid {
        // libgit2 1.9.2 writes signature times as unsigned, so encode pre-epoch dates directly.
        let tree = f.repo.find_commit(f.root).unwrap().tree_id();
        let mut raw = format!("tree {tree}\n");
        for parent in parents {
            raw.push_str(&format!("parent {parent}\n"));
        }
        let signature = format!("Fixture <f@example.org> {seconds} +0000");
        raw.push_str(&format!(
            "author {signature}\ncommitter {signature}\n\nfixture"
        ));
        f.repo
            .odb()
            .unwrap()
            .write(git2::ObjectType::Commit, raw.as_bytes())
            .unwrap()
    }

    #[test]
    fn log_first_parent_excludes_distant_base_ancestors_despite_clock_skew() {
        let f = Fixture::new();
        let common = timed_commit(&f, &[], 1000);
        let side = timed_commit(&f, &[common], 900);
        let mut branch = common;
        for i in 1..=8 {
            branch = timed_commit(&f, &[branch], 940 + i);
        }
        let head = timed_commit(&f, &[common, side], 1100);
        f.repo
            .reference("refs/heads/main", head, true, "head")
            .unwrap();
        assert_eq!(
            history(&f, json!({"first_parent":true,"base":branch.to_string()})),
            [head.to_string()]
        );

        let middle = timed_commit(&f, &[common], 1050);
        let head = timed_commit(&f, &[middle, side], 1100);
        f.repo
            .reference("refs/heads/main", head, true, "head")
            .unwrap();
        for i in 9..=10 {
            branch = timed_commit(&f, &[branch], 940 + i);
        }
        let other = timed_commit(&f, &[], 920);
        let base = timed_commit(&f, &[other, branch], 1120);
        assert!(f.repo.graph_descendant_of(base, common).unwrap());
        assert!(history(&f, json!({"first_parent":true,"base":"main"})).is_empty());
        for tip in [base, branch] {
            let fields = json!({"first_parent":true,"base":tip.to_string()});
            assert_eq!(
                history(&f, fields.clone()),
                [head.to_string(), middle.to_string()]
            );
            let mut bounded = fields;
            bounded["until"] = json!("1970-01-01T00:17:00Z");
            let result = f.read(&f.request(log(bounded)));
            assert_eq!(result["items"], json!([]));
            assert_eq!(result["complete"], true);
            assert!(result["next_cursor"].is_null());
        }

        f.repo
            .reference("refs/heads/base", base, false, "base")
            .unwrap();
        let mut request = f.request(log(json!({"first_parent":true,"base":"base"})));
        let first = f.read(&request);
        assert_eq!(first["items"][0]["sha"], head.to_string());
        request.cursor = Some(first["next_cursor"].as_str().unwrap().to_owned());
        f.repo
            .reference("refs/heads/main", other, true, "move")
            .unwrap();
        f.repo
            .reference("refs/heads/base", head, true, "move")
            .unwrap();
        let rest = pages(&f, &mut request);
        assert_eq!(rest.len(), 1);
        assert_eq!(rest[0]["sha"], middle.to_string());
    }

    #[test]
    fn log_preserves_fractional_digits_beyond_nanoseconds() {
        let f = Fixture::new();
        for (seconds, exact, later) in [
            (
                100,
                "1970-01-01T00:01:40Z",
                "1970-01-01T00:01:40.0000000001Z",
            ),
            (
                -1,
                "1969-12-31T23:59:59Z",
                "1970-01-01T08:59:59.00000000001+09:00",
            ),
        ] {
            let head = timed_commit(&f, &[], seconds);
            assert_eq!(f.repo.find_commit(head).unwrap().time().seconds(), seconds);
            f.repo
                .reference("refs/heads/main", head, true, "head")
                .unwrap();
            assert!(history(&f, json!({"since":later})).is_empty());
            assert_eq!(history(&f, json!({"until":later})), [head.to_string()]);
            assert_eq!(
                history(&f, json!({"since":exact,"until":later})),
                [head.to_string()]
            );
            let reversed = f.request(log(json!({"since":later,"until":exact})));
            let error = read(f.temp.path(), &reversed).unwrap_err();
            assert_eq!(
                error.downcast_ref::<Diagnostic>().unwrap().category,
                Category::Validation
            );
        }
        let a = "1970-01-01T00:01:40.123456789012Z";
        let same = "1970-01-01T09:01:40.123456789012000+09:00";
        let b = "1969-12-31T19:01:40.12345678902-05:00";
        assert_eq!(log_bound(Some(a)).unwrap(), log_bound(Some(same)).unwrap());
        assert!(history(&f, json!({"since":same,"until":a})).is_empty());
        assert!(history(&f, json!({"since":a,"until":b})).is_empty());
        let reversed = f.request(log(json!({"since":b,"until":a})));
        assert!(read(f.temp.path(), &reversed).is_err());
    }

    #[test]
    fn log_daily_boundaries_follow_first_parents_despite_clock_skew() {
        let f = Fixture::new();
        let make = |branch: &str, parents: &[Oid], seconds, content: &str| {
            let mut tree = f.repo.treebuilder(None).unwrap();
            tree.insert("daily", f.repo.blob(content.as_bytes()).unwrap(), 0o100644)
                .unwrap();
            tree.insert(".env", f.repo.blob(content.as_bytes()).unwrap(), 0o100644)
                .unwrap();
            let tree = f.repo.find_tree(tree.write().unwrap()).unwrap();
            let parents: Vec<_> = parents
                .iter()
                .map(|id| f.repo.find_commit(*id).unwrap())
                .collect();
            let author =
                git2::Signature::new("Writer", "writer@example.org", &git2::Time::new(1, 0))
                    .unwrap();
            let committer = git2::Signature::new(
                "Integrator",
                "merge@example.org",
                &git2::Time::new(seconds, 0),
            )
            .unwrap();
            f.repo
                .commit(
                    Some(branch),
                    &author,
                    &committer,
                    "daily\n\nbody only",
                    &tree,
                    &parents.iter().collect::<Vec<_>>(),
                )
                .unwrap()
        };
        let main = "refs/heads/main";
        let before = make(main, &[f.root], 86_399, "before\n");
        let start = make(main, &[before], 86_400, "start\n");
        let skew = make(main, &[start], 80_000, "skew\n");
        let side = make("refs/heads/side", &[before], 90_000, "side\n");
        let merge = make(main, &[skew, side], 100_000, "side\n");
        let end = make(main, &[merge], 172_800, "end\n");
        let since = "1970-01-02T00:00:00Z";
        let until = "1970-01-03T00:00:00Z";
        let filters = json!({"first_parent":true,"since":since,"until":until,
            "author":"Wri","committer":"merge@","message":"body only","path":"daily"});
        assert_eq!(
            history(&f, filters.clone()),
            [merge.to_string(), start.to_string()]
        );
        let mut other = filters.clone();
        other["since"] = json!("1970-01-02T09:00:00+09:00");
        assert_eq!(history(&f, other.clone()), history(&f, filters.clone()));
        other["first_parent"] = json!(false);
        let full = history(&f, other.clone());
        assert!(full.contains(&side.to_string()));
        other.as_object_mut().unwrap().remove("first_parent");
        assert_eq!(history(&f, other), full);
        assert_eq!(
            history(&f, json!({"first_parent":true,"since":until})),
            [end.to_string()]
        );
        assert!(history(&f, json!({"since":since,"until":since})).is_empty());
        assert!(history(&f, json!({"until":"1970-01-01T00:00:00Z"})).is_empty());
        assert_eq!(
            history(
                &f,
                json!({"since":"1970-01-02T00:00:00.001Z","until":until,"first_parent":true})
            ),
            [merge.to_string()]
        );
        assert_eq!(
            history(
                &f,
                json!({"since":since,"until":"1970-01-02T00:00:00.001Z"})
            ),
            [start.to_string()]
        );
        for (field, value) in [
            ("author", "writerX"),
            ("committer", "Writer"),
            ("message", "Body"),
            ("path", "dail"),
        ] {
            let mut changed = filters.clone();
            changed[field] = json!(value);
            assert!(history(&f, changed).is_empty());
        }
        // The skewed commit is the first match in parent order for the lower boundary.
        let boundary = |until| {
            let mut r = f.request(log(json!({"first_parent":true,"until":until})));
            r.target = Target::Commit {
                r#ref: end.to_string(),
            };
            f.read(&r)["items"][0]["sha"].as_str().unwrap().to_owned()
        };
        let a = boundary(since);
        let b = boundary(until);
        assert_eq!(a, skew.to_string());
        assert_eq!(b, merge.to_string());
        let mut stats = f.request(diff_stats(
            Comparison::Direct,
            Some(a),
            DiffStatsMode::Summary,
        ));
        stats.target = Target::Commit { r#ref: b };
        let result = f.read(&stats);
        assert_eq!(result["stats"]["scope"], "allowed_paths");
        assert_eq!(result["stats"]["files_changed"], 1);
        assert_eq!(result["stats"]["known_text_additions"], 1);
        assert_eq!(result["stats"]["known_text_deletions"], 1);
        let hidden = make("refs/heads/hidden", &[side, start], 110_000, "hidden");
        assert_eq!(
            history(&f, json!({"first_parent":true,"base":hidden.to_string()})),
            [end.to_string(), merge.to_string(), skew.to_string()]
        );
        let unchanged = make(main, &[end, hidden], 180_000, "end\n");
        assert!(!history(&f, json!({"path":"daily"})).contains(&unchanged.to_string()));
    }

    #[test]
    fn log_validates_bounds_literal_terms_and_private_paths() {
        let f = Fixture::new();
        let invalid = |fields| {
            let error = read(f.temp.path(), &f.request(log(fields))).unwrap_err();
            assert_eq!(
                error.downcast_ref::<Diagnostic>().unwrap().category,
                Category::Validation
            );
        };
        for fields in [
            json!({"since":"1970-01-02T00:00:00"}),
            json!({"until":"not a date"}),
            json!({"since":"1970-01-02T00:00:00.1Z","until":"1970-01-02T00:00:00Z"}),
            json!({"path":".env"}),
            json!({"path":"secrets/key"}),
            json!({"path":"../outside"}),
        ] {
            invalid(fields);
        }
        for key in ["author", "committer", "message"] {
            for bad in ["", "a\n", "a\r", "a\0", &"é".repeat(513)] {
                invalid(json!({(key):bad}));
            }
            assert!(history(&f, json!({(key):"é".repeat(512)})).is_empty());
        }
    }

    #[test]
    fn log_matches_original_signatures_and_full_utf8_message_only() {
        let f = Fixture::new();
        let tree = f.repo.find_commit(f.root).unwrap().tree_id();
        let name = "名".repeat(256);
        let subject = "X".repeat(2000);
        let raw = format!(
            "tree {tree}\nauthor {name}Suffix <a@example.org> 100 +0000\ncommitter Other <c@example.org> 200 +0000\n\n{subject}Beyond\n\nBody [literal]"
        );
        let check = |bytes: &[u8], fields| {
            let id = f
                .repo
                .odb()
                .unwrap()
                .write(git2::ObjectType::Commit, bytes)
                .unwrap();
            let mut r = f.request(log(fields));
            r.target = Target::Commit {
                r#ref: id.to_string(),
            };
            f.read(&r)
        };
        let result = check(
            raw.as_bytes(),
            json!({"author":"Suffix","committer":"Other","message":"[literal]"}),
        );
        let item = &result["items"][0];
        assert_eq!(result["operation"], json!({"kind":"log","base":null}));
        assert_eq!(
            item["author"],
            json!({"name":name,"email":"a@example.org","truncated":true})
        );
        assert_eq!(
            item["committer"],
            json!({"name":"Other","email":"c@example.org","truncated":false})
        );
        assert_eq!(item["summary"], subject);
        assert_eq!(item["summary_truncated"], true);
        assert!(!result.to_string().contains("Body"));
        assert_eq!(
            check(
                raw.as_bytes(),
                json!({"message":"Beyond","author":"a@","committer":"c@"})
            )["items"][0],
            *item
        );
        for fields in [
            json!({"author":"suffix"}),
            json!({"committer":"other"}),
            json!({"message":"body"}),
            json!({"message":".*"}),
        ] {
            assert_eq!(check(raw.as_bytes(), fields)["items"], json!([]));
        }
        let mut bad = raw.into_bytes();
        for token in ["Suffix", "c@example", "Body"] {
            let i = bad
                .windows(token.len())
                .position(|s| s == token.as_bytes())
                .unwrap();
            bad[i] = 0xff;
        }
        let invalid = check(&bad, json!({}));
        assert!(invalid["items"][0]["author"]["name"].is_null());
        assert!(invalid["items"][0]["committer"]["email"].is_null());
        for fields in [
            json!({"author":"名"}),
            json!({"committer":"@example"}),
            json!({"message":"Beyond"}),
        ] {
            assert_eq!(check(&bad, fields)["items"], json!([]));
        }
    }

    #[test]
    fn log_path_compares_regular_files_only_and_never_follows_renames() {
        let f = Fixture::new();
        let main = "refs/heads/main";
        let private = commit(&f.repo, main, &[f.root], &[(".env", "a")]);
        let add = commit(&f.repo, main, &[private], &[("old", "a")]);
        let rename = commit(&f.repo, main, &[add], &[("new", "a")]);
        let edit = commit(&f.repo, main, &[rename], &[("new", "b")]);
        let sig = git2::Signature::now("Fixture", "f@example.org").unwrap();
        let change_mode = |parent, mode| {
            let mut tree = f.repo.treebuilder(None).unwrap();
            tree.insert("new", f.repo.blob(b"b").unwrap(), mode)
                .unwrap();
            tree.insert("module", f.root, 0o160000).unwrap();
            f.repo
                .commit(
                    Some(main),
                    &sig,
                    &sig,
                    "mode",
                    &f.repo.find_tree(tree.write().unwrap()).unwrap(),
                    &[&f.repo.find_commit(parent).unwrap()],
                )
                .unwrap()
        };
        let executable = change_mode(edit, 0o100755);
        let link = change_mode(executable, 0o120000);
        commit(&f.repo, main, &[link], &[]);
        assert_eq!(
            history(&f, json!({"path":"old"})),
            [rename.to_string(), add.to_string()]
        );
        assert_eq!(
            history(&f, json!({"path":"new"})),
            [
                link.to_string(),
                executable.to_string(),
                edit.to_string(),
                rename.to_string()
            ]
        );
        assert_eq!(
            history(&f, json!({"path":"src/入口.tsx"})),
            [private.to_string(), f.root.to_string()]
        );
        for path in ["module", "src", "n*", "absent"] {
            assert!(history(&f, json!({"path":path})).is_empty());
        }
        let mut r = f.request(log(json!({"path":"old"})));
        r.limit = 50;
        let result = f.read(&r).to_string();
        assert!(!result.contains(".env"));
        assert!(!result.contains("\"new\""));
        assert!(!result.contains("\"old\""));
    }

    #[test]
    fn log_filtered_pages_pin_refs_and_distinguish_empty_tail_from_partial_results() {
        let f = Fixture::new();
        let main = "refs/heads/main";
        let mut tip = f.root;
        let mut expected = Vec::new();
        let tree = f.repo.find_commit(f.root).unwrap().tree().unwrap();
        let large = "文".repeat(2000);
        for i in 0..27 {
            let matches = i % 2 == 1;
            let time = git2::Time::new(if matches { 100 } else { 1 }, 0);
            let sig = git2::Signature::new("author", "a@example.org", &time).unwrap();
            tip = f
                .repo
                .commit(
                    Some(main),
                    &sig,
                    &sig,
                    &large,
                    &tree,
                    &[&f.repo.find_commit(tip).unwrap()],
                )
                .unwrap();
            if matches {
                expected.push(tip.to_string());
            }
        }
        expected.reverse();
        f.repo
            .reference("refs/heads/base", f.root, false, "base")
            .unwrap();
        let fields = json!({"since":"1970-01-01T00:01:40Z","base":"base"});
        let mut r = f.request(log(fields.clone()));
        r.limit = 50;
        let first = f.read(&r);
        assert_eq!(first["stop_reason"], "output_byte_limit");
        assert_eq!(first["complete"], false);
        assert_eq!(first["search_complete"], false);
        assert!(first["item_bytes"].as_u64().unwrap() <= PAGE_BYTES as u64);
        let cursor = first["next_cursor"].as_str().unwrap();
        let consumed: Cursor = serde_json::from_str(cursor).unwrap();
        assert_eq!(
            consumed.file,
            first["items"].as_array().unwrap().len() * 2 + 1
        );
        r.cursor = Some(cursor.into());
        r.expected_revision = Some(first["revision"].as_str().unwrap().into());
        commit(&f.repo, main, &[tip], &[]);
        f.repo
            .reference("refs/heads/base", tip, true, "move")
            .unwrap();
        let mut all = first["items"].as_array().unwrap().clone();
        all.extend(pages(&f, &mut r));
        assert_eq!(
            all.iter()
                .map(|item| item["sha"].as_str().unwrap())
                .collect::<Vec<_>>(),
            expected
        );
        for (key, value) in [
            ("first_parent", json!(true)),
            ("since", json!("1970-01-01T00:00:01Z")),
            ("until", json!("2025-01-01T00:00:00Z")),
            ("author", json!("a")),
            ("committer", json!("a")),
            ("message", json!("文")),
            ("path", json!("file")),
        ] {
            let mut changed = fields.clone();
            changed[key] = value;
            r.operation = log(changed);
            assert!(read(f.temp.path(), &r).is_err(), "{key}");
        }
        let mut r = f.request(log(json!({"message":"fixture","base":f.root.to_string()})));
        let one = f.read(&r);
        assert_eq!(one["stop_reason"], "item_limit");
        r.cursor = Some(one["next_cursor"].as_str().unwrap().into());
        let tail = f.read(&r);
        assert_eq!(tail["items"], json!([]));
        assert_eq!(tail["complete"], true);
        assert_eq!(tail["search_complete"], true);
        assert!(tail["next_cursor"].is_null());
        assert!(tail["stop_reason"].is_null());
    }

    #[test]
    fn log_workspace_uses_committed_paths_and_checks_live_revision() {
        let f = Fixture::new();
        let tip = commit(
            &f.repo,
            "refs/heads/main",
            &[f.root],
            &[("added", "content")],
        );
        let mut r = f.request(log(json!({"path":"added"})));
        r.target = Target::Workspace {
            workspace_id: Uuid::from_u128(3),
        };
        assert!(!f.temp.path().join("added").exists());
        let first = f.read(&r);
        assert_eq!(first["items"][0]["sha"], tip.to_string());
        assert_eq!(first["end_commit"], tip.to_string());
        r.cursor = Some(first["next_cursor"].as_str().unwrap().into());
        fs::write(f.temp.path().join("added"), "uncommitted").unwrap();
        assert!(
            read(f.temp.path(), &r)
                .unwrap_err()
                .to_string()
                .contains("Revision mismatch")
        );
    }

    #[test]
    fn log_fixed_head_and_base_with_equal_timestamps() {
        let f = Fixture::new();
        let a = commit(&f.repo, "refs/heads/main", &[f.root], &[("a", "a")]);
        let b = commit(&f.repo, "refs/heads/main", &[a], &[("b", "b")]);
        let mut r = f.request(log(json!({})));
        let first = f.read(&r);
        assert_eq!(first["items"][0]["sha"], b.to_string());
        r.cursor = Some(first["next_cursor"].as_str().unwrap().into());
        commit(&f.repo, "refs/heads/main", &[b], &[("c", "c")]);
        let rest = pages(&f, &mut r);
        assert_eq!(rest.len(), 2);
        assert_eq!(rest[0]["sha"], a.to_string());
        assert_eq!(rest[1]["sha"], f.root.to_string());
        let mut r = f.request(log(json!({"base":a.to_string()})));
        r.target = Target::Commit {
            r#ref: b.to_string(),
        };
        let all = pages(&f, &mut r);
        assert_eq!(all.len(), 1);
    }
    #[test]
    fn private_binary_huge_symlink_gitlink_and_invalid_ranges() {
        let f = Fixture::new();
        let huge = "x".repeat(5 * 1024 * 1024);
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
        for (path, status) in [("binary", "binary"), ("large", "text")] {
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
                "total_lines":1,"revision":hash(b"ok\n"),"invalid_utf8":false,"status":"text","lines":["ok"]})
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
    fn read_truncates_long_lines_and_continues_at_the_next_line() {
        let f = Fixture::new();
        let long = "é🐱\t\u{1f}".repeat(20_000);
        let text = format!("{}{long}\nlast\n", "short\n".repeat(220));
        commit(&f.repo, "refs/heads/main", &[f.root], &[("mixed", &text)]);
        let mut request = f.request(Operation::Read {
            path: "mixed".into(),
            start_line: 1,
            end_line: 220,
            ranges: vec![],
        });
        let first = f.read(&request);
        assert_eq!(first["complete"], true);
        assert_eq!(first["items"][0]["lines"].as_array().unwrap().len(), 220);
        request.operation = Operation::Read {
            path: "mixed".into(),
            start_line: 219,
            end_line: 999,
            ranges: vec![],
        };
        let rows = limited_read_pages(&f, &mut request, true);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0]["lines"], json!(["short", "short"]));
        let truncated = &rows[1];
        assert_eq!(truncated["actual_start_line"], 221);
        assert_eq!(truncated["actual_end_line"], 221);
        assert_eq!(truncated["line_truncated"], true);
        assert_eq!(truncated["original_line_bytes"], long.len());
        let prefix = truncated["lines"][0].as_str().unwrap();
        assert!(!prefix.is_empty() && prefix.len() < long.len() && long.starts_with(prefix));
        assert_eq!(rows[2]["actual_end_line"], 222);
        assert_eq!(rows[2]["lines"], json!(["last"]));
    }

    #[cfg(unix)]
    #[test]
    fn invalid_utf8_and_raw_offsets_agree_between_fd_and_blob() {
        let f = Fixture::new();
        let mut raw = vec![b'a'; 8191];
        raw.extend_from_slice("界\r\n".as_bytes());
        raw.resize(16383, b'b');
        raw.extend_from_slice(b"\xe2\x82X\r\n");
        raw.extend_from_slice("猫�end\r".as_bytes());
        commit_bytes(
            &f.repo,
            "refs/heads/main",
            &[f.root],
            &[("mixed.txt", &raw)],
        );
        f.repo
            .checkout_head(Some(git2::build::CheckoutBuilder::new().force()))
            .unwrap();
        let expected = String::from_utf8_lossy(&raw);
        let regex = regex::Regex::new(r"^|界|�|$").unwrap();
        let mut baseline = None;
        for target in [
            Target::Commit {
                r#ref: "main".into(),
            },
            Target::Workspace {
                workspace_id: Uuid::from_u128(3),
            },
        ] {
            let mut request = f.request(grep(r"^|界|�|$", Syntax::Regex, Output::Content));
            request.target = target;
            let first = f.read(&request);
            assert_eq!(first["items"][0]["revision"], hash(&raw));
            assert_eq!(first["items"][0]["invalid_utf8"], true);
            assert_eq!(first["scan_bytes_charged"], raw.len());
            request.limit = 2;
            let first = f.read(&request);
            let next: Cursor =
                serde_json::from_str(first["next_cursor"].as_str().unwrap()).unwrap();
            assert_eq!(next.item, expected.lines().next().unwrap().len() + 2);
            assert_eq!(next.match_byte, Some(0));

            let hits = pages(&f, &mut request);
            let positions: Vec<_> = hits
                .iter()
                .map(|hit| {
                    (
                        hit["line"].as_u64().unwrap() as usize,
                        hit["column"].as_u64().unwrap() as usize,
                        hit["matched"].as_str().unwrap(),
                    )
                })
                .collect();
            let expected_positions: Vec<_> = expected
                .lines()
                .enumerate()
                .flat_map(|(number, line)| {
                    regex.find_iter(line).map(move |found| {
                        (
                            number + 1,
                            line[..found.start()].chars().count() + 1,
                            found.as_str(),
                        )
                    })
                })
                .collect();
            assert_eq!(positions, expected_positions);
            if let Some(baseline) = &baseline {
                assert_eq!(&hits, baseline);
            }
            baseline = Some(hits);

            request.cursor = None;
            request.operation = Operation::Read {
                path: String::new(),
                start_line: 0,
                end_line: 0,
                ranges: vec![ReadRange {
                    path: "mixed.txt".into(),
                    start_line: 1,
                    end_line: 5,
                    expected_revision: Some(hash(&raw)),
                }],
            };
            let read = f.read(&request);
            assert_eq!(
                read["items"][0]["lines"],
                json!(expected.lines().collect::<Vec<_>>())
            );
            assert_eq!(read["items"][0]["invalid_utf8"], true);
        }
    }

    #[cfg(unix)]
    #[test]
    fn large_batch_shares_one_scan_per_page_without_reordering_ranges() {
        let f = Fixture::new();
        let long = "界".repeat(2 * 1024 * 1024);
        let mut lines = vec![long];
        lines.extend((2..=240).map(|n| format!("{n:03} {}", "x".repeat(510))));
        let raw = lines.join("\r\n");
        commit(
            &f.repo,
            "refs/heads/main",
            &[f.root],
            &[("large.txt", &raw)],
        );
        f.repo
            .checkout_head(Some(git2::build::CheckoutBuilder::new().force()))
            .unwrap();
        let revision = hash(raw.as_bytes());
        let bounds = [
            (240, 245),
            (2, 240),
            (12, 27),
            (240, 245),
            (1, 2),
            (113, 114),
            (2, 2),
            (222, 230),
            (5, 5),
            (10, 11),
        ];
        for target in [
            Target::Commit {
                r#ref: "main".into(),
            },
            Target::Workspace {
                workspace_id: Uuid::from_u128(3),
            },
        ] {
            let mut request = f.request(Operation::Read {
                path: String::new(),
                start_line: 0,
                end_line: 0,
                ranges: bounds
                    .iter()
                    .map(|&(start_line, end_line)| ReadRange {
                        path: "large.txt".into(),
                        start_line,
                        end_line,
                        expected_revision: Some(revision.clone()),
                    })
                    .collect(),
            });
            request.target = target;
            request.limit = 50;
            let mut next_range = 0;
            let mut next_line = bounds[0].0;
            loop {
                let page = f.read(&request);
                assert_eq!(page["attempted_files"], 1);
                assert_eq!(page["scan_bytes_charged"], raw.len());
                assert!(page["budgets"]["maximum_source_bytes"].is_null());
                for row in page["items"].as_array().unwrap() {
                    assert_eq!(row["range_index"], next_range + 1);
                    assert_eq!(row["actual_start_line"], next_line);
                    assert_eq!(row["total_lines"], lines.len());
                    assert_eq!(row["revision"], revision);
                    assert_eq!(row["invalid_utf8"], false);
                    for returned in row["lines"].as_array().unwrap() {
                        let line = &lines[next_line - 1];
                        if next_line == 1 {
                            assert_eq!(row["original_line_bytes"], line.len());
                            assert!(line.starts_with(returned.as_str().unwrap()));
                            assert_ne!(returned, line);
                        } else {
                            assert_eq!(returned, line);
                        }
                        next_line += 1;
                    }
                    assert_eq!(row["actual_end_line"], next_line - 1);
                    if next_line > bounds[next_range].1.min(lines.len()) {
                        next_range += 1;
                        if next_range < bounds.len() {
                            next_line = bounds[next_range].0;
                        }
                    }
                }
                let Some(cursor) = page["next_cursor"].as_str() else {
                    assert_eq!(page["complete"], true);
                    break;
                };
                request.cursor = Some(cursor.to_owned());
            }
            assert_eq!(next_range, bounds.len());
        }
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
    /// Measure two concurrent sparse grep requests against the same fixed source.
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
