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
    pub fn notification_language(&self) -> UiLanguage {
        match self.language {
            UiLanguage::Ja => UiLanguage::Ja,
            UiLanguage::Browser if self.notification_browser_language.as_deref() == Some("ja") => {
                UiLanguage::Ja
            }
            _ => UiLanguage::En,
        }
    }

    pub fn capture_browser_notification_language(&mut self, hint: Option<&str>, previous: &Config) {
        self.notification_browser_language = hint
            .map(|hint| match hint.split(['-', '_']).next() {
                Some(base) if base.eq_ignore_ascii_case("ja") => "ja".to_string(),
                _ => "en".to_string(),
            })
            .or_else(|| previous.notification_browser_language.clone());
    }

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn issue_archive_defaults_off_and_round_trips() {
        assert!(!Config::default().issue_archive_enabled);
        let mut old = serde_json::to_value(Config::default()).unwrap();
        old.as_object_mut().unwrap().remove("issue_archive_enabled");
        assert!(!Config::from(old.to_string()).issue_archive_enabled);
        old["issue_archive_enabled"] = serde_json::json!(true);
        assert!(Config::from(old.to_string()).issue_archive_enabled);
    }

    #[test]
    fn notification_browser_hint_is_optional_persisted_and_never_overrides_explicit_language() {
        let original = Config::default();
        assert!(original.notification_browser_language.is_none());
        let mut next = original.clone();
        next.capture_browser_notification_language(Some("ja-JP"), &original);
        assert!(matches!(next.notification_language(), UiLanguage::Ja));
        let stored = serde_json::to_string(&next).unwrap();
        let reloaded: Config = serde_json::from_str(&stored).unwrap();
        assert_eq!(
            reloaded.notification_browser_language.as_deref(),
            Some("ja")
        );
        let mut old_client_save = original.clone();
        old_client_save.capture_browser_notification_language(None, &reloaded);
        assert!(matches!(
            old_client_save.notification_language(),
            UiLanguage::Ja
        ));
        next.language = UiLanguage::En;
        assert!(matches!(next.notification_language(), UiLanguage::En));
        next.language = UiLanguage::Fr;
        assert!(matches!(next.notification_language(), UiLanguage::En));
        next.language = UiLanguage::Browser;
        next.capture_browser_notification_language(Some("zh-TW"), &reloaded);
        assert!(matches!(next.notification_language(), UiLanguage::En));
        let mut legacy = serde_json::to_value(Config::default()).unwrap();
        legacy
            .as_object_mut()
            .unwrap()
            .remove("notification_browser_language");
        assert!(matches!(
            serde_json::from_value::<Config>(legacy)
                .unwrap()
                .notification_language(),
            UiLanguage::En
        ));
    }

    #[test]
    fn editor_migration_preserves_other_settings_and_explicit_empty() {
        for version in ["v9", "v8", "v7", "v6"] {
            let mut value = match version {
                "v6" => serde_json::to_value(super::super::v6::Config::default()),
                "v7" => serde_json::to_value(super::super::v7::Config::default()),
                "v8" => serde_json::to_value(v8::Config::default()),
                _ => serde_json::to_value(Config::default()),
            }
            .unwrap();
            value["git_branch_prefix"] = serde_json::json!("retained");
            value["workspace_dir"] = serde_json::json!("/custom/workspaces");
            value["editor"] = serde_json::json!({"editor_type":"FUTURE_IDE","custom_command":"never execute", "remote_ssh_host":"old"});
            let migrated = Config::from(value.to_string());
            // Verify the existing v6→v9 migration path and the current format.
            assert_eq!(
                migrated.workspace_dir.as_deref(),
                Some("/custom/workspaces"),
                "{version}"
            );
            assert!(migrated.editor.entries.is_none());
        }
        let mut value = serde_json::to_value(Config::default()).unwrap();
        value["editor"] = serde_json::json!({"entries":[]});
        value["git_branch_prefix"] = serde_json::json!("retained");
        let config = Config::from(value.to_string());
        assert_eq!(config.git_branch_prefix, "retained");
        assert!(config.editor.entries.unwrap().is_empty());
    }

    #[test]
    fn integration_preference_defaults_and_survives_restart() {
        let mut value = serde_json::to_value(Config::default()).unwrap();
        value
            .as_object_mut()
            .unwrap()
            .remove("integration_skip_validation");
        assert!(!Config::from(value.to_string()).integration_skip_validation);
        value["integration_skip_validation"] = serde_json::json!(true);
        let config = Config::from(value.to_string());
        assert!(Config::from(serde_json::to_string(&config).unwrap()).integration_skip_validation);
    }

    #[test]
    fn manifest_body_setting_defaults_off_and_survives_config_round_trip() {
        assert!(!Config::default().manifest_in_commit_body);
        let mut old = serde_json::to_value(Config::default()).unwrap();
        old.as_object_mut()
            .unwrap()
            .remove("manifest_in_commit_body");
        assert!(!Config::from(old.to_string()).manifest_in_commit_body);
        let enabled = Config {
            manifest_in_commit_body: true,
            ..Default::default()
        };
        assert!(Config::from(serde_json::to_string(&enabled).unwrap()).manifest_in_commit_body);
        assert!(
            !Config::from(serde_json::to_string(&v8::Config::default()).unwrap())
                .manifest_in_commit_body
        );
    }

    #[test]
    fn retired_cloud_fields_do_not_reset_local_settings() {
        let mut value = serde_json::to_value(Config::default()).unwrap();
        value["relay_enabled"] = serde_json::json!(true);
        value["host_nickname"] = serde_json::json!("old-host");
        value["remote_onboarding_acknowledged"] = serde_json::json!(true);
        value["git_branch_prefix"] = serde_json::json!("retained");
        value["commit_reminder_enabled"] = serde_json::json!(true);
        value["commit_reminder_prompt"] = serde_json::json!("old reminder");
        let config: Config = serde_json::from_value(value).unwrap();
        assert_eq!(config.git_branch_prefix, "retained");
        let saved = serde_json::to_value(config).unwrap();
        assert!(saved.get("commit_reminder_enabled").is_none());
        assert!(saved.get("commit_reminder_prompt").is_none());
        assert!(saved.get("relay_enabled").is_none());
        assert!(saved.get("host_nickname").is_none());
        let mut old = serde_json::to_value(v8::Config::default()).unwrap();
        old["git_branch_prefix"] = serde_json::json!("retained-v8");
        old["commit_reminder_enabled"] = serde_json::json!(true);
        old["commit_reminder_prompt"] = serde_json::json!("old reminder");
        let migrated = Config::from(old.to_string());
        assert_eq!(migrated.git_branch_prefix, "retained-v8");
        assert!(
            serde_json::to_value(migrated)
                .unwrap()
                .get("commit_reminder_enabled")
                .is_none()
        );
    }

    #[test]
    fn color_themes_default_to_standard_and_keep_the_theme_mode() {
        let config = Config::default();
        assert_eq!(config.light_color_theme, LightColorTheme::Standard);
        assert_eq!(config.dark_color_theme, DarkColorTheme::Standard);

        // A v9 config saved before colour themes existed keeps its mode.
        let mut legacy = serde_json::to_value(Config::default()).unwrap();
        let object = legacy.as_object_mut().unwrap();
        object.remove("light_color_theme");
        object.remove("dark_color_theme");
        legacy["theme"] = serde_json::json!("DARK");
        legacy["git_branch_prefix"] = serde_json::json!("retained");
        let migrated = Config::from(legacy.to_string());
        assert!(matches!(migrated.theme, ThemeMode::Dark));
        assert_eq!(migrated.light_color_theme, LightColorTheme::Standard);
        assert_eq!(migrated.dark_color_theme, DarkColorTheme::Standard);
        assert_eq!(migrated.git_branch_prefix, "retained");

        // Older config versions migrate to Standard and keep their mode.
        let mut v8 = serde_json::to_value(v8::Config::default()).unwrap();
        v8["theme"] = serde_json::json!("LIGHT");
        let migrated = Config::from(v8.to_string());
        assert!(matches!(migrated.theme, ThemeMode::Light));
        assert_eq!(migrated.light_color_theme, LightColorTheme::Standard);
        assert_eq!(migrated.dark_color_theme, DarkColorTheme::Standard);
    }

    #[test]
    fn color_themes_round_trip_independently() {
        let config = Config {
            theme: ThemeMode::System,
            light_color_theme: LightColorTheme::Linen,
            dark_color_theme: DarkColorTheme::Navy,
            ..Default::default()
        };
        let stored = serde_json::to_value(&config).unwrap();
        assert_eq!(stored["light_color_theme"], "LINEN");
        assert_eq!(stored["dark_color_theme"], "NAVY");
        let reloaded = Config::from(stored.to_string());
        assert!(matches!(reloaded.theme, ThemeMode::System));
        assert_eq!(reloaded.light_color_theme, LightColorTheme::Linen);
        assert_eq!(reloaded.dark_color_theme, DarkColorTheme::Navy);

        let mut changed = reloaded.clone();
        changed.dark_color_theme = DarkColorTheme::Indigo;
        let reloaded = Config::from(serde_json::to_string(&changed).unwrap());
        assert_eq!(reloaded.light_color_theme, LightColorTheme::Linen);
        assert_eq!(reloaded.dark_color_theme, DarkColorTheme::Indigo);
    }

    #[tokio::test]
    async fn color_themes_survive_file_save_and_reload() {
        use crate::services::config::{load_config_from_file, save_config_to_file};

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.json");
        for light in [
            LightColorTheme::Standard,
            LightColorTheme::Paper,
            LightColorTheme::Linen,
        ] {
            for dark in [
                DarkColorTheme::Standard,
                DarkColorTheme::Navy,
                DarkColorTheme::Indigo,
            ] {
                let config = Config {
                    theme: ThemeMode::System,
                    light_color_theme: light,
                    dark_color_theme: dark,
                    git_branch_prefix: "retained".into(),
                    ..Default::default()
                };
                save_config_to_file(&config, &path).await.unwrap();
                let reloaded = load_config_from_file(&path).await;
                assert!(matches!(reloaded.theme, ThemeMode::System));
                assert_eq!(reloaded.light_color_theme, light);
                assert_eq!(reloaded.dark_color_theme, dark);
                assert_eq!(reloaded.git_branch_prefix, "retained");
            }
        }
    }

    #[test]
    fn unknown_color_theme_falls_back_without_resetting_other_settings() {
        let mut value = serde_json::to_value(Config::default()).unwrap();
        value["theme"] = serde_json::json!("LIGHT");
        value["light_color_theme"] = serde_json::json!("FUTURE_SEPIA");
        value["dark_color_theme"] = serde_json::json!(42);
        value["git_branch_prefix"] = serde_json::json!("retained");
        let config = Config::from(value.to_string());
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
