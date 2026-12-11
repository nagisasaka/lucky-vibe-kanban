#[cfg(target_os = "linux")]
use super::errors;

#[cfg(target_os = "linux")]
mod linux {
    use std::{
        collections::VecDeque,
        ffi::{OsStr, OsString},
        fs::File,
        io::{BufRead, BufReader, Read, Seek, SeekFrom, Take},
        os::unix::ffi::OsStrExt,
        path::{Component, Path, PathBuf},
    };

    use anyhow::Result;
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
        // An OS path may contain invalid UTF-8. Keep its exact bytes for ordering.
        path: Vec<u8>,
        exclusions: usize,
        file: Option<FileCursor>,
    }

    #[derive(Serialize, Deserialize)]
    struct EncodedCursor {
        position: Cursor,
        checksum: String,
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

    impl EncodedCursor {
        fn decode(cursor: &str, query: &str) -> Result<Cursor> {
            let Self { position, checksum } =
                serde_json::from_str(cursor).map_err(|_| validation("Invalid search cursor"))?;
            preflight!(
                Category::Validation,
                position.version == 1
                    && position.query == query
                    && checksum == digest(&position)?
                    && !position.path.contains(&0)
                    && Path::new(OsStr::from_bytes(&position.path))
                        .components()
                        .all(|part| matches!(part, Component::Normal(_))),
                "Search cursor does not match this request"
            );
            Ok(position)
        }

        fn encode(position: Cursor) -> Result<String> {
            let checksum = digest(&position)?;
            Ok(serde_json::to_string(&Self { position, checksum })?)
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

    #[derive(PartialEq, Eq)]
    enum SearchFs {
        Proc,
        Sys,
        Other(libc::c_long),
    }

    fn search_fs(file: &File) -> Result<SearchFs> {
        let kind = fd::filesystem_type(file)?;
        Ok(match kind {
            libc::PROC_SUPER_MAGIC => SearchFs::Proc,
            libc::SYSFS_MAGIC => SearchFs::Sys,
            _ => SearchFs::Other(kind),
        })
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
        File(File),
        Excluded(&'static str),
    }

    struct Walk<'a> {
        directories: Vec<Directory>,
        start: &'a Path,
        start_fs: SearchFs,
        filter: PathMatcher<'a>,
    }

    impl Walk<'_> {
        fn inspect(&self, parent: &File, name: &OsStr, path: &Path) -> Result<Option<Entry>> {
            let Some(text) = path.to_str() else {
                return Ok(Some(Entry::Excluded("non_utf8_name")));
            };
            let visit_directory = self.filter.may_descend(text);
            let match_file = self.filter.matches(text);
            if !visit_directory && !match_file {
                return Ok(None);
            }
            let file = fd::inspect_at(parent, name)?;
            let metadata = file.metadata().map_err(fd::io_error)?;
            if metadata.is_dir() {
                if !visit_directory {
                    return Ok(None);
                }
            } else if !match_file {
                return Ok(None);
            } else if !metadata.is_file() {
                let status = if metadata.is_symlink() {
                    "symlink_rejected"
                } else {
                    "special_rejected"
                };
                return Ok(Some(Entry::Excluded(status)));
            }
            let kind = search_fs(&file)?;
            let skip = match self.start_fs {
                SearchFs::Other(_) => {
                    matches!(kind, SearchFs::Proc | SearchFs::Sys)
                        || (self.start == Path::new("/") && matches!(text, "proc" | "sys"))
                }
                _ => kind != self.start_fs,
            };
            Ok((!skip).then_some(Entry::File(file)))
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
                let entry = match self.inspect(&parent.file, &name, &path) {
                    Ok(Some(entry)) => entry,
                    Ok(None) => continue,
                    Err(_) => Entry::Excluded("unreadable"),
                };
                if let Entry::File(file) = entry {
                    match file.metadata().map(|meta| meta.is_dir()) {
                        Ok(false) => return Some((path, Entry::File(file))),
                        Ok(true) => {
                            match fd::reopen(&file)
                                .and_then(|dir| Directory::new(dir, path.clone()))
                            {
                                Ok(directory) => self.directories.push(directory),
                                Err(_) => return Some((path, Entry::Excluded("unreadable"))),
                            }
                        }
                        Err(_) => return Some((path, Entry::Excluded("unreadable"))),
                    }
                } else {
                    return Some((path, entry));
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
        let start_fs = search_fs(&directory)?;
        preflight!(
            Category::Validation,
            !grep || matches!(start_fs, SearchFs::Other(_)),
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
            .map(|value| EncodedCursor::decode(value, &query))
            .transpose()?;
        let mut results = Results {
            page: Page::default(),
            limit,
            items: Vec::new(),
            exclusions: Vec::new(),
            exclusions_total: resume.as_ref().map_or(0, |position| position.exclusions),
            stop_reason: None,
        };
        let mut walk = Walk {
            directories: vec![Directory::new(directory, PathBuf::new())?],
            start: &start,
            start_fs,
            filter,
        };
        let mut next_cursor = None;
        while let Some((path, entry)) = walk.next(
            resume
                .as_ref()
                .map(|position| Path::new(OsStr::from_bytes(&position.path))),
        ) {
            if let Some(position) = &resume {
                preflight!(
                    Category::Conflict,
                    path.as_os_str().as_bytes() == position.path,
                    "filesystem search position changed; restart from the first page"
                );
            }
            let prior = resume.take().and_then(|position| position.file);
            let pending = match (entry, &pattern) {
                (Entry::Excluded(status), _) => {
                    if prior.is_some() {
                        return Err(changed());
                    }
                    results.exclude(&path, status);
                    None
                }
                (Entry::File(file), Some(pattern)) => {
                    let path_str = path.to_str().unwrap();
                    let start_item = results.items.len();
                    let budget = results.page.clone();
                    let continuing = prior.is_some();
                    match fd::reopen(&file)
                        .and_then(|file| grep_file(file, path_str, pattern, prior, &mut results))
                    {
                        Ok(next) => next,
                        Err(error) => {
                            if continuing {
                                return Err(changed());
                            }
                            if error
                                .downcast_ref::<Diagnostic>()
                                .is_some_and(|error| error.category == Category::Conflict)
                            {
                                return Err(error);
                            }
                            results.items.truncate(start_item);
                            results.page = budget;
                            results.stop_reason = None;
                            results.exclude(&path, "unreadable");
                            None
                        }
                    }
                }
                (Entry::File(_), None) => {
                    results.push_item(json!({"path":path}));
                    None
                }
            };
            if results.stop_reason.is_some() {
                next_cursor = Some(EncodedCursor::encode(Cursor {
                    version: 1,
                    query,
                    path: path.as_os_str().as_bytes().to_vec(),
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

    fn compatible(before: &Value, after: &Value) -> bool {
        before["device"] == after["device"]
            && before["inode"] == after["inode"]
            && (before == after || after["size"].as_u64() > before["size"].as_u64())
    }

    struct Line {
        offset: u64,
        bytes: Vec<u8>,
    }

    impl Line {
        fn text(&self) -> std::borrow::Cow<'_, str> {
            String::from_utf8_lossy(&self.bytes)
        }

        fn excerpt(&self) -> (String, bool) {
            let text = self.text();
            let (prefix, truncated) = grep_excerpt(&text, 512);
            (prefix.to_owned(), truncated)
        }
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
            self.invalid_utf8 |= std::str::from_utf8(bytes).is_err();
            // Match str::lines, which drops CR only as part of CRLF.
            if bytes.pop_if(|last| *last == b'\n').is_some() {
                bytes.pop_if(|last| *last == b'\r');
            }
            Ok(true)
        }

        fn next(&mut self, mut bytes: Vec<u8>) -> Result<Option<Line>> {
            let offset = self.offset;
            Ok(self.line(&mut bytes)?.then_some(Line { offset, bytes }))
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
        let mut seeking = resume.is_some();
        while let Some(line) = ahead.pop_front() {
            if lines.binary {
                break;
            }
            let text = line.text();
            let mut local = 0;
            if seeking {
                let position = resume.unwrap();
                if line_number < position.line {
                    let (prefix, cut) = line.excerpt();
                    previous.push_back((line.offset, prefix, cut));
                    line_number += 1;
                    if let Some(next) = lines.next(line.bytes)? {
                        ahead.push_back(next);
                    }
                    continue;
                }
                local = position.byte_in_text;
                if line.offset != position.offset
                    || !text.is_char_boundary(local)
                    || grep
                        .regex
                        .find_at(&text, local)
                        .is_none_or(|found| found.start() != local)
                {
                    return Err(changed());
                }
                seeking = false;
            }

            let mut context = None;
            let mut last_end = 0;
            let mut last_end_column = 1;
            for hit in grep_matches_from(&grep.regex, &text, local) {
                let stop = MatchPosition {
                    offset: line.offset,
                    line: line_number,
                    byte_in_text: hit.start(),
                    context_offset: previous.front().map_or(line.offset, |item| item.0),
                };
                if results.items.len() >= results.limit {
                    results.stop_reason = Some("item_limit");
                    return Ok(Some(stop));
                }
                let column = last_end_column + text[last_end..hit.start()].chars().count();
                let end_column = column + hit.as_str().chars().count();
                last_end = hit.end();
                last_end_column = end_column;
                let (matched, matched_truncated) = grep_excerpt(hit.as_str(), 1024);
                let (context, truncated) = context.get_or_insert_with(|| {
                    let (prefix, cut) = line.excerpt();
                    let mut truncated = cut;
                    let mut context = Vec::with_capacity(previous.len() + ahead.len() + 1);
                    for (_, prefix, cut) in &previous {
                        context.push(prefix.clone());
                        truncated |= *cut;
                    }
                    context.push(prefix);
                    for following in &ahead {
                        let (prefix, cut) = following.excerpt();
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
                    return Ok(Some(stop));
                }
            }
            if grep.context > 0 {
                if previous.len() == grep.context {
                    previous.pop_front();
                }
                let (prefix, cut) = line.excerpt();
                previous.push_back((line.offset, prefix, cut));
            }
            line_number += 1;
            if let Some(next) = lines.next(line.bytes)? {
                ahead.push_back(next);
            }
        }
        if seeking && !lines.binary {
            return Err(changed());
        }
        Ok(None)
    }

    fn grep_file(
        mut file: File,
        path: &str,
        grep: &Grep,
        prior: Option<FileCursor>,
        results: &mut Results,
    ) -> Result<Option<FileCursor>> {
        let before = fd::stamp(&file.metadata().map_err(fd::io_error)?);
        let current_size = before["size"].as_u64().unwrap();
        let (size, end_anchor, mut invalid_utf8, next) = match prior {
            Some(prior) => {
                if prior.size > current_size
                    || !compatible(&prior.observed, &before)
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
        let checkpoint = (results.page.clone(), results.items.len());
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
                        if position.context_offset > 0 {
                            file.seek(SeekFrom::Start(position.context_offset - 1))
                                .map_err(fd::io_error)?;
                            let mut before = [0];
                            file.read_exact(&mut before).map_err(fd::io_error)?;
                            if before[0] != b'\n' {
                                return Err(changed());
                            }
                        }
                        Some(position)
                    }
                    None => None,
                    _ => return Err(changed()),
                };
                let start = resume
                    .as_ref()
                    .map_or(0, |position| position.context_offset);
                file.seek(SeekFrom::Start(start)).map_err(fd::io_error)?;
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
                        while lines.line(&mut bytes)? && !lines.binary {
                            if matches!(grep.output, Output::Count) {
                                aggregate += grep
                                    .regex
                                    .find_iter(&String::from_utf8_lossy(&bytes))
                                    .count() as u64;
                            } else if aggregate == 0
                                && grep.regex.is_match(&String::from_utf8_lossy(&bytes))
                            {
                                aggregate = 1;
                            }
                        }
                    }
                }
                // The first page classifies the entire fixed extent, even
                // when its unreturned matches already establish a next page.
                if initial && content.is_some() {
                    let mut bytes = Vec::new();
                    while !lines.binary && lines.line(&mut bytes)? {}
                }
                invalid_utf8 |= lines.invalid_utf8;
                binary = lines.binary;
            }
        }
        if fd::anchor(&mut file, size)? != end_anchor {
            return Err(changed());
        }
        let observed = fd::stamp(&file.metadata().map_err(fd::io_error)?);
        if !compatible(&before, &observed) {
            return Err(changed());
        }
        let next = if binary {
            if !initial && !known_binary {
                return Err(changed());
            }
            results.page = checkpoint.0;
            results.items.truncate(checkpoint.1);
            results.stop_reason = None;
            (!results.exclude(Path::new(path), "binary")).then_some(FilePosition::Binary)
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
        if invalid_utf8 {
            for item in &mut results.items[checkpoint.1..] {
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
        fs::set_permissions(root.join("unreadable"), fs::Permissions::from_mode(0)).unwrap();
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
        assert!(first.to_string().len() <= 64 * 1024);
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
        corrupted["position"]["file"]["next"]["match"]["position"]["offset"] = json!(99);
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
        // Test the traversal rule from / without scanning unrelated live trees.
        let proc_filter = json!({"filter":{"directory_prefix":"proc","glob":"proc/version"}});
        let glob = search(Path::new("/"), "", false, proc_filter).unwrap();
        assert!(glob["items"].as_array().unwrap().is_empty());
        assert!(glob["exclusions"].as_array().unwrap().is_empty());
    }
}
