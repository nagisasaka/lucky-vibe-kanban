use std::{collections::HashMap, sync::LazyLock};

use rust_embed::RustEmbed;
use serde::Serialize;
use serde_json::Value;

const MAX_PAYLOAD_BYTES: usize = 3800;

#[derive(RustEmbed)]
#[folder = "../../packages/web-core/src/i18n/locales"]
struct Catalogs;

static TITLES: LazyLock<HashMap<String, Value>> = LazyLock::new(|| {
    Catalogs::iter()
        .filter_map(|file| {
            if !file.ends_with(".json") {
                return None;
            }
            let asset = Catalogs::get(&file)?;
            let mut catalog: Value = serde_json::from_slice(&asset.data).ok()?;
            let locale = catalog["locale"].as_str()?.to_owned();
            let titles = catalog.pointer_mut("/translations/common/webPush")?.take();
            titles.is_object().then_some((locale, titles))
        })
        .collect()
});

const TITLE_KEYS: &[&str] = &[
    "started",
    "succeeded",
    "failed",
    "cancelled",
    "input_requested",
    "async_questions",
    "approval_requested",
];

fn title<'a>(
    titles: &'a HashMap<String, Value>,
    event: &str,
    locale: Option<&str>,
) -> Option<&'a str> {
    if !TITLE_KEYS.contains(&event) {
        return None;
    }
    let lookup = |language: &str| {
        titles
            .get(language)?
            .get(event)?
            .as_str()
            .filter(|s| !s.trim().is_empty())
    };
    locale.and_then(lookup).or_else(|| lookup("en"))
}

#[derive(Serialize)]
struct Payload<'a> {
    title: &'static str,
    body: String,
    event: &'a str,
    event_title: &'a str,
    issue_line: String,
    url: &'a str,
    tag: String,
}

fn json_char_bytes(c: char) -> usize {
    match c {
        '"' | '\\' | '\n' | '\r' | '\t' | '\u{8}' | '\u{c}' => 2,
        '\u{0}'..='\u{1f}' => 6,
        _ => c.len_utf8(),
    }
}

pub(super) fn encode(
    event: &str,
    locale: Option<&str>,
    simple_id: &str,
    issue_title: &str,
    url: &str,
    logical_id: &[u8; 32],
) -> anyhow::Result<Vec<u8>> {
    let event_title = title(&TITLES, event, locale)
        .ok_or_else(|| anyhow::anyhow!("Web Push event title unavailable"))?;
    let tag_id = u128::from_be_bytes(logical_id[..16].try_into()?);
    let mut payload = Payload {
        title: "LVK",
        body: format!("{event_title} · {simple_id} "),
        event,
        event_title,
        issue_line: format!("{simple_id} "),
        url,
        tag: format!("lvk:{tag_id:039}"),
    };

    // Write the same prefix to both bodies. Account for JSON escaping and
    // preserve the event name, issue number and click target.
    let fixed = serde_json::to_vec(&payload)?.len();
    anyhow::ensure!(fixed <= MAX_PAYLOAD_BYTES, "Web Push payload cannot fit");
    let mut remaining = (MAX_PAYLOAD_BYTES - fixed) / 2;
    let mut end = 0;
    for c in issue_title.chars() {
        let bytes = json_char_bytes(c);
        if bytes > remaining {
            break;
        }
        remaining -= bytes;
        end += c.len_utf8();
    }
    payload.issue_line.push_str(&issue_title[..end]);
    payload.body.push_str(&issue_title[..end]);
    let encoded = serde_json::to_vec(&payload)?;
    anyhow::ensure!(
        encoded.len() <= MAX_PAYLOAD_BYTES,
        "Web Push payload cannot fit"
    );
    Ok(encoded)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalogs_supply_the_seven_titles_and_use_exact_locale_or_english() {
        let events = [
            ("started", "実行開始", "Run started"),
            ("succeeded", "実行完了", "Run completed"),
            ("failed", "実行失敗", "Run failed"),
            ("cancelled", "実行キャンセル", "Run cancelled"),
            ("input_requested", "回答待ち", "Answer required"),
            ("async_questions", "質問が届きました", "New question"),
            ("approval_requested", "承認待ち", "Approval required"),
        ];
        for (event, ja, en) in events {
            assert_eq!(title(&TITLES, event, Some("ja")), Some(ja));
            for locale in [None, Some("ja-JP"), Some("pt-BR"), Some("EN")] {
                assert_eq!(title(&TITLES, event, locale), Some(en));
            }
            for locale in ["es", "fr", "ko", "zh-Hans", "zh-Hant"] {
                assert!(
                    TITLES[locale][event]
                        .as_str()
                        .is_some_and(|s| !s.is_empty())
                );
            }
        }
        let partial = HashMap::from([
            (
                "en".to_owned(),
                serde_json::json!({"failed":"Run failed", "started":"Run started"}),
            ),
            ("pt".to_owned(), serde_json::json!({"failed":""})),
        ]);
        assert_eq!(title(&partial, "failed", Some("pt")), Some("Run failed"));
        assert_eq!(title(&partial, "started", Some("pt")), Some("Run started"));
        assert_eq!(title(&TITLES, "unknown", Some("ja")), None);
    }

    #[test]
    fn one_wire_payload_preserves_title_issue_link_and_numeric_tag() {
        let url = "/projects/ab/issues/cd/workspaces/ef?push_target=input%3Aa%3Ab";
        let bytes = encode(
            "input_requested",
            Some("ja"),
            "LOCAL-628",
            "原文",
            url,
            &[0; 32],
        )
        .unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            serde_json::json!({
                "title": "LVK",
                "body": "回答待ち · LOCAL-628 原文",
                "event": "input_requested",
                "event_title": "回答待ち",
                "issue_line": "LOCAL-628 原文",
                "url": url,
                "tag": format!("lvk:{:039}", 0)
            })
        );
        let different = encode(
            "input_requested",
            Some("ja"),
            "LOCAL-628",
            "原文",
            url,
            &[1; 32],
        )
        .unwrap();
        assert_ne!(bytes, different);
    }

    #[test]
    fn long_titles_share_a_single_utf8_prefix_and_fit_after_escaping() {
        let issue_title = "日\"\\\r\t\u{1f}\n🥝".repeat(1_000);
        let url = "/projects/ab/issues/cd/workspaces/ef?session_id=aa";
        let encoded = encode(
            "failed",
            Some("ja"),
            "LOCAL-628",
            &issue_title,
            url,
            &[255; 32],
        )
        .unwrap();
        assert!(encoded.len() <= MAX_PAYLOAD_BYTES);
        let json: Value = serde_json::from_slice(&encoded).unwrap();
        let issue_line = json["issue_line"].as_str().unwrap();
        let shortened = issue_line.strip_prefix("LOCAL-628 ").unwrap();
        assert!(!shortened.is_empty());
        assert!(shortened.len() < issue_title.len());
        assert!(issue_title.starts_with(shortened));
        assert_eq!(json["body"], format!("実行失敗 · {issue_line}"));
        assert_eq!(json["url"], url);
        assert!(
            encode(
                "failed",
                None,
                "LOCAL-628",
                "Issue",
                &"a".repeat(3800),
                &[0; 32]
            )
            .is_err()
        );
    }
}
