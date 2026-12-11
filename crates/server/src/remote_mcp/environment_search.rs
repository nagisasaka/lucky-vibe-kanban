#[cfg(target_os = "linux")]
use super::errors;

#[cfg(target_os = "linux")]
mod linux {
    use std::{
        collections::VecDeque,
        ffi::{OsStr, OsString},
        fs::File,
        io::{BufRead, BufReader, Read, Seek, SeekFrom, Take},
        os::unix::ffi::{OsStrExt, OsStringExt},
        path::{Path, PathBuf},
    };

    use anyhow::Result;
    use base64::{Engine, engine::general_purpose::STANDARD};
    use git::repository_read::{
        Filter, OUTPUT, Output, Page, PathMatcher, Syntax, grep_excerpt, grep_matches_from,
        grep_regex,
    };
    use serde::{Deserialize, Serialize};
    use serde_json::{Value, json};
    use sha2::{Digest, Sha256};
    use utils::mcp_error::{Category, Diagnostic};

    use super::{
        super::{environment::preflight, environment_files as fd},
        errors,
    };

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Options {
        #[serde(default)]
        filter: Filter,
        limit: Option<usize>,
        cursor: Option<String>,
        query: Option<String>,
        syntax: Option<Syntax>,
        case_sensitive: Option<bool>,
        output: Option<Output>,
        #[serde(default)]
        context_lines: usize,
    }

    struct Grep {
        regex: regex::Regex,
        output: Output,
        context: usize,
    }

    #[derive(Serialize, Deserialize)]
    struct Cursor {
        version: u8,
        query: String,
        // Base64 preserves the exact OS path bytes, including invalid UTF-8.
        path: String,
        exclusions: usize,
        file: Option<FileCursor>,
    }

    #[derive(Serialize, Deserialize)]
    struct FileCursor {
        size: u64,
        observed: Value,
        end_anchor: String,
        invalid_utf8: bool,
        next: FilePosition,
    }

    #[derive(Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum FilePosition {
        Match {
            position: MatchPosition,
            anchor: String,
        },
        Aggregate(u64),
        Binary,
    }

    fn digest(value: &impl Serialize) -> Result<String> {
        Ok(format!("{:x}", Sha256::digest(serde_json::to_vec(value)?)))
    }

    fn validation(message: &'static str) -> anyhow::Error {
        errors::rejection_with_message(Category::Validation, message)
    }

    fn changed() -> anyhow::Error {
        errors::rejection_with_message(
            Category::Conflict,
            "filesystem search position changed; restart from the first page",
        )
    }

    impl Cursor {
        fn decode(cursor: &str, query: &str) -> Result<(Self, PathBuf)> {
            let position: Self =
                serde_json::from_str(cursor).map_err(|_| validation("Invalid search cursor"))?;
            preflight!(
                Category::Validation,
                position.version == 2 && position.query == query,
                "Search cursor does not match this request"
            );
            let bytes = STANDARD
                .decode(&position.path)
                .map_err(|_| validation("Invalid search path in cursor"))?;
            // This path only guides traversal. Each returned entry still comes from a checked parent FD.
            Ok((position, PathBuf::from(OsString::from_vec(bytes))))
        }
    }

    struct Results {
        page: Page,
        limit: usize,
        items: Vec<Value>,
        exclusions: Vec<Value>,
        exclusions_total: usize,
        stop_reason: Option<&'static str>,
    }

    impl Results {
        fn push_item(&mut self, item: Value) -> bool {
            if self.items.len() >= self.limit {
                self.stop_reason = Some("item_limit");
                return false;
            }
            if !self.page.push(item, &mut self.items) {
                self.stop_reason = Some("output_byte_limit");
                return false;
            }
            true
        }

        fn exclude(&mut self, path: &Path, status: &str) -> bool {
            let path = path
                .to_str()
                .map(str::to_owned)
                .unwrap_or_else(|| format!("{path:?}"));
            if !self
                .page
                .push(json!({"path":path,"status":status}), &mut self.exclusions)
            {
                self.stop_reason = Some("output_byte_limit");
                return false;
            }
            self.exclusions_total = self.exclusions_total.saturating_add(1);
            true
        }
    }

    struct Directory {
        file: File,
        path: PathBuf,
        names: std::vec::IntoIter<OsString>,
    }

    impl Directory {
        fn new(file: File, path: PathBuf) -> Result<Self> {
            let mut names: Vec<OsString> = fd::directory_entries(&file)?
                .map(|result| result.map(|entry| entry.file_name()))
                .collect::<std::io::Result<_>>()
                .map_err(fd::io_error)?;
            names.sort_unstable();
            Ok(Self {
                file,
                path,
                names: names.into_iter(),
            })
        }
    }

    enum Entry {
        Directory(Directory),
        File(File),
        Excluded(&'static str),
    }

    struct Walk<'a> {
        directories: Vec<Directory>,
        start: &'a Path,
        start_fs: libc::c_long,
        filter: PathMatcher<'a>,
        ignore_invalid_directories: bool,
    }

    impl Walk<'_> {
        fn inspect(&self, parent: &File, name: &OsStr, path: &Path) -> Result<Option<Entry>> {
            let text = path.to_string_lossy();
            let invalid_name = matches!(text, std::borrow::Cow::Owned(_));
            let visit_directory = self.filter.may_descend(&text)
                && !(invalid_name && self.ignore_invalid_directories);
            let match_file = self.filter.matches(path);
            if !visit_directory && !match_file {
                return Ok(None);
            }
            let file = fd::inspect_at(parent, name)?;
            let kind = file.metadata().map_err(fd::io_error)?.file_type();
            if !(if kind.is_dir() {
                visit_directory
            } else {
                match_file
            }) {
                return Ok(None);
            }
            if !kind.is_dir() && !kind.is_file() {
                let status = if invalid_name {
                    "non_utf8_name"
                } else if kind.is_symlink() {
                    "symlink_rejected"
                } else {
                    "special_rejected"
                };
                return Ok(Some(Entry::Excluded(status)));
            }
            let child_fs = fd::filesystem_type(&file)?;
            let skip = if fd::is_kernel_filesystem(self.start_fs) {
                child_fs != self.start_fs
            } else {
                fd::is_kernel_filesystem(child_fs)
                    || (self.start == Path::new("/")
                        && (path == Path::new("proc") || path == Path::new("sys")))
            };
            if skip {
                return Ok(None);
            }
            Ok(Some(if invalid_name {
                Entry::Excluded("non_utf8_name")
            } else if kind.is_dir() {
                Entry::Directory(Directory::new(file, path.to_owned())?)
            } else {
                Entry::File(file)
            }))
        }

        fn next(&mut self, resume: Option<&Path>) -> Option<(PathBuf, Entry)> {
            while let Some(parent) = self.directories.last_mut() {
                let Some(name) = parent.names.next() else {
                    self.directories.pop();
                    continue;
                };
                let path = parent.path.join(&name);
                if resume.is_some_and(|first| {
                    path.components().cmp(first.components()).is_lt() && !first.starts_with(&path)
                }) {
                    continue;
                }
                let parent = self.directories.last().unwrap();
                match self.inspect(&parent.file, &name, &path) {
                    Ok(Some(Entry::Directory(directory))) => self.directories.push(directory),
                    Ok(Some(entry)) => return Some((path, entry)),
                    Ok(None) => {}
                    Err(_) => return Some((path, Entry::Excluded("unreadable"))),
                }
            }
            None
        }
    }

    pub(crate) fn search(
        root: &Path,
        relative: &str,
        grep: bool,
        project: Option<uuid::Uuid>,
        args: Value,
    ) -> Result<Value> {
        if !grep
            && [
                "query",
                "syntax",
                "case_sensitive",
                "output",
                "context_lines",
            ]
            .iter()
            .any(|key| args.get(key).is_some())
        {
            return Err(validation("Grep arguments require action grep"));
        }
        let options: Options = serde_json::from_value(args)
            .map_err(|_| validation("Invalid filesystem search arguments"))?;
        let limit = options.limit.unwrap_or(20);
        preflight!(
            Category::Validation,
            (1..=50).contains(&limit),
            "Search limit must be between 1 and 50"
        );
        let pattern = if grep {
            let query = options
                .query
                .as_deref()
                .ok_or_else(|| validation("Grep requires query"))?;
            let syntax = options
                .syntax
                .as_ref()
                .ok_or_else(|| validation("Grep requires syntax"))?;
            let case = options
                .case_sensitive
                .ok_or_else(|| validation("Grep requires case_sensitive"))?;
            let output = options
                .output
                .clone()
                .ok_or_else(|| validation("Grep requires output"))?;
            Some(Grep {
                regex: grep_regex(query, syntax, case, options.context_lines)?,
                output,
                context: options.context_lines,
            })
        } else {
            None
        };
        let filter = options.filter.matcher_with_directory(|path| {
            !path.is_empty()
                && !path.contains('\0')
                && path.split('/').all(|part| !matches!(part, "" | "." | ".."))
        })?;
        let directory = fd::open(root, relative, true)?;
        let start = root.join(relative);
        let start_fs = fd::filesystem_type(&directory)?;
        preflight!(
            Category::Validation,
            !grep || !fd::is_kernel_filesystem(start_fs),
            "recursive grep is unsupported on procfs and sysfs"
        );
        let stat = fd::stamp(&directory.metadata().map_err(fd::io_error)?);
        let query = digest(&json!({
            "root":root,"start":start,"device":stat["device"],"inode":stat["inode"],
            "grep":grep,"project":project,"filter":options.filter,"query":options.query,
            "syntax":options.syntax,"case_sensitive":options.case_sensitive,
            "output":options.output,"context_lines":options.context_lines,"limit":limit
        }))?;
        let mut resume = options
            .cursor
            .as_deref()
            .map(|value| Cursor::decode(value, &query))
            .transpose()?;
        let mut results = Results {
            page: Page::default(),
            limit,
            items: Vec::new(),
            exclusions: Vec::new(),
            exclusions_total: resume
                .as_ref()
                .map_or(0, |(position, _)| position.exclusions),
            stop_reason: None,
        };
        let mut walk = Walk {
            directories: vec![Directory::new(directory, PathBuf::new())?],
            start: &start,
            start_fs,
            filter,
            ignore_invalid_directories: options.filter.glob.as_deref().is_some_and(|glob| {
                // Literals cannot contain an invalid component. Simple single-component
                // globs cannot match descendants. Leave other patterns conservative.
                !glob.contains(['[', '{'])
                    && !glob.contains("**")
                    && (!glob.contains('/') || !glob.contains(['*', '?']))
            }),
        };
        let mut next_cursor = None;
        while let Some((path, entry)) = walk.next(resume.as_ref().map(|(_, path)| path.as_path())) {
            if let Some((_, position)) = &resume {
                preflight!(
                    Category::Conflict,
                    path.as_os_str() == position.as_os_str(),
                    "filesystem search position changed; restart from the first page"
                );
            }
            let prior = resume.take().and_then(|(position, _)| position.file);
            let pending = match (entry, &pattern) {
                (Entry::Directory(_), _) => unreachable!("walk consumes directories"),
                (Entry::Excluded(status), _) => {
                    if prior.is_some() {
                        return Err(changed());
                    }
                    results.exclude(&path, status);
                    None
                }
                (Entry::File(file), Some(pattern)) => {
                    grep_file(file, &path, pattern, prior, &mut results)?
                }
                (Entry::File(_), None) => {
                    results.push_item(json!({"path":path}));
                    None
                }
            };
            if results.stop_reason.is_some() {
                next_cursor = Some(serde_json::to_string(&Cursor {
                    version: 2,
                    query,
                    path: STANDARD.encode(path.as_os_str().as_bytes()),
                    exclusions: results.exclusions_total,
                    file: pending,
                })?);
                break;
            }
        }
        if resume.is_some() {
            return Err(changed());
        }

        let complete = next_cursor.is_none();
        Ok(json!({
            "path":start, "items":results.items, "exclusions":results.exclusions,
            "complete":complete,"search_complete":complete && results.exclusions_total==0,
            "exclusions_total":results.exclusions_total,"stop_reason":results.stop_reason,
            "next_cursor":next_cursor,"budgets":{"item_limit":limit,"output_bytes":OUTPUT},
            "snapshot":"live_directory_observation",
            "observed_at":chrono::Utc::now().to_rfc3339(),
        }))
    }

    struct Line {
        offset: u64,
        text: String,
    }

    struct Lines<'a> {
        reader: BufReader<Take<&'a mut File>>,
        offset: u64,
        invalid_utf8: bool,
        binary: bool,
    }

    impl Lines<'_> {
        fn line(&mut self, bytes: &mut Vec<u8>) -> Result<bool> {
            bytes.clear();
            let read = self.reader.read_until(b'\n', bytes).map_err(fd::io_error)?;
            if read == 0 {
                if self.reader.get_ref().limit() > 0 {
                    return Err(changed());
                }
                return Ok(false);
            }
            self.offset += read as u64;
            self.binary |= bytes.contains(&0);
            // Match str::lines, which drops CR only as part of CRLF.
            if bytes.pop_if(|last| *last == b'\n').is_some() {
                bytes.pop_if(|last| *last == b'\r');
            }
            Ok(true)
        }

        fn next(&mut self, mut bytes: Vec<u8>) -> Result<Option<Line>> {
            let offset = self.offset;
            if !self.line(&mut bytes)? || self.binary {
                return Ok(None);
            }
            // Reuse the allocation for valid lines. Only malformed text needs a replacement buffer.
            let text = match String::from_utf8(bytes) {
                Ok(text) => text,
                Err(error) => {
                    self.invalid_utf8 = true;
                    String::from_utf8_lossy(error.as_bytes()).into_owned()
                }
            };
            Ok(Some(Line { offset, text }))
        }

        fn classify_remaining(&mut self) -> Result<()> {
            let mut bytes = Vec::new();
            while !self.binary && self.line(&mut bytes)? {
                self.invalid_utf8 |= std::str::from_utf8(&bytes).is_err();
            }
            Ok(())
        }
    }

    #[derive(Serialize, Deserialize)]
    struct MatchPosition {
        offset: u64,
        line: u64,
        byte_in_text: usize,
        context_offset: u64,
    }

    fn content_matches(
        lines: &mut Lines<'_>,
        grep: &Grep,
        path: &str,
        resume: Option<&MatchPosition>,
        results: &mut Results,
    ) -> Result<Option<MatchPosition>> {
        let mut previous = VecDeque::<(u64, String, bool)>::new();
        let mut ahead = VecDeque::new();
        let mut line_number = resume.map_or(1, |position| {
            position.line.saturating_sub(grep.context as u64).max(1)
        });
        for _ in 0..=grep.context {
            if let Some(line) = lines.next(Vec::new())? {
                ahead.push_back(line);
            } else {
                break;
            }
        }
        let mut resume = resume;
        while let Some(line) = ahead.pop_front() {
            if lines.binary {
                break;
            }
            let text = line.text.as_str();
            let mut excerpt = None;
            if resume.is_none_or(|position| line_number >= position.line) {
                let position = resume.take();
                let local = position.map_or(0, |position| position.byte_in_text);
                if position.is_some_and(|position| {
                    line.offset != position.offset || !text.is_char_boundary(local)
                }) {
                    return Err(changed());
                }
                let mut hits = grep_matches_from(&grep.regex, text, local).peekable();
                if position.is_some() && hits.peek().is_none_or(|found| found.start() != local) {
                    return Err(changed());
                }
                let mut context = None;
                let mut last_end = 0;
                let mut last_end_column = 1;
                for hit in hits {
                    let column = last_end_column + text[last_end..hit.start()].chars().count();
                    let end_column = column + hit.as_str().chars().count();
                    last_end = hit.end();
                    last_end_column = end_column;
                    let (matched, matched_truncated) = grep_excerpt(hit.as_str(), 1024);
                    let (context, truncated) = context.get_or_insert_with(|| {
                        let (prefix, mut truncated) =
                            *excerpt.get_or_insert_with(|| grep_excerpt(text, 512));
                        let mut context = Vec::with_capacity(previous.len() + ahead.len() + 1);
                        for (_, prefix, cut) in &previous {
                            context.push(prefix.as_str());
                            truncated |= *cut;
                        }
                        context.push(prefix);
                        for following in &ahead {
                            let (prefix, cut) = grep_excerpt(&following.text, 512);
                            context.push(prefix);
                            truncated |= cut;
                        }
                        (context, truncated)
                    });
                    let item = json!({
                        "path":path, "line":line_number, "column":column,
                        "end_column_exclusive":end_column,"matched":matched,
                        "matched_truncated":matched_truncated,"context":context,
                        "context_start_line":line_number-previous.len() as u64,
                        "context_truncated":truncated,"invalid_utf8":false
                    });
                    if !results.push_item(item) {
                        return Ok(Some(MatchPosition {
                            offset: line.offset,
                            line: line_number,
                            byte_in_text: hit.start(),
                            context_offset: previous.front().map_or(line.offset, |item| item.0),
                        }));
                    }
                }
            }
            if grep.context > 0 {
                if previous.len() == grep.context {
                    previous.pop_front();
                }
                let (prefix, cut) = excerpt.unwrap_or_else(|| grep_excerpt(text, 512));
                previous.push_back((line.offset, prefix.to_owned(), cut));
            }
            line_number += 1;
            if let Some(next) = lines.next(line.text.into_bytes())? {
                ahead.push_back(next);
            }
        }
        if resume.is_some() && !lines.binary {
            return Err(changed());
        }
        Ok(None)
    }

    fn grep_file(
        fd: File,
        path: &Path,
        grep: &Grep,
        prior: Option<FileCursor>,
        results: &mut Results,
    ) -> Result<Option<FileCursor>> {
        let start_item = results.items.len();
        let budget = results.page.clone();
        let continuing = prior.is_some();
        let (reason, pending) = match fd::reopen(&fd).and_then(|file| {
            scan_file(
                file,
                path.to_str().unwrap(),
                grep,
                prior,
                results,
                start_item,
            )
        }) {
            Ok(Some(file)) if matches!(file.next, FilePosition::Binary) => ("binary", Some(file)),
            Ok(next) => return Ok(next),
            Err(_) if continuing => return Err(changed()),
            Err(error)
                if error
                    .downcast_ref::<Diagnostic>()
                    .is_some_and(|e| e.category == Category::Conflict) =>
            {
                return Err(error);
            }
            Err(_) => ("unreadable", None),
        };
        // Every provisional match from this file is discarded on binary or I/O failure.
        results.items.truncate(start_item);
        results.page = budget;
        results.stop_reason = None;
        Ok(if results.exclude(path, reason) {
            None
        } else {
            pending
        })
    }

    fn scan_file(
        mut file: File,
        path: &str,
        grep: &Grep,
        prior: Option<FileCursor>,
        results: &mut Results,
        start_item: usize,
    ) -> Result<Option<FileCursor>> {
        let before = fd::stamp(&file.metadata().map_err(fd::io_error)?);
        let current_size = before["size"].as_u64().unwrap();
        let (size, end_anchor, mut invalid_utf8, next) = match prior {
            Some(prior) => {
                if prior.observed["size"]
                    .as_u64()
                    .is_none_or(|size| prior.size > size)
                    || !fd::same_file(&prior.observed, &before)
                    || !fd::unchanged_or_grew(&prior.observed, &before)
                    || fd::anchor(&mut file, prior.size)? != prior.end_anchor
                {
                    return Err(changed());
                }
                (
                    prior.size,
                    prior.end_anchor,
                    prior.invalid_utf8,
                    Some(prior.next),
                )
            }
            None => (
                current_size,
                fd::anchor(&mut file, current_size)?,
                false,
                None,
            ),
        };
        let mut content = None;
        let mut aggregate = 0;
        let mut binary = false;
        let initial = next.is_none();
        let known_binary = matches!(next, Some(FilePosition::Binary));
        match next {
            Some(FilePosition::Aggregate(count))
                if !matches!(grep.output, Output::Content) && count > 0 =>
            {
                aggregate = count
            }
            Some(FilePosition::Binary) => binary = true,
            next => {
                let resume = match next {
                    Some(FilePosition::Match { position, anchor })
                        if matches!(grep.output, Output::Content)
                            && position.context_offset <= position.offset
                            && position.offset < size
                            && (1..=size).contains(&position.line)
                            && (position.context_offset == 0)
                                == (position.line <= grep.context as u64 + 1)
                            && fd::anchor(&mut file, position.offset)? == anchor =>
                    {
                        Some(position)
                    }
                    None => None,
                    _ => return Err(changed()),
                };
                let start = resume
                    .as_ref()
                    .map_or(0, |position| position.context_offset);
                file.seek(SeekFrom::Start(start.saturating_sub(1)))
                    .map_err(fd::io_error)?;
                if start > 0 {
                    let mut before = [0];
                    file.read_exact(&mut before).map_err(fd::io_error)?;
                    if before[0] != b'\n' {
                        return Err(changed());
                    }
                }
                let mut lines = Lines {
                    reader: BufReader::new((&mut file).take(size - start)),
                    offset: start,
                    invalid_utf8: false,
                    binary: false,
                };
                match grep.output {
                    Output::Content => {
                        content = content_matches(&mut lines, grep, path, resume.as_ref(), results)?
                    }
                    Output::Count | Output::Files => {
                        let mut bytes = Vec::new();
                        while let Some(line) = lines.next(bytes)? {
                            if matches!(grep.output, Output::Count) {
                                aggregate += grep.regex.find_iter(&line.text).count() as u64;
                            } else if grep.regex.is_match(&line.text) {
                                aggregate = 1;
                                lines.classify_remaining()?;
                                break;
                            }
                            bytes = line.text.into_bytes();
                        }
                    }
                }
                // Classify the fixed extent before committing any first-page matches.
                if initial && content.is_some() {
                    lines.classify_remaining()?;
                }
                invalid_utf8 |= lines.invalid_utf8;
                binary = lines.binary;
            }
        }
        if fd::anchor(&mut file, size)? != end_anchor {
            return Err(changed());
        }
        let observed = fd::stamp(&file.metadata().map_err(fd::io_error)?);
        if !fd::same_file(&before, &observed) || !fd::unchanged_or_grew(&before, &observed) {
            return Err(changed());
        }
        let next = if binary {
            if !initial && !known_binary {
                return Err(changed());
            }
            Some(FilePosition::Binary)
        } else if let Some(position) = content {
            Some(FilePosition::Match {
                anchor: fd::anchor(&mut file, position.offset)?,
                position,
            })
        } else if aggregate > 0 {
            let mut item = json!({"path":path,"invalid_utf8":invalid_utf8});
            if matches!(grep.output, Output::Count) {
                item["count"] = json!(aggregate);
            }
            (!results.push_item(item)).then_some(FilePosition::Aggregate(aggregate))
        } else {
            None
        };
        if invalid_utf8 && !binary {
            for item in &mut results.items[start_item..] {
                item["invalid_utf8"] = json!(true);
            }
        }
        Ok(next.map(|next| FileCursor {
            size,
            observed,
            end_anchor,
            invalid_utf8,
            next,
        }))
    }
}

#[cfg(target_os = "linux")]
pub(super) use linux::search;

#[cfg(not(target_os = "linux"))]
pub(super) fn search(
    _root: &std::path::Path,
    _relative: &str,
    _grep: bool,
    _project: Option<uuid::Uuid>,
    _args: serde_json::Value,
) -> anyhow::Result<serde_json::Value> {
    anyhow::bail!("runtime file access requires Linux")
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::{
        fs,
        io::Write,
        os::unix::{ffi::OsStrExt, fs::PermissionsExt},
        path::Path,
        sync::Arc,
    };

    use serde_json::{Value, json};

    fn search(root: &Path, relative: &str, grep: bool, args: Value) -> anyhow::Result<Value> {
        super::search(root, relative, grep, None, args)
    }
    use crate::remote_mcp::{
        environment::Environment,
        environment_tests::{runtime_fixture, serve, settings},
    };

    fn grep(query: &str, output: &str) -> Value {
        json!({"query":query,"syntax":"regex","case_sensitive":true,"output":output})
    }

    fn append(path: &Path, bytes: &[u8]) {
        fs::OpenOptions::new()
            .append(true)
            .open(path)
            .unwrap()
            .write_all(bytes)
            .unwrap();
    }

    fn all_pages(root: &Path, grep: bool, mut args: Value) -> (Vec<Value>, Vec<Value>, Value) {
        let mut items = Vec::new();
        let mut exclusions = Vec::new();
        for _ in 0..100 {
            let page = search(root, "", grep, args.clone()).unwrap();
            items.extend_from_slice(page["items"].as_array().unwrap());
            exclusions.extend_from_slice(page["exclusions"].as_array().unwrap());
            if page["complete"] == true {
                assert_eq!(page["exclusions_total"], exclusions.len());
                assert_eq!(page["search_complete"], exclusions.is_empty());
                return (items, exclusions, page);
            }
            assert!(page["next_cursor"].is_string());
            assert!(
                !page["items"].as_array().unwrap().is_empty()
                    || !page["exclusions"].as_array().unwrap().is_empty()
            );
            args["cursor"] = page["next_cursor"].clone();
        }
        panic!("Search did not finish");
    }

    #[test]
    fn glob_paginates_depth_order_and_excludes_non_utf8_and_special_entries() {
        use std::{
            ffi::{CString, OsStr},
            os::unix::fs::symlink,
        };
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("a/secrets")).unwrap();
        fs::create_dir(root.join(OsStr::from_bytes(b"b\xff"))).unwrap();
        for name in ["a-/b", "a/.hidden", "a/secrets/x.pem", "z"] {
            let path = root.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "hit").unwrap();
        }
        let pipe = CString::new(root.join("fifo").as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(pipe.as_ptr(), 0o600) }, 0);
        symlink("/proc/version", root.join("link")).unwrap();
        fs::write(root.join("unreadable"), "hit").unwrap();
        fs::set_permissions(root.join("unreadable"), fs::Permissions::from_mode(0o0)).unwrap();
        let (items, exclusions, _) =
            all_pages(root, false, json!({"limit":1,"filter":{"glob":"**"}}));
        let paths: Vec<_> = items
            .iter()
            .map(|item| item["path"].as_str().unwrap())
            .collect();
        assert_eq!(
            paths,
            ["a/.hidden", "a/secrets/x.pem", "a-/b", "unreadable", "z"]
        );
        assert_eq!(exclusions.len(), 3);
        assert_eq!(exclusions[0]["status"], "non_utf8_name");
        assert!(exclusions[0]["path"].as_str().unwrap().contains("\\xFF"));
        assert_eq!(exclusions[1]["status"], "special_rejected");
        assert_eq!(exclusions[2]["status"], "symlink_rejected");

        let result = search(
            root,
            "",
            false,
            json!({"filter":{"glob":"*","filename_contains":"z"},"limit":1}),
        )
        .unwrap();
        assert_eq!(result["items"], json!([{"path":"z"}]));
        assert_eq!(result["complete"], true);
        let result = search(
            root,
            "",
            false,
            json!({"filter":{"directory_prefix":"a/secrets","glob":"**/*.pem"}}),
        )
        .unwrap();
        assert_eq!(result["items"], json!([{"path":"a/secrets/x.pem"}]));
        let result = search(root, "", true, grep("hit", "files")).unwrap();
        if unsafe { libc::geteuid() } != 0 {
            assert!(
                result["exclusions"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|value| value == &json!({"path":"unreadable","status":"unreadable"}))
            );
        }
    }

    #[test]
    fn glob_only_filters_keep_non_utf8_exclusions_in_scope() {
        use std::ffi::OsStr;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let invalid_dir = root.join(OsStr::from_bytes(b"irrelevant\xff"));
        fs::create_dir(&invalid_dir).unwrap();
        fs::write(invalid_dir.join("nested.log"), "hit").unwrap();
        for name in [b"keep.log".as_slice(), b"rawA.txt", b"raw\xff.txt"] {
            fs::write(root.join(OsStr::from_bytes(name)), "hit").unwrap();
        }

        for (is_grep, mut args) in [(false, json!({})), (true, grep("hit", "files"))] {
            args["limit"] = json!(1);
            for pattern in ["keep.log", "*.log"] {
                args["filter"] = json!({"glob":pattern});
                let page = search(root, "", is_grep, args.clone()).unwrap();
                assert_eq!(page["items"][0]["path"], "keep.log");
                assert_eq!(page["exclusions"], json!([]), "{page}");
                assert_eq!(page["search_complete"], true);
                assert!(page["next_cursor"].is_null());
            }

            args["filter"] = json!({"glob":"raw?.txt"});
            let page = search(root, "", is_grep, args.clone()).unwrap();
            assert_eq!(page["items"][0]["path"], "rawA.txt");
            assert_eq!(page["exclusions_total"], 1);
            assert_eq!(page["exclusions"][0]["status"], "non_utf8_name");
            assert!(
                page["exclusions"][0]["path"]
                    .as_str()
                    .unwrap()
                    .contains("raw\\xFF.txt")
            );
            assert_eq!(page["complete"], true);
            assert_eq!(page["search_complete"], false);

            args["filter"] = json!({"glob":"**/*.log"});
            let page = search(root, "", is_grep, args).unwrap();
            assert_eq!(page["exclusions_total"], 1);
            assert_eq!(page["exclusions"][0]["status"], "non_utf8_name");
        }
    }

    #[test]
    fn non_utf8_names_only_count_as_exclusions_when_in_scope() {
        use std::ffi::OsStr;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir(root.join("logs")).unwrap();
        fs::create_dir(root.join(OsStr::from_bytes(b"outside\xff"))).unwrap();
        fs::write(root.join("logs/hit.log"), "hit").unwrap();
        fs::write(root.join(OsStr::from_bytes(b"logs/ignored\xff.bin")), "hit").unwrap();
        for i in 0..330 {
            let mut name = format!("{i:04}-{}", "x".repeat(222)).into_bytes();
            name.extend_from_slice(b"\xff");
            fs::write(root.join(OsStr::from_bytes(&name)), "").unwrap();
        }
        let filter = json!({"directory_prefix":"logs","glob":"**/*.log","filename_contains":"hit"});
        for (is_grep, mut args) in [(false, json!({})), (true, grep("hit", "files"))] {
            args["filter"] = filter.clone();
            args["limit"] = json!(1);
            let result = search(root, "", is_grep, args).unwrap();
            assert_eq!(result["items"][0]["path"], "logs/hit.log");
            assert_eq!(result["search_complete"], true);
            assert_eq!(result["exclusions_total"], 0);
            assert!(result["next_cursor"].is_null());
        }

        fs::write(root.join(OsStr::from_bytes(b"logs/hit\xff.log")), "hit").unwrap();
        let (items, exclusions, _) = all_pages(root, false, json!({"filter":filter,"limit":1}));
        assert_eq!(items, [json!({"path":"logs/hit.log"})]);
        assert_eq!(exclusions.len(), 1);
        assert_eq!(exclusions[0]["status"], "non_utf8_name");
        assert!(
            exclusions[0]["path"]
                .as_str()
                .unwrap()
                .contains("hit\\xFF.log")
        );

        // A page can stop on an exclusion whose raw path contains invalid UTF-8.
        let args = json!({});
        let first = search(root, "", false, args.clone()).unwrap();
        assert_eq!(first["stop_reason"], "output_byte_limit");
        let (_, exclusions, _) = all_pages(root, false, args);
        assert_eq!(exclusions.len(), 333);
        assert_eq!(
            exclusions
                .iter()
                .filter_map(|item| item["path"].as_str())
                .collect::<std::collections::BTreeSet<_>>()
                .len(),
            333
        );
    }

    #[tokio::test]
    async fn long_paths_continue_across_http_result_pages() {
        let root = tempfile::tempdir().unwrap();
        let relative = std::iter::repeat_n("d".repeat(242), 15)
            .collect::<Vec<_>>()
            .join("/");
        let directory = root.path().join(relative);
        fs::create_dir_all(&directory).unwrap();
        for n in 0..20 {
            fs::write(
                directory.join(format!("{n:03}-{}{}", "\"".repeat(200), "x".repeat(17))),
                "hit",
            )
            .unwrap();
        }

        let (mut remote, auth, provider) = runtime_fixture().await;
        remote.environment = Some(Arc::new(Environment::new(settings(root.path())).unwrap()));
        let http = serve(remote, auth).await;
        for (action, mut args) in [("glob", json!({})), ("grep", grep("hit", "content"))] {
            args["path"] = json!(root.path());
            args["action"] = json!(action);
            let mut paths = Vec::new();
            for page_index in 0..2 {
                let page = http.value("query_filesystem", args.clone()).await;
                paths.extend(
                    page["items"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|item| item["path"].as_str().unwrap().to_owned()),
                );
                if page_index == 0 {
                    assert_eq!(page["stop_reason"], "output_byte_limit");
                    assert!(page["next_cursor"].is_string());
                    eprintln!(
                        "long-path {action}: {} bytes with {}-byte cursor",
                        page.to_string().len(),
                        page["next_cursor"].as_str().unwrap().len()
                    );
                    args["cursor"] = page["next_cursor"].clone();
                } else {
                    assert_eq!(page["search_complete"], true);
                }
            }
            assert_eq!(paths.len(), 20);
            assert!(paths.iter().all(|path| path.len() == 3866));
            assert!(paths.windows(2).all(|pair| pair[0] < pair[1]));
        }
        provider.abort();
    }

    #[test]
    fn large_lines_keep_regex_unicode_context_and_empty_matches_across_pages() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("large.log");
        let mut log = vec![b'x'; 8191];
        log.extend_from_slice("界\r\n".as_bytes());
        log.extend(std::iter::repeat_n(b'x', 5 * 1024 * 1024));
        log.extend_from_slice("界\r\n".as_bytes());
        log.extend_from_slice(b"\xffxy\r\n");
        log.extend_from_slice("界".as_bytes());
        fs::write(&path, log).unwrap();

        let mut args = grep("界$|^�|\\b$", "content");
        args["limit"] = json!(1);
        args["context_lines"] = json!(2);
        let (rows, excluded, _) = all_pages(dir.path(), true, args);
        assert!(excluded.is_empty());
        assert_eq!(rows.len(), 5);
        assert_eq!(
            rows.iter()
                .map(|item| (
                    item["line"].as_u64().unwrap(),
                    item["column"].as_u64().unwrap(),
                    item["matched"].as_str().unwrap()
                ))
                .collect::<Vec<_>>(),
            [
                (1, 8192, "界"),
                (2, 5 * 1024 * 1024 + 1, "界"),
                (3, 1, "�"),
                (3, 4, ""),
                (4, 1, "界")
            ]
        );
        assert_eq!(rows[0]["context"][2], "�xy");
        assert_eq!(rows[1]["context_start_line"], 1);
        assert!(rows.iter().all(|item| item["invalid_utf8"] == true));
        assert_eq!(rows[0]["context_truncated"], true);
        let count = search(dir.path(), "", true, grep("界$|^�|\\b$", "count")).unwrap();
        assert_eq!(count["items"][0]["count"], rows.len());
        let files = search(dir.path(), "", true, grep("界$|^�|\\b$", "files")).unwrap();
        assert_eq!(
            files["items"],
            json!([{"path":"large.log","invalid_utf8":true}])
        );
        let long_hit = search(dir.path(), "", true, grep("^x+界$", "content")).unwrap();
        assert_eq!(long_hit["items"][1]["matched_truncated"], true);
        assert_eq!(
            long_hit["items"][1]["end_column_exclusive"],
            5 * 1024 * 1024 + 2
        );
    }

    #[test]
    fn late_nul_discards_provisional_matches_and_exclusions_obey_the_byte_budget() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mut binary = fs::File::create(root.join("000.log")).unwrap();
        binary.write_all(b"hit hit\n").unwrap();
        // Fill the region with non-NUL data so the first binary byte is near EOF.
        for _ in 0..80 {
            binary.write_all(&[b'x'; 65_536]).unwrap();
        }
        binary.write_all(b"\0").unwrap();
        for n in 0..330 {
            fs::write(root.join(format!("{n:04}-{}.log", "x".repeat(220))), b"\0").unwrap();
        }
        fs::write(root.join("z.log"), "HIT").unwrap();
        let args = json!({"query":"hit","syntax":"literal","case_sensitive":false,"output":"content","limit":1});
        let first = search(root, "", true, args.clone()).unwrap();
        assert_eq!(first["stop_reason"], "output_byte_limit");
        assert!(first["exclusions"].to_string().len() <= 64 * 1024);
        let (hits, excluded, _) = all_pages(root, true, args);
        assert_eq!(excluded.len(), 331);
        assert!(excluded.iter().all(|item| item["status"] == "binary"));
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0]["path"], "z.log");
        let empty = search(root, "", true, grep("missing", "count")).unwrap();
        assert!(empty["items"].as_array().unwrap().is_empty());
    }

    #[tokio::test]
    async fn filesystem_search_http_resumes_appends_and_rejects_changed_positions() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log");
        let (mut remote, auth, provider) = runtime_fixture().await;
        remote.environment = Some(Arc::new(Environment::new(settings(dir.path())).unwrap()));
        let http = serve(remote, auth).await;
        let args = json!({"path":dir.path(),"action":"grep","query":"hit","syntax":"literal","case_sensitive":true,"output":"content","limit":1,"context_lines":1});
        fs::write(&path, b"\xc3\xa9 hit hit\r\nbefore\n\xff hit").unwrap();
        let mut input = args.clone();
        let mut matches = Vec::new();
        for _ in 0..3 {
            let page = http.value("query_filesystem", input.clone()).await;
            matches.push(page["items"][0].clone());
            input["cursor"] = page["next_cursor"].clone();
            append(&path, b" hit\n");
        }
        assert!(input["cursor"].is_null(), "{input}");
        assert_eq!(
            matches.iter().map(|m| &m["column"]).collect::<Vec<_>>(),
            [&json!(3), &json!(7), &json!(3)]
        );
        assert_eq!(matches[2]["context"], json!(["before", "� hit"]));
        assert!(matches.iter().all(|hit| hit["invalid_utf8"] == true));

        let first = http.value("query_filesystem", args.clone()).await;
        let mut next = args.clone();
        next["cursor"] = first["next_cursor"].clone();
        let mut edited = next.clone();
        edited["query"] = json!("other");
        assert_eq!(
            http.call("runtime", "query_filesystem", edited).await["isError"],
            true
        );
        let mut corrupted: Value = serde_json::from_str(next["cursor"].as_str().unwrap()).unwrap();
        corrupted["file"]["next"]["match"]["position"]["offset"] = json!(99);
        next["cursor"] = json!(corrupted.to_string());
        assert_eq!(
            http.call("runtime", "query_filesystem", next.clone()).await["isError"],
            true
        );
        next["cursor"] = first["next_cursor"].clone();
        fs::write(&path, b"shrink").unwrap();
        assert_eq!(
            http.call("runtime", "query_filesystem", next).await["isError"],
            true
        );

        for rotate in [true, false] {
            fs::write(&path, "hit hit\n").unwrap();
            let page = http.value("query_filesystem", args.clone()).await;
            let mut next = args.clone();
            next["cursor"] = page["next_cursor"].clone();
            if rotate {
                fs::rename(&path, dir.path().join("old")).unwrap();
                fs::write(&path, "hit hit\n").unwrap();
            } else {
                fs::write(&path, "hit cut\n").unwrap();
                append(&path, b"hit\n");
            }
            assert_eq!(
                http.call("runtime", "query_filesystem", next).await["isError"],
                true
            );
        }
        provider.abort();
    }

    #[test]
    fn virtual_search_only_descends_from_explicit_virtual_roots() {
        assert!(search(Path::new("/"), "proc", true, grep("Linux", "files")).is_err());
        let glob = search(
            Path::new("/"),
            "proc",
            false,
            json!({"filter":{"glob":"version"}}),
        )
        .unwrap();
        assert_eq!(glob["items"], json!([{"path":"version"}]));
        if Path::new("/proc/bus/pci/devices").is_file() {
            let proc_bus = search(
                Path::new("/"),
                "proc",
                false,
                json!({"filter":{"directory_prefix":"bus/pci","glob":"bus/pci/devices"}}),
            )
            .unwrap();
            assert_eq!(proc_bus["items"], json!([{"path":"bus/pci/devices"}]));
        }
        if Path::new("/sys/fs/cgroup/cgroup.controllers").is_file() {
            let cgroup = search(
                Path::new("/"),
                "sys",
                false,
                json!({"filter":{"directory_prefix":"fs/cgroup","glob":"fs/cgroup/cgroup.controllers"}}),
            ).unwrap();
            assert_eq!(cgroup["items"], json!([]));
            assert_eq!(cgroup["exclusions"], json!([]));
        }
        // Test the traversal rule from / without scanning unrelated live trees.
        let proc_filter = json!({"filter":{"directory_prefix":"proc","glob":"proc/version"}});
        let glob = search(Path::new("/"), "", false, proc_filter).unwrap();
        assert!(glob["items"].as_array().unwrap().is_empty());
        assert!(glob["exclusions"].as_array().unwrap().is_empty());
    }
}
