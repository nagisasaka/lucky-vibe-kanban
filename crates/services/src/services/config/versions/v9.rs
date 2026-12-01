use std::str::FromStr;

use anyhow::Error;
use executors::{executors::BaseCodingAgent, profile::ExecutorProfileId};
use serde::{Deserialize, Deserializer, Serialize};
use strum_macros::EnumString;
use ts_rs::TS;
pub use v8::{
    EditorConfig, NotificationConfig, SendMessageShortcut, ShowcaseState, SoundFile, ThemeMode,
    UiLanguage,
};

use crate::services::config::versions::v8;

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

#[derive(Clone, Debug, Serialize, Deserialize, TS)]
pub struct GitHubConfig {
    pub pat: Option<String>,
    pub oauth_token: Option<String>,
    pub default_pr_base: Option<String>,
}

impl From<v8::GitHubConfig> for GitHubConfig {
    fn from(old: v8::GitHubConfig) -> Self {
        Self {
            pat: old.pat,
            oauth_token: old.oauth_token,
            default_pr_base: old.default_pr_base,
        }
    }
}

impl Default for GitHubConfig {
    fn default() -> Self {
        Self::from(v8::GitHubConfig::default())
    }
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
    pub notifications: NotificationConfig,
    pub editor: EditorConfig,
    pub github: GitHubConfig,
    pub workspace_dir: Option<String>,
    pub last_app_version: Option<String>,
    pub show_release_notes: bool,
    #[serde(default)]
    pub language: UiLanguage,
    /// Last browser locale supplied with an explicit server-wide config save.
    /// This is a notification hint, not a user preference or UI language override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub notification_browser_language: Option<String>,
    #[serde(default = "default_git_branch_prefix")]
    pub git_branch_prefix: String,
    #[serde(default)]
    pub showcases: ShowcaseState,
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
    /// Default for new Auto-merge runs, including chat/MCP submissions.
    #[serde(default)]
    pub integration_skip_validation: bool,
}

impl Config {
    fn from_v8_config(old_config: v8::Config) -> Self {
        Self {
            config_version: "v9".to_string(),
            theme: old_config.theme,
            light_color_theme: LightColorTheme::default(),
            dark_color_theme: DarkColorTheme::default(),
            executor_profile: old_config.executor_profile,
            disclaimer_acknowledged: old_config.disclaimer_acknowledged,
            onboarding_acknowledged: old_config.onboarding_acknowledged,
            notifications: old_config.notifications,
            editor: old_config.editor,
            github: old_config.github.into(),
            workspace_dir: old_config.workspace_dir,
            last_app_version: old_config.last_app_version,
            show_release_notes: old_config.show_release_notes,
            language: old_config.language,
            notification_browser_language: None,
            git_branch_prefix: old_config.git_branch_prefix,
            showcases: old_config.showcases,
            pr_auto_description_enabled: old_config.pr_auto_description_enabled,
            pr_auto_description_prompt: old_config.pr_auto_description_prompt,
            manifest_in_commit_body: false,
            issue_archive_enabled: false,
            send_message_shortcut: old_config.send_message_shortcut,
            // Provider visibility is rebuilt from the V1 registry; removed
            // provider entries are intentionally not carried across config
            // versions.
            hidden_agents: default_hidden_agents(),
            integration_skip_validation: false,
        }
    }

    pub fn from_previous_version(raw_config: &str) -> Result<Self, Error> {
        let old_config = v8::Config::from(raw_config.to_string());
        Ok(Self::from_v8_config(old_config))
    }
}

impl From<String> for Config {
    fn from(raw_config: String) -> Self {
        if let Ok(config) = serde_json::from_str::<Config>(&raw_config)
            && config.config_version == "v9"
        {
            return config;
        }

        match Self::from_previous_version(&raw_config) {
            Ok(config) => {
                tracing::info!("Config upgraded to v9");
                config
            }
            Err(e) => {
                tracing::warn!("Config migration failed: {}, using default", e);
                Self::default()
            }
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            config_version: "v9".to_string(),
            theme: ThemeMode::System,
            light_color_theme: LightColorTheme::default(),
            dark_color_theme: DarkColorTheme::default(),
            executor_profile: ExecutorProfileId::new(BaseCodingAgent::ClaudeCode),
            disclaimer_acknowledged: false,
            onboarding_acknowledged: false,
            notifications: NotificationConfig::default(),
            editor: EditorConfig::default(),
            github: GitHubConfig::default(),
            workspace_dir: None,
            last_app_version: None,
            show_release_notes: false,
            language: UiLanguage::default(),
            notification_browser_language: None,
            git_branch_prefix: default_git_branch_prefix(),
            showcases: ShowcaseState::default(),
            pr_auto_description_enabled: true,
            pr_auto_description_prompt: None,
            manifest_in_commit_body: false,
            issue_archive_enabled: false,
            send_message_shortcut: SendMessageShortcut::default(),
            hidden_agents: default_hidden_agents(),
            integration_skip_validation: false,
        }
    }
}
