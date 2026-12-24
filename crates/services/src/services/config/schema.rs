use std::str::FromStr;

use executors::{executors::BaseCodingAgent, profile::ExecutorProfileId};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use strum_macros::EnumString;
use ts_rs::TS;

use super::EditorConfig;

#[derive(Debug, Clone, Serialize, Deserialize, TS, EnumString)]
#[ts(use_ts_enum)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[strum(serialize_all = "SCREAMING_SNAKE_CASE")]
pub enum ThemeMode {
    Light,
    Dark,
    System,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, TS, PartialEq, Eq)]
pub enum SendMessageShortcut {
    #[default]
    ModifierEnter,
    Enter,
}

/// Colour theme used while the resolved appearance (ThemeMode) is light.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS, EnumString)]
#[ts(use_ts_enum)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[strum(serialize_all = "SCREAMING_SNAKE_CASE")]
pub enum LightColorTheme {
    #[default]
    Standard,
    Paper,
    Linen,
}

/// Colour theme used while the resolved appearance (ThemeMode) is dark.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS, EnumString)]
#[ts(use_ts_enum)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[strum(serialize_all = "SCREAMING_SNAKE_CASE")]
pub enum DarkColorTheme {
    #[default]
    Standard,
    Navy,
    Indigo,
}

#[derive(Clone, Debug, Serialize, Deserialize, TS)]
pub struct GitHubConfig {
    pub pat: Option<String>,
    pub oauth_token: Option<String>,
    pub default_pr_base: Option<String>,
}

fn default_git_branch_prefix() -> String {
    "vk".to_string()
}

fn default_pr_auto_description_enabled() -> bool {
    true
}

fn default_hidden_agents() -> Vec<BaseCodingAgent> {
    vec![
        #[cfg(feature = "qa-mode")]
        BaseCodingAgent::QaMock,
    ]
}

/// Colour themes are cosmetic: an unknown or malformed value (for example one
/// written by a newer build) falls back to Standard instead of invalidating
/// the whole config and resetting unrelated settings.
fn deserialize_color_theme<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: FromStr + Default,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(value
        .as_str()
        .and_then(|value| value.parse().ok())
        .unwrap_or_default())
}

fn default_language() -> String {
    "BROWSER".into()
}

fn read_language(value: &Value) -> String {
    let tag = match value.as_str() {
        Some("EN") => "en",
        Some("JA") => "ja",
        Some("FR") => "fr",
        Some("ES") => "es",
        Some("KO") => "ko",
        Some("ZH_HANS") => "zh-Hans",
        Some("ZH_HANT") => "zh-Hant",
        Some(tag) => tag,
        None => return default_language(),
    };
    // Leave locale interpretation and canonicalisation to Intl on the client.
    if tag.len() <= 255
        && tag
            .split(['-', '_'])
            .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_alphanumeric()))
        && tag.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
    {
        tag.into()
    } else {
        default_language()
    }
}

fn deserialize_language<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    Value::deserialize(deserializer).map(|value| read_language(&value))
}

#[derive(Clone, Debug, Serialize, Deserialize, TS)]
pub struct Config {
    pub config_version: String,
    pub theme: ThemeMode,
    /// Instance-wide colour theme for the light appearance.
    #[serde(default, deserialize_with = "deserialize_color_theme")]
    pub light_color_theme: LightColorTheme,
    /// Instance-wide colour theme for the dark appearance.
    #[serde(default, deserialize_with = "deserialize_color_theme")]
    pub dark_color_theme: DarkColorTheme,
    pub executor_profile: ExecutorProfileId,
    pub disclaimer_acknowledged: bool,
    pub onboarding_acknowledged: bool,
    pub editor: EditorConfig,
    pub github: GitHubConfig,
    pub workspace_dir: Option<String>,
    #[serde(
        default = "default_language",
        deserialize_with = "deserialize_language"
    )]
    #[ts(as = "String")]
    pub language: String,
    #[serde(default = "default_git_branch_prefix")]
    pub git_branch_prefix: String,
    #[serde(default = "default_pr_auto_description_enabled")]
    pub pr_auto_description_enabled: bool,
    #[serde(default)]
    pub pr_auto_description_prompt: Option<String>,
    /// Include semantic intent in normal LVK-created source commits (shared through Git).
    #[serde(default)]
    pub manifest_in_commit_body: bool,
    /// Archive adopted saved Issue bodies in Auto-merge candidates; shared through Git.
    #[serde(default)]
    pub issue_archive_enabled: bool,
    #[serde(default)]
    pub send_message_shortcut: SendMessageShortcut,
    #[serde(default = "default_hidden_agents")]
    pub hidden_agents: Vec<BaseCodingAgent>,
}

impl Config {
    pub const VERSION: &str = "v10";
}

impl Default for Config {
    fn default() -> Self {
        Self {
            config_version: Self::VERSION.into(),
            theme: ThemeMode::System,
            light_color_theme: LightColorTheme::default(),
            dark_color_theme: DarkColorTheme::default(),
            executor_profile: ExecutorProfileId::new(BaseCodingAgent::ClaudeCode),
            disclaimer_acknowledged: false,
            onboarding_acknowledged: false,
            editor: EditorConfig::default(),
            github: GitHubConfig {
                pat: None,
                oauth_token: None,
                default_pr_base: Some("main".into()),
            },
            workspace_dir: None,
            language: default_language(),
            git_branch_prefix: default_git_branch_prefix(),
            pr_auto_description_enabled: true,
            pr_auto_description_prompt: None,
            manifest_in_commit_body: false,
            issue_archive_enabled: false,
            send_message_shortcut: SendMessageShortcut::default(),
            hidden_agents: default_hidden_agents(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn language_is_field_local() {
        let fixture = serde_json::to_value(Config::default()).unwrap();
        for (language, expected) in [
            (None, "BROWSER"),
            (Some(42.into()), "BROWSER"),
            (Some(Value::Null), "BROWSER"),
            (Some(serde_json::json!({"tag": "ja"})), "BROWSER"),
            (Some("".into()), "BROWSER"),
            (Some("ja 日本語".into()), "BROWSER"),
            (Some("ja--JP".into()), "BROWSER"),
            (Some("ja__JP".into()), "BROWSER"),
            (Some("a".repeat(256).into()), "BROWSER"),
            (Some("pt-BR".into()), "pt-BR"),
            (Some("PT-br".into()), "PT-br"),
            (Some("PT_br".into()), "PT_br"),
            (Some("a".into()), "a"),
            (Some("ZH_HANT".into()), "zh-Hant"),
        ] {
            let mut value = fixture.clone();
            value["workspace_dir"] = "/kept".into();
            if let Some(language) = language {
                value["language"] = language;
            } else {
                value.as_object_mut().unwrap().remove("language");
            }

            let loaded = serde_json::from_value::<Config>(value).unwrap();
            assert_eq!(loaded.language, expected, "{}", fixture["config_version"]);
            assert_eq!(loaded.workspace_dir.as_deref(), Some("/kept"));
        }
    }
    #[test]
    fn issue_archive_defaults_off_and_round_trips() {
        assert!(!Config::default().issue_archive_enabled);
        let mut old = serde_json::to_value(Config::default()).unwrap();
        old.as_object_mut().unwrap().remove("issue_archive_enabled");
        assert!(
            !serde_json::from_value::<Config>(old.clone())
                .unwrap()
                .issue_archive_enabled
        );
        old["issue_archive_enabled"] = serde_json::json!(true);
        assert!(
            serde_json::from_value::<Config>(old.clone())
                .unwrap()
                .issue_archive_enabled
        );
    }

    #[test]
    fn unknown_color_theme_falls_back_without_resetting_other_settings() {
        let mut value = serde_json::to_value(Config::default()).unwrap();
        value["theme"] = serde_json::json!("LIGHT");
        value["light_color_theme"] = serde_json::json!("FUTURE_SEPIA");
        value["dark_color_theme"] = serde_json::json!(42);
        value["git_branch_prefix"] = serde_json::json!("retained");
        let config = serde_json::from_value::<Config>(value).unwrap();
        assert!(matches!(config.theme, ThemeMode::Light));
        assert_eq!(config.light_color_theme, LightColorTheme::Standard);
        assert_eq!(config.dark_color_theme, DarkColorTheme::Standard);
        assert_eq!(config.git_branch_prefix, "retained");
    }

    #[test]
    fn default_config_hides_non_primary_agents() {
        let hidden_agents = Config::default().hidden_agents;

        assert!(!hidden_agents.contains(&BaseCodingAgent::ClaudeCode));
        assert!(!hidden_agents.contains(&BaseCodingAgent::Codex));
        #[cfg(feature = "qa-mode")]
        assert_eq!(hidden_agents, vec![BaseCodingAgent::QaMock]);
        #[cfg(not(feature = "qa-mode"))]
        assert!(hidden_agents.is_empty());
    }

    #[test]
    fn missing_hidden_agents_uses_default_hidden_agents() {
        let mut raw_config = serde_json::to_value(Config::default()).unwrap();
        raw_config.as_object_mut().unwrap().remove("hidden_agents");

        let config: Config = serde_json::from_value(raw_config).unwrap();

        assert_eq!(config.hidden_agents, default_hidden_agents());
    }
}
