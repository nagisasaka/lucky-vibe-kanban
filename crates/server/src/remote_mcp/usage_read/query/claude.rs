use executors::runtime::NativeAuditChannel;
use serde_json::Value;

use super::page::KnownTokens;

#[derive(Default)]
pub(super) struct ClaudeScan {
    result: Option<KnownTokens>,
    multiple_results: bool,
}

impl ClaudeScan {
    pub(super) fn observe(&mut self, channel: &NativeAuditChannel, bytes: &[u8]) {
        if *channel != NativeAuditChannel::Stdout {
            return;
        }
        let Ok(value) = serde_json::from_slice::<Value>(bytes) else {
            return;
        };
        if value["type"] == "result"
            && value["subtype"] == "success"
            && value["is_error"]
                .as_bool()
                .or_else(|| value["isError"].as_bool())
                == Some(false)
        {
            // In streaming input mode, usage covers this turn's parent.
            // modelUsage can include restored Session usage.
            // https://code.claude.com/docs/en/agent-sdk/cost-tracking
            self.multiple_results |= self.result.replace(turn_tokens(&value["usage"])).is_some();
        }
    }

    pub(super) fn known(self) -> Option<KnownTokens> {
        self.result
            .filter(|_| !self.multiple_results)
            .and_then(KnownTokens::present)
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
