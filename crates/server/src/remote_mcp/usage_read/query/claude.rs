use std::collections::BTreeMap;

use executors::runtime::{CLAUDE_FRESH_SESSION_AUDIT_KEY, NativeAuditChannel, NativeAuditFrame};
use serde_json::Value;

use super::{TRACKING_BYTES, page::KnownTokens, safe_id, valid_id};

#[derive(Default)]
pub(super) struct ClaudeScan {
    initial_request: bool,
    saw_stdout: bool,
    fresh_launch: bool,
    session: Option<String>,
    result: Option<ClaudeUsage>,
    ambiguous: bool,
}

impl ClaudeScan {
    pub(super) fn observe(&mut self, frame: &NativeAuditFrame, bytes: &[u8]) {
        match frame.channel {
            NativeAuditChannel::NativeInput if !self.saw_stdout => {
                self.initial_request = serde_json::from_slice::<Value>(bytes).is_ok_and(|value| {
                    value["intent"] == "initial"
                        && value.get("provider_session").is_some_and(Value::is_null)
                });
                return;
            }
            NativeAuditChannel::Stdout => {
                if !self.saw_stdout {
                    self.saw_stdout = true;
                    self.fresh_launch = self.initial_request
                        && frame.metadata.as_ref().and_then(|metadata| {
                            metadata[CLAUDE_FRESH_SESSION_AUDIT_KEY].as_bool()
                        }) == Some(true);
                }
            }
            _ => return,
        }
        let Ok(value) = serde_json::from_slice::<Value>(bytes) else {
            return;
        };
        let session = safe_id(&value["session_id"]).or_else(|| safe_id(&value["sessionId"]));
        match value["type"].as_str() {
            Some("system") if value["subtype"] == "init" => {
                self.ambiguous |= session.is_none()
                    || self
                        .session
                        .as_deref()
                        .is_some_and(|id| Some(id) != session);
                self.session = session.map(str::to_owned);
            }
            Some("result") => {
                self.ambiguous |= self.session.is_none()
                    || self.session.as_deref() != session
                    || value["subtype"] != "success"
                    || value["is_error"]
                        .as_bool()
                        .or_else(|| value["isError"].as_bool())
                        != Some(false);
                let result = ClaudeUsage::parse(&value);
                self.ambiguous |= self
                    .result
                    .as_ref()
                    .is_some_and(|previous| *previous != result);
                self.result = Some(result);
            }
            _ => {}
        }
    }

    pub(super) fn known(self) -> Option<ClaudeUsage> {
        if self.fresh_launch && !self.ambiguous {
            return self
                .result
                .filter(|usage| usage.parent.present().is_some() || usage.models_cover_parent());
        }
        None
    }
}

#[derive(PartialEq)]
pub(super) struct ClaudeUsage {
    pub(super) parent: KnownTokens,
    pub(super) models: BTreeMap<String, KnownTokens>,
}

impl ClaudeUsage {
    // The SDK's terminal usage covers the top-level loop. Model usage includes
    // subagents. Use either model totals or the top-level subtotal in the
    // overall sum, since adding both would count the top-level loop twice.
    // https://code.claude.com/docs/en/agent-sdk/cost-tracking
    fn parse(result: &Value) -> Self {
        let parent = Self::tokens(
            &result["usage"],
            [
                "input_tokens",
                "cache_creation_input_tokens",
                "cache_read_input_tokens",
                "output_tokens",
            ],
        );
        let mut models = BTreeMap::new();
        let mut bytes = 0;
        if let Some(entries) = result
            .get("modelUsage")
            .or_else(|| result.get("model_usage"))
            .and_then(|v| v.as_object())
        {
            for (model, value) in entries {
                let tokens = Self::tokens(
                    value,
                    [
                        "inputTokens",
                        "cacheCreationInputTokens",
                        "cacheReadInputTokens",
                        "outputTokens",
                    ],
                );
                bytes += model.len() + 128;
                if !valid_id(model)
                    || tokens.input.is_none()
                    || tokens.output.is_none()
                    || bytes > TRACKING_BYTES
                {
                    models.clear();
                    break;
                }
                models.insert(model.clone(), tokens);
            }
        }
        Self { parent, models }
    }

    fn tokens(value: &Value, [input, written, read, output]: [&str; 4]) -> KnownTokens {
        let cached = value[read].as_u64();
        let input = value[input].as_u64().and_then(|input| {
            input
                .checked_add(value[written].as_u64()?)?
                .checked_add(cached?)
        });
        KnownTokens {
            input,
            cached,
            output: value[output].as_u64(),
        }
    }

    pub(super) fn models_cover_parent(&self) -> bool {
        let mut total = KnownTokens::default();
        !self.models.is_empty()
            && self
                .models
                .values()
                .all(|tokens| total.add(*tokens).is_ok())
            && total.input >= self.parent.input
            && total.cached >= self.parent.cached
            && total.output >= self.parent.output
    }
}
