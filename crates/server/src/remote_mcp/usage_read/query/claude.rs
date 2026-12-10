use executors::runtime::NativeAuditChannel;
use serde_json::Value;

use super::{page::KnownTokens, safe_id};

enum Launch {
    Initial,
    FollowUp(String),
}

#[derive(Default)]
pub(super) struct ClaudeScan {
    launch: Option<Launch>,
    saw_stdout: bool,
    session: Option<String>,
    result: Option<KnownTokens>,
    ambiguous: bool,
}

impl ClaudeScan {
    pub(super) fn observe(&mut self, channel: &NativeAuditChannel, bytes: &[u8]) {
        match channel {
            NativeAuditChannel::NativeInput if !self.saw_stdout => {
                self.launch = serde_json::from_slice::<Value>(bytes)
                    .ok()
                    .filter(|value| value["executor_config"]["executor"] == "CLAUDE_CODE")
                    .and_then(|value| {
                        match (value["intent"].as_str(), value.get("provider_session")) {
                            (Some("initial" | "review"), Some(Value::Null)) => {
                                Some(Launch::Initial)
                            }
                            (Some("follow_up" | "review"), Some(reference)) => {
                                safe_id(&reference["provider_session_id"])
                                    .map(|id| Launch::FollowUp(id.to_owned()))
                            }
                            _ => None,
                        }
                    });
                return;
            }
            NativeAuditChannel::Stdout => self.saw_stdout = true,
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
                // In streaming input mode, result.usage covers this turn's parent.
                // The model totals can include restored Session usage, and the
                // launch audit records the requested config, not effective args.
                // https://code.claude.com/docs/en/agent-sdk/cost-tracking
                let result = turn_tokens(&value["usage"]);
                self.ambiguous |= self
                    .result
                    .as_ref()
                    .is_some_and(|previous| *previous != result);
                self.result = Some(result);
            }
            _ => {}
        }
    }

    pub(super) fn known(self) -> Option<KnownTokens> {
        if self.ambiguous {
            return None;
        }
        match self.launch? {
            Launch::FollowUp(id) if self.session.as_deref() != Some(id.as_str()) => None,
            _ => self.result.and_then(KnownTokens::present),
        }
    }
}

fn turn_tokens(value: &Value) -> KnownTokens {
    let cached = value["cache_read_input_tokens"].as_u64();
    let input = value["input_tokens"].as_u64().and_then(|input| {
        input
            .checked_add(value["cache_creation_input_tokens"].as_u64()?)?
            .checked_add(cached?)
    });
    KnownTokens {
        input,
        cached,
        output: value["output_tokens"].as_u64(),
    }
}
