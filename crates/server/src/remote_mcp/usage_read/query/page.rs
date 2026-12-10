use std::collections::{BTreeMap, BTreeSet};

use anyhow::Context;
use serde::Serialize;
use serde_json::Value;

use super::{Run, TRACKING_BYTES, Tokens};

pub(super) const PAGE_BYTES: usize = 128 * 1024;
// JSON envelope, separators and the numeric cursor.
pub(super) const PAGE_ENVELOPE_BYTES: usize = 128;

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

#[derive(Default, Serialize)]
pub(super) struct RunUsage {
    known_tokens: Option<KnownTokens>,
    parent_known_tokens: Option<KnownTokens>,
    child_known_tokens: Option<KnownTokens>,
    known_tokens_by_model: BTreeMap<String, KnownTokens>,
    missing_reasons: BTreeSet<&'static str>,
    #[serde(skip)]
    model_bytes: usize,
}

impl RunUsage {
    pub(super) fn missing(&mut self, reason: &'static str) {
        self.missing_reasons.insert(reason);
    }

    pub(super) fn count(
        &mut self,
        tokens: KnownTokens,
        role: Option<&str>,
        model: Option<&str>,
    ) -> anyhow::Result<()> {
        self.known_tokens.get_or_insert_default().add(tokens)?;
        match role {
            Some("parent") => self
                .parent_known_tokens
                .get_or_insert_default()
                .add(tokens)?,
            Some("child") => self
                .child_known_tokens
                .get_or_insert_default()
                .add(tokens)?,
            _ => self.missing("thread_role_unverified"),
        }
        let mut bucket = model.unwrap_or("unknown");
        if bucket != "unknown" && !self.known_tokens_by_model.contains_key(bucket) {
            let bytes = bucket.len() + 128;
            if self.model_bytes + bytes <= TRACKING_BYTES {
                self.model_bytes += bytes;
            } else {
                bucket = "unknown";
                self.missing("model_breakdown_budget_exceeded");
            }
        }
        self.known_tokens_by_model
            .entry(bucket.to_owned())
            .or_default()
            .add(tokens)?;
        Ok(())
    }

    pub(super) fn row(mut self, run: &Run, budget: usize) -> anyhow::Result<(Value, usize)> {
        #[derive(Serialize)]
        struct Row<'a> {
            #[serde(flatten)]
            run: &'a Run,
            #[serde(flatten)]
            usage: &'a RunUsage,
        }

        let mut row = serde_json::to_value(Row { run, usage: &self })?;
        let mut bytes = serde_json::to_vec(&row)?.len();
        if bytes > budget {
            // A Run is indivisible. Keep its totals and report why the model
            // breakdown cannot fit even on a page of its own.
            self.known_tokens_by_model.clear();
            if let Some(total) = self.known_tokens {
                self.known_tokens_by_model
                    .insert("unknown".to_owned(), total);
            }
            self.missing("model_breakdown_budget_exceeded");
            row = serde_json::to_value(Row { run, usage: &self })?;
            bytes = serde_json::to_vec(&row)?.len();
        }
        Ok((row, bytes))
    }
}
