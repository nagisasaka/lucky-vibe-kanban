use std::collections::BTreeMap;

use anyhow::{Context, ensure};
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use utils::mcp_error::Category;

use super::{Run, TRACKING_BYTES, Tokens, Uuid, errors};

pub(super) const PAGE_BYTES: usize = 128 * 1024;
// Reserve space for the bounded totals, status, cursor and array/map delimiters.
const PAGE_ENVELOPE_BYTES: usize = 1024;

#[derive(Clone, Copy, Default, PartialEq, Serialize)]
pub(super) struct KnownTokens {
    pub(super) input: Option<u64>,
    pub(super) cached: Option<u64>,
    pub(super) output: Option<u64>,
}

impl KnownTokens {
    pub(super) fn present(self) -> Option<Self> {
        (self.input.is_some() || self.cached.is_some() || self.output.is_some()).then_some(self)
    }

    pub(super) fn add(&mut self, rhs: Self) -> anyhow::Result<()> {
        fn sum(a: Option<u64>, b: Option<u64>) -> anyhow::Result<Option<u64>> {
            match (a, b) {
                (Some(a), Some(b)) => Ok(Some(a.checked_add(b).context("Token total overflow")?)),
                (a, b) => Ok(a.or(b)),
            }
        }
        self.input = sum(self.input, rhs.input)?;
        self.cached = sum(self.cached, rhs.cached)?;
        self.output = sum(self.output, rhs.output)?;
        Ok(())
    }
}

impl From<Tokens> for KnownTokens {
    fn from(tokens: Tokens) -> Self {
        Self {
            input: Some(tokens.input),
            cached: Some(tokens.cached),
            output: Some(tokens.output),
        }
    }
}

pub(super) fn invalid_cursor() -> anyhow::Error {
    errors::rejection_with_message(
        Category::Validation,
        "Invalid or stale usage cursor; restart without cursor",
    )
}

pub(super) struct Cursor {
    pub(super) selection: String,
    revision: String,
    pub(super) offset: usize,
}

impl Cursor {
    pub(super) fn parse(input: &str) -> anyhow::Result<Self> {
        ensure!(input.len() <= 160, invalid_cursor());
        let mut parts = input.split('.');
        let (Some("1"), Some(selection), Some(revision), Some(offset), None) = (
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
        ) else {
            return Err(invalid_cursor());
        };
        let offset = offset.parse().map_err(|_| invalid_cursor())?;
        ensure!(
            selection.len() == 64 && revision.len() == 64 && offset > 0,
            invalid_cursor()
        );
        Ok(Self {
            selection: selection.to_owned(),
            revision: revision.to_owned(),
            offset,
        })
    }
}

#[derive(Serialize)]
struct Missing<'a> {
    #[serde(flatten)]
    run: &'a Run,
    attempt_id: Option<Uuid>,
    reason: &'static str,
}

pub(super) struct Page {
    offset: usize,
    rows: usize,
    bytes: usize,
    revision: Sha256,
    streams: Vec<Value>,
    missing: Vec<Value>,
    models: BTreeMap<String, KnownTokens>,
    model_bytes: usize,
    model_page: BTreeMap<String, KnownTokens>,
    total: KnownTokens,
    pub(super) parent: KnownTokens,
    more: bool,
}

impl Page {
    pub(super) fn new(offset: usize) -> Self {
        Self {
            offset,
            rows: 0,
            bytes: PAGE_ENVELOPE_BYTES,
            revision: Sha256::new(),
            streams: Vec::new(),
            missing: Vec::new(),
            models: BTreeMap::new(),
            model_bytes: 0,
            model_page: BTreeMap::new(),
            total: KnownTokens::default(),
            parent: KnownTokens::default(),
            more: false,
        }
    }

    pub(super) fn count(
        &mut self,
        tokens: KnownTokens,
        parent: bool,
        model: Option<&str>,
    ) -> anyhow::Result<bool> {
        self.total.add(tokens)?;
        if parent {
            self.parent.add(tokens)?;
        }
        let model = model.unwrap_or("unknown");
        let mut tracked = true;
        if model != "unknown" && !self.models.contains_key(model) {
            let bytes = model.len() + 128;
            tracked = self.model_bytes + bytes <= TRACKING_BYTES;
            if tracked {
                self.model_bytes += bytes;
            }
        }
        let bucket = if tracked { model } else { "unknown" };
        self.models
            .entry(bucket.to_owned())
            .or_default()
            .add(tokens)?;
        Ok(tracked)
    }

    fn entry(&mut self, kind: u8, row: &impl Serialize) -> anyhow::Result<bool> {
        let bytes = serde_json::to_vec(row)?;
        self.revision.update([kind]);
        self.revision.update((bytes.len() as u64).to_be_bytes());
        self.revision.update(&bytes);
        self.rows += 1;
        if self.rows <= self.offset || self.more {
            return Ok(false);
        }
        let bytes = bytes.len() + 1;
        if self.bytes + bytes > PAGE_BYTES {
            self.more = true;
            return Ok(false);
        }
        self.bytes += bytes;
        Ok(true)
    }

    pub(super) fn stream(&mut self, run: &Run, row: Value) -> anyhow::Result<()> {
        #[derive(Serialize)]
        struct Detail<'a> {
            #[serde(flatten)]
            run: &'a Run,
            #[serde(flatten)]
            row: Value,
        }
        let row = Detail { run, row };
        if self.entry(0, &row)? {
            self.streams.push(serde_json::to_value(row)?);
        }
        Ok(())
    }

    pub(super) fn missing(
        &mut self,
        run: &Run,
        attempt_id: Option<Uuid>,
        reason: &'static str,
    ) -> anyhow::Result<()> {
        let row = Missing {
            run,
            attempt_id,
            reason,
        };
        if self.entry(1, &row)? {
            self.missing.push(serde_json::to_value(row)?);
        }
        Ok(())
    }

    pub(super) fn finish(
        mut self,
        selection: String,
        cursor: Option<Cursor>,
    ) -> anyhow::Result<Value> {
        for (model, tokens) in std::mem::take(&mut self.models) {
            // A one-entry object is at least as large as this entry in the final map.
            if self.entry(2, &BTreeMap::from([(&model, tokens)]))? {
                self.model_page.insert(model, tokens);
            }
        }
        self.revision
            .update(serde_json::to_vec(&(self.total, self.parent))?);
        let revision = format!("{:x}", self.revision.finalize());
        if let Some(cursor) = cursor {
            ensure!(
                cursor.revision == revision && cursor.offset < self.rows,
                invalid_cursor()
            );
        }
        let returned = self.streams.len() + self.missing.len() + self.model_page.len();
        ensure!(
            !self.more || returned > 0,
            "Usage page row exceeds the response byte budget"
        );
        let next = self
            .more
            .then(|| format!("1.{selection}.{revision}.{}", self.offset + returned));
        Ok(json!({
            "completeness":"partial",
            "reason":"Only usage supported by recorded evidence is included",
            "known_tokens":self.total.present(),"parent_known_tokens":self.parent.present(),
            "known_tokens_by_model":self.model_page,"streams":self.streams,"missing":self.missing,
            "has_more":self.more,"next_cursor":next
        }))
    }
}
