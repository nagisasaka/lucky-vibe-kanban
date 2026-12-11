use std::{
    collections::VecDeque,
    fs::File,
    io::{self, BufRead, BufReader},
    rc::Rc,
};

use anyhow::{Result, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use utils::reference_file::line_content;

use super::{
    Cursor, Output, PAGE_BYTES, Page, ReadRange, grep_excerpt, grep_matches_from, validation,
};

pub(super) struct TextInfo {
    pub revision: String,
    pub invalid_utf8: bool,
    pub total_lines: usize,
}

pub(super) struct Scan<T> {
    pub bytes: usize,
    pub text: Result<(TextInfo, T), &'static str>,
}

impl<T> Scan<T> {
    pub fn excluded(status: &'static str) -> Self {
        Self {
            bytes: 0,
            text: Err(status),
        }
    }

    pub fn charge(self, bytes: &mut usize) -> Result<(TextInfo, T), &'static str> {
        *bytes += self.bytes;
        self.text
    }

    fn map<U>(self, map: impl FnOnce(T) -> U) -> Scan<U> {
        Scan {
            bytes: self.bytes,
            text: self.text.map(|(info, result)| (info, map(result))),
        }
    }
}

pub(super) enum TextInput<'a> {
    File(BufReader<File>),
    Blob(&'a [u8]),
}

impl TextInput<'_> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        match self {
            Self::File(file) => file.fill_buf(),
            Self::Blob(bytes) => bytes.fill_buf(),
        }
    }

    fn consume(&mut self, count: usize) {
        match self {
            Self::File(file) => file.consume(count),
            Self::Blob(bytes) => bytes.consume(count),
        }
    }
}

struct Line<'a> {
    number: usize,
    offset: usize,
    original_bytes: usize,
    prefix: &'a [u8],
}

// Validation only. Keep the incomplete UTF-8 suffix across I/O boundaries;
// decode display and search text separately, with the whole logical line in view.
#[derive(Default)]
struct Utf8Validity {
    tail: [u8; 4],
    len: usize,
    invalid: bool,
}

impl Utf8Validity {
    fn observe(&mut self, mut bytes: &[u8]) {
        if self.invalid {
            return;
        }
        while self.len != 0
            && let Some((&byte, rest)) = bytes.split_first()
        {
            self.tail[self.len] = byte;
            self.len += 1;
            bytes = rest;
            match std::str::from_utf8(&self.tail[..self.len]) {
                Ok(_) => self.len = 0,
                Err(error) if error.error_len().is_some() => {
                    self.invalid = true;
                    return;
                }
                Err(_) => {}
            }
        }
        if let Err(error) = std::str::from_utf8(bytes) {
            if error.error_len().is_some() {
                self.invalid = true;
            } else {
                let tail = &bytes[error.valid_up_to()..];
                self.tail[..tail.len()].copy_from_slice(tail);
                self.len = tail.len();
            }
        }
    }
}

// A blob supplies borrowed lines through its slice's BufRead implementation.
// Only a line spanning FD buffers needs scratch space. Read keeps just enough
// of its raw prefix for display, whereas an active regex needs the whole line.
fn scan_lines(
    mut input: TextInput<'_>,
    mut capture: usize,
    mut visit: impl FnMut(Line<'_>) -> bool,
) -> Result<Scan<()>> {
    let final_buffer = matches!(input, TextInput::Blob(_));
    let mut digest = Sha256::new();
    let mut utf8 = Utf8Validity::default();
    let mut bytes = 0;
    let mut number = 0;
    let mut offset = 0;
    let mut scratch = Vec::new();
    let mut previous = None;
    loop {
        let buffer = match input.fill_buf() {
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            result => result?,
        };
        if buffer.is_empty() {
            if bytes > offset {
                number += 1;
                if capture != 0 {
                    visit(Line {
                        number,
                        offset,
                        original_bytes: bytes - offset,
                        prefix: &scratch,
                    });
                }
            }
            break;
        }
        let delimiter = buffer.iter().position(|&byte| matches!(byte, 0 | b'\n'));
        if let Some(index) = delimiter
            && buffer[index] == 0
        {
            return Ok(Scan {
                bytes: bytes + index + 1,
                text: Err("binary"),
            });
        }
        let segment = &buffer[..delimiter.map_or(buffer.len(), |index| index + 1)];
        bytes += segment.len();
        digest.update(segment);
        utf8.observe(segment);
        if delimiter.is_some() || final_buffer {
            number += 1;
            let body = line_content(segment);
            let split_crlf = segment == b"\n" && previous == Some(b'\r');
            let original_bytes =
                bytes - offset - (segment.len() - body.len()) - usize::from(split_crlf);
            let prefix = if previous.is_none() {
                &body[..body.len().min(capture)]
            } else {
                let remaining = capture.saturating_sub(scratch.len());
                scratch.extend_from_slice(&body[..body.len().min(remaining)]);
                &scratch[..scratch.len().min(original_bytes)]
            };
            if capture != 0
                && !visit(Line {
                    number,
                    offset,
                    original_bytes,
                    prefix,
                })
            {
                capture = 0;
                scratch = Vec::new();
            }
            scratch.clear();
            offset = bytes;
            previous = None;
        } else {
            let remaining = capture.saturating_sub(scratch.len());
            scratch.extend_from_slice(&segment[..segment.len().min(remaining)]);
            previous = segment.last().copied();
        }
        let consumed = segment.len();
        input.consume(consumed);
    }
    let info = TextInfo {
        revision: format!("{:x}", digest.finalize()),
        invalid_utf8: utf8.invalid || utf8.len != 0,
        total_lines: number,
    };
    Ok(Scan {
        bytes,
        text: Ok((info, ())),
    })
}

#[derive(Default)]
struct RangeLines {
    lines: Vec<Rc<ReadLine>>,
    bytes: usize,
    full: bool,
}

struct ReadLine {
    text: String,
    size: usize,
    truncated_from: Option<usize>,
}

impl ReadLine {
    fn new(line: &Line<'_>) -> Self {
        let text = String::from_utf8_lossy(line.prefix);
        let sample = &text[..text.floor_char_boundary(PAGE_BYTES)];
        let size = serde_json::to_string(sample).expect("serialize line").len() + 1;
        let truncated = sample.len() < text.len()
            || line.prefix.len() < line.original_bytes
            || size > PAGE_BYTES;
        let prefix = sample.floor_char_boundary(sample.len() * PAGE_BYTES / size.max(PAGE_BYTES));
        Self {
            text: sample[..prefix].to_owned(),
            size,
            truncated_from: truncated.then_some(line.original_bytes),
        }
    }
}

impl RangeLines {
    fn push(&mut self, line: &Rc<ReadLine>, budget: usize) {
        if !self.lines.is_empty() && self.bytes + line.size > budget {
            self.full = true;
            return;
        }
        self.lines.push(Rc::clone(line));
        self.bytes += line.size;
        self.full = line.truncated_from.is_some();
    }
}

pub(super) struct ReadScan {
    lines: Vec<RangeLines>,
}

impl ReadScan {
    pub fn scan(
        input: TextInput<'_>,
        ranges: &[ReadRange],
        position: &Cursor,
        budget: usize,
    ) -> Result<Scan<Self>> {
        let mut lines: Vec<_> = ranges.iter().map(|_| RangeLines::default()).collect();
        // Until the digest is known, a range's expected revision may fail.
        // Bound each candidate prefix by the remaining page bytes and only
        // consider as many ranges as the remaining item slots.
        let ends = ranges.iter().map(|range| range.end_line).max().unwrap_or(0);
        // Allow a UTF-8 scalar starting before the display boundary to finish.
        let scan = scan_lines(input, PAGE_BYTES + 3, |line| {
            let mut candidate = None;
            for (index, (range, candidates)) in ranges.iter().zip(&mut lines).enumerate() {
                let start = if index == 0 {
                    position.item.max(range.start_line)
                } else {
                    range.start_line
                };
                if !candidates.full && start > 0 && (start..=range.end_line).contains(&line.number)
                {
                    candidates.push(
                        candidate.get_or_insert_with(|| Rc::new(ReadLine::new(&line))),
                        budget,
                    );
                }
            }
            line.number < ends && lines.iter().any(|range| !range.full)
        });
        Ok(scan?.map(|()| Self { lines }))
    }

    pub fn item(
        &self,
        index: usize,
        info: &TextInfo,
        range: &ReadRange,
        position: &Cursor,
        item: &mut Value,
        available: usize,
    ) -> Result<Option<usize>> {
        ensure!(
            position
                .content_revision
                .as_ref()
                .is_none_or(|prior| prior == &info.revision),
            validation("Content revision mismatch; restart from first page")
        );
        item["revision"] = json!(info.revision);
        item["total_lines"] = json!(info.total_lines);
        item["invalid_utf8"] = json!(info.invalid_utf8);
        if range
            .expected_revision
            .as_ref()
            .is_some_and(|expected| expected != &info.revision)
        {
            item["status"] = json!("revision_mismatch");
            return Ok(None);
        }
        if info.total_lines == 0 {
            item["status"] = json!("empty");
            item["lines"] = json!([]);
            return Ok(None);
        }
        if range.start_line > info.total_lines {
            item["status"] = json!("range_out_of_bounds");
            return Ok(None);
        }
        let end = range.end_line.min(info.total_lines);
        ensure!(
            position.item == 0 || (range.start_line..=end).contains(&position.item),
            validation("Cursor outside requested range")
        );
        let start = position.item.max(range.start_line);
        let mut lines = Vec::new();
        let mut bytes = 0;
        for line in &self.lines[index].lines {
            if !lines.is_empty() && bytes + line.size > available {
                break;
            }
            if let Some(original_bytes) = line.truncated_from {
                item["line_truncated"] = json!(true);
                item["original_line_bytes"] = json!(original_bytes);
            }
            bytes += line.size;
            lines.push(line.text.as_str());
        }
        let next = start + lines.len();
        item["status"] = json!("text");
        item["actual_start_line"] = json!(start);
        item["actual_end_line"] = json!(next - 1);
        item["lines"] = json!(lines);
        Ok((next <= end).then_some(next))
    }
}

struct Excerpt {
    text: String,
    truncated: bool,
}

struct Hit {
    offset: usize,
    byte_in_line: usize,
    line: usize,
    column: usize,
    end_column: usize,
    matched: Excerpt,
}

pub(super) struct GrepScan {
    pub count: usize,
    hits: VecDeque<Hit>,
    context: VecDeque<Excerpt>,
    rows: Vec<(usize, usize, Value)>,
    context_lines: usize,
    resume_seen: bool,
}

impl Excerpt {
    fn new(text: &str, limit: usize) -> Self {
        let (text, truncated) = grep_excerpt(text, limit);
        Self {
            text: text.to_owned(),
            truncated,
        }
    }
}

impl GrepScan {
    pub fn scan(
        input: TextInput<'_>,
        regex: &regex::Regex,
        output: &Output,
        context_lines: usize,
        position: &Cursor,
        candidates: usize,
    ) -> Result<Scan<Self>> {
        let mut result = Self {
            count: 0,
            hits: VecDeque::new(),
            context: VecDeque::new(),
            rows: Vec::new(),
            context_lines,
            resume_seen: position.match_byte.is_none(),
        };
        let scan = scan_lines(input, usize::MAX, |line| {
            let text = String::from_utf8_lossy(line.prefix);
            match output {
                Output::Files => {
                    result.count = usize::from(regex.is_match(&text));
                    result.count == 0
                }
                Output::Count => {
                    result.count += regex.find_iter(&text).count();
                    true
                }
                Output::Content => {
                    result.context.push_back(Excerpt::new(&text, 512));
                    let window = 2 * context_lines + 1;
                    if result.context.len() > window {
                        result.context.pop_front();
                    }
                    let first = line.number + 1 - result.context.len();
                    if line.offset >= position.item
                        && result.rows.len() + result.hits.len() < candidates
                    {
                        let start = if line.offset == position.item {
                            position.match_byte.unwrap_or(0)
                        } else {
                            0
                        };
                        if line.offset == position.item {
                            result.resume_seen = text.is_char_boundary(start);
                        }
                        if result.resume_seen {
                            let mut previous = 0;
                            let mut column = 1;
                            for found in grep_matches_from(regex, &text, start) {
                                column += text[previous..found.start()].chars().count();
                                let end_column = column + found.as_str().chars().count();
                                result.hits.push_back(Hit {
                                    offset: line.offset,
                                    byte_in_line: found.start(),
                                    line: line.number,
                                    column,
                                    end_column,
                                    matched: Excerpt::new(found.as_str(), 1024),
                                });
                                previous = found.end();
                                column = end_column;
                                if result.rows.len() + result.hits.len() == candidates {
                                    break;
                                }
                            }
                        }
                    }
                    result.flush(
                        first,
                        line.number,
                        line.number.saturating_sub(context_lines),
                    );
                    result.rows.len() < candidates
                }
            }
        })?;
        Ok(scan.map(|()| result))
    }

    fn flush(&mut self, first: usize, last: usize, through: usize) {
        while self.hits.front().is_some_and(|hit| hit.line <= through) {
            let hit = self.hits.pop_front().unwrap();
            let start = hit.line.saturating_sub(self.context_lines).max(1);
            let end = (hit.line + self.context_lines).min(last);
            let excerpts = self.context.range(start - first..=end - first);
            let truncated = excerpts.clone().any(|excerpt| excerpt.truncated);
            let context: Vec<_> = excerpts.map(|excerpt| &excerpt.text).collect();
            self.rows.push((
                hit.offset,
                hit.byte_in_line,
                json!({
                    "line":hit.line,"column":hit.column,"end_column_exclusive":hit.end_column,
                    "matched":hit.matched.text,"matched_truncated":hit.matched.truncated,
                    "context_start_line":start,"context":context,"context_truncated":truncated,
                }),
            ));
        }
    }

    pub fn emit(
        mut self,
        info: &TextInfo,
        path: &str,
        cursor: &mut Cursor,
        page: &mut Page,
        items: &mut Vec<Value>,
        limit: usize,
    ) -> Result<(usize, Option<&'static str>)> {
        ensure!(
            self.resume_seen,
            validation("Cursor outside Unicode boundary")
        );
        ensure!(
            cursor
                .content_revision
                .as_ref()
                .is_none_or(|prior| prior == &info.revision),
            validation("Content revision mismatch; restart from first page")
        );
        if !self.hits.is_empty() {
            self.flush(
                info.total_lines + 1 - self.context.len(),
                info.total_lines,
                info.total_lines,
            );
        }
        let mut visited = 0;
        for (offset, byte_in_line, mut row) in self.rows {
            visited += 1;
            let stop = if items.len() >= limit {
                Some("item_limit")
            } else {
                row["path"] = json!(path);
                row["revision"] = json!(info.revision);
                row["invalid_utf8"] = json!(info.invalid_utf8);
                (!page.push(row, items)).then_some("output_byte_limit")
            };
            if stop.is_some() {
                cursor.item = offset;
                cursor.match_byte = Some(byte_in_line);
                cursor.content_revision = Some(info.revision.clone());
                return Ok((visited, stop));
            }
        }
        Ok((visited, None))
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Seek, Write};

    use super::*;

    #[test]
    fn logical_lines_preserve_crlf_and_lossy_text_across_small_reads() {
        let raw = b"ab\r\n\xe7\x8c\xab\xe2\x82X\r\nlast\r";
        let expected = String::from_utf8_lossy(raw);
        for capacity in 1..=raw.len() {
            let mut file = tempfile::tempfile().unwrap();
            file.write_all(raw).unwrap();
            file.rewind().unwrap();
            let input = TextInput::File(BufReader::with_capacity(capacity, file));
            let mut lines = Vec::new();
            let scan = scan_lines(input, usize::MAX, |line| {
                assert_eq!(line.original_bytes, line.prefix.len());
                lines.push(String::from_utf8_lossy(line.prefix).into_owned());
                true
            })
            .unwrap();
            assert_eq!(scan.bytes, raw.len());
            let (info, ()) = scan.text.unwrap();
            assert_eq!(info.total_lines, 3);
            assert!(info.invalid_utf8);
            assert_eq!(info.revision, super::super::hash(raw));
            assert_eq!(
                lines,
                expected.lines().collect::<Vec<_>>(),
                "capacity {capacity}"
            );
        }
    }
}
