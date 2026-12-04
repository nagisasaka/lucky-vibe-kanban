use std::str::FromStr;

use executors::{executors::BaseCodingAgent, profile::ExecutorProfileId};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use ts_rs::TS;

pub use super::v9::{
    DarkColorTheme, EditorConfig, GitHubConfig, LightColorTheme, NotificationConfig,
    SendMessageShortcut, ShowcaseState, SoundFile, ThemeMode,
};
use super::{v2, v3, v4, v5, v6, v9};
use crate::services::notification::text::NotificationLanguage;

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
    pub notifications: NotificationConfig,
    pub editor: EditorConfig,
    pub github: GitHubConfig,
    pub workspace_dir: Option<String>,
    #[serde(
        default = "default_language",
        deserialize_with = "deserialize_language"
    )]
    #[ts(as = "String")]
    pub language: String,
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
    pub const VERSION: &str = "v10";

    pub fn notification_language(&self) -> NotificationLanguage {
        let is_japanese = self
            .language
            .split(['-', '_'])
            .next()
            .is_some_and(|base| base.eq_ignore_ascii_case("ja"));
        if is_japanese
            || (self.language == "BROWSER"
                && self.notification_browser_language.as_deref() == Some("ja"))
        {
            NotificationLanguage::Ja
        } else {
            NotificationLanguage::En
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

    fn from_v9_config(old: v9::Config) -> Self {
        Self {
            config_version: Self::VERSION.into(),
            theme: old.theme,
            light_color_theme: old.light_color_theme,
            dark_color_theme: old.dark_color_theme,
            executor_profile: old.executor_profile,
            disclaimer_acknowledged: old.disclaimer_acknowledged,
            onboarding_acknowledged: old.onboarding_acknowledged,
            notifications: old.notifications,
            editor: old.editor,
            github: old.github,
            workspace_dir: old.workspace_dir,
            language: default_language(),
            notification_browser_language: old.notification_browser_language,
            git_branch_prefix: old.git_branch_prefix,
            showcases: old.showcases,
            pr_auto_description_enabled: old.pr_auto_description_enabled,
            pr_auto_description_prompt: old.pr_auto_description_prompt,
            manifest_in_commit_body: old.manifest_in_commit_body,
            issue_archive_enabled: old.issue_archive_enabled,
            send_message_shortcut: old.send_message_shortcut,
            hidden_agents: old.hidden_agents,
            integration_skip_validation: old.integration_skip_validation,
        }
    }
}

fn migrate_to_v6(mut raw: String, version: u8) -> anyhow::Result<String> {
    // The v7 reader expects a v6 schema. Bring earlier files up to that
    // schema with the existing historical conversions before calling v9.
    if version < 2 {
        raw = serde_json::to_string(&v2::Config::from_previous_version(&raw)?)?;
    }
    if version < 3 {
        raw = serde_json::to_string(&v3::Config::from_previous_version(&raw)?)?;
    }
    if version < 4 {
        raw = serde_json::to_string(&v4::Config::from_previous_version(&raw)?)?;
    }
    if version < 5 {
        raw = serde_json::to_string(&v5::Config::from_previous_version(&raw)?)?;
    }
    if version < 6 {
        raw = serde_json::to_string(&v6::Config::from_previous_version(&raw)?)?;
    }
    Ok(raw)
}

impl From<String> for Config {
    fn from(raw_config: String) -> Self {
        let Ok(Value::Object(mut fields)) = serde_json::from_str(&raw_config) else {
            tracing::warn!("Invalid config JSON, using default");
            return Self::default();
        };

        let version = fields.get("config_version").and_then(Value::as_str);
        if version == Some(Self::VERSION) {
            return serde_json::from_value(Value::Object(fields)).unwrap_or_else(|error| {
                tracing::warn!(%error, "Invalid v10 config, using default");
                Self::default()
            });
        }

        // v1 files predate config_version.
        let early_version = match version {
            None | Some("v1") => Some(1),
            Some("v2") => Some(2),
            Some("v3") => Some(3),
            Some("v4") => Some(4),
            Some("v5") => Some(5),
            _ => None,
        };

        // A historical enum cannot read new tags or malformed values. Pass a
        // safe value through the old migrations and restore this field separately.
        let language = fields
            .get("language")
            .map_or_else(default_language, read_language);
        fields.insert("language".into(), Value::String(default_language()));
        let mut raw = Value::Object(fields).to_string();
        if let Some(version) = early_version {
            raw = match migrate_to_v6(raw, version) {
                Ok(raw) => raw,
                Err(error) => {
                    tracing::warn!(%error, "Legacy config migration failed, using default");
                    return Self::default();
                }
            };
        }
        let mut config = Self::from_v9_config(v9::Config::from(raw));
        config.language = language;
        tracing::info!("Config upgraded to v10");
        config
    }
}

impl Default for Config {
    fn default() -> Self {
        Self::from_v9_config(v9::Config::default())
    }
}

#[cfg(test)]
mod tests {
    use super::{super::v8, *};

    #[tokio::test]
    async fn legacy_languages_migrate_and_survive_file_round_trips() {
        use crate::services::config::{load_config_from_file, save_config_to_file};

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        for (legacy, expected) in [
            ("BROWSER", "BROWSER"),
            ("EN", "en"),
            ("FR", "fr"),
            ("JA", "ja"),
            ("ES", "es"),
            ("KO", "ko"),
            ("ZH_HANS", "zh-Hans"),
            ("ZH_HANT", "zh-Hant"),
        ] {
            let mut old = serde_json::to_value(v9::Config::default()).unwrap();
            old["language"] = legacy.into();
            old["workspace_dir"] = "/kept".into();
            std::fs::write(&path, old.to_string()).unwrap();
            let migrated = load_config_from_file(&path).await;
            assert_eq!(migrated.config_version, Config::VERSION);
            assert_eq!(migrated.language, expected);
            assert_eq!(migrated.workspace_dir.as_deref(), Some("/kept"));
            save_config_to_file(&migrated, &path).await.unwrap();
            let reloaded = load_config_from_file(&path).await;
            assert_eq!(reloaded.language, expected);
            assert_eq!(reloaded.workspace_dir.as_deref(), Some("/kept"));
        }
    }

    #[test]
    fn malformed_or_future_languages_are_field_local_in_every_language_aware_version() {
        for fixture in [
            serde_json::to_value(super::super::v6::Config::default()).unwrap(),
            serde_json::to_value(super::super::v7::Config::default()).unwrap(),
            serde_json::to_value(v8::Config::default()).unwrap(),
            serde_json::to_value(v9::Config::default()).unwrap(),
            serde_json::to_value(Config::default()).unwrap(),
        ] {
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

                // The API uses serde deserialization directly for a v10 request.
                if value["config_version"] == Config::VERSION {
                    let api: Config = serde_json::from_value(value.clone()).unwrap();
                    assert_eq!(api.language, expected);
                    assert_eq!(api.workspace_dir.as_deref(), Some("/kept"));
                }
                let loaded = Config::from(value.to_string());
                assert_eq!(loaded.language, expected, "{}", fixture["config_version"]);
                assert_eq!(loaded.workspace_dir.as_deref(), Some("/kept"));
            }
        }
    }

    #[test]
    fn pre_v6_files_reach_v10_through_the_historical_conversions() {
        // The historic v5-to-v6 conversion may back up a profiles file, so
        // run it with its own asset directory even on a developer machine.
        const ISOLATED: &str = "LVK_TEST_PRE_V6_CONFIG_MIGRATION";
        if std::env::var_os(ISOLATED).is_none() {
            let instance = tempfile::tempdir().unwrap();
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "services::config::versions::v10::tests::pre_v6_files_reach_v10_through_the_historical_conversions",
                    "--nocapture",
                    "--test-threads=1",
                ])
                .env(ISOLATED, "1")
                .env("LVK_INSTANCE_DIR", instance.path())
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }

        let v1 = serde_json::json!({
            "theme": "dark",
            "executor": {"type": "claude"},
            "disclaimer_acknowledged": true,
            "onboarding_acknowledged": true,
            "github_login_acknowledged": false,
            "telemetry_acknowledged": false,
            "sound_alerts": true,
            "sound_file": "rooster",
            "push_notifications": false,
            "editor": {},
            "github": {},
        });
        let migrated = Config::from(v1.to_string());
        assert!(matches!(migrated.theme, ThemeMode::Dark));
        assert!(migrated.disclaimer_acknowledged);
        assert_eq!(migrated.language, "BROWSER");

        for mut fixture in [
            serde_json::to_value(v2::Config::default()).unwrap(),
            serde_json::to_value(v3::Config::default()).unwrap(),
            serde_json::to_value(v4::Config::default()).unwrap(),
            serde_json::to_value(v5::Config::default()).unwrap(),
        ] {
            fixture["workspace_dir"] = "/kept".into();
            fixture["language"] = serde_json::json!(false);
            let migrated = Config::from(fixture.to_string());
            assert_eq!(migrated.config_version, Config::VERSION);
            assert_eq!(migrated.workspace_dir.as_deref(), Some("/kept"));
            assert_eq!(migrated.language, "BROWSER");
        }
    }

    #[test]
    fn retiring_release_notes_preserves_config_from_v9_and_v10() {
        for mut fixture in [
            serde_json::to_value(v9::Config::default()).unwrap(),
            serde_json::to_value(Config::default()).unwrap(),
        ] {
            fixture["last_app_version"] = "0.1.0".into();
            fixture["show_release_notes"] = true.into();
            fixture["language"] = "ja".into();
            let config = Config::from(fixture.to_string());
            assert_eq!(config.language, "ja");
            let saved = serde_json::to_value(config).unwrap();
            assert!(saved.get("last_app_version").is_none());
            assert!(saved.get("show_release_notes").is_none());
        }
    }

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
        assert!(matches!(
            next.notification_language(),
            NotificationLanguage::Ja
        ));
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
            NotificationLanguage::Ja
        ));
        next.language = "en".into();
        assert!(matches!(
            next.notification_language(),
            NotificationLanguage::En
        ));
        next.language = "de".into();
        assert!(matches!(
            next.notification_language(),
            NotificationLanguage::En
        ));
        next.language = "BROWSER".into();
        next.capture_browser_notification_language(Some("zh-TW"), &reloaded);
        assert!(matches!(
            next.notification_language(),
            NotificationLanguage::En
        ));
        let mut legacy = serde_json::to_value(Config::default()).unwrap();
        legacy
            .as_object_mut()
            .unwrap()
            .remove("notification_browser_language");
        assert!(matches!(
            serde_json::from_value::<Config>(legacy)
                .unwrap()
                .notification_language(),
            NotificationLanguage::En
        ));
    }

    #[test]
    fn editor_migration_preserves_other_settings_and_explicit_empty() {
        for version in ["v10", "v9", "v8", "v7", "v6"] {
            let mut value = match version {
                "v6" => serde_json::to_value(super::super::v6::Config::default()),
                "v7" => serde_json::to_value(super::super::v7::Config::default()),
                "v8" => serde_json::to_value(v8::Config::default()),
                "v9" => serde_json::to_value(v9::Config::default()),
                _ => serde_json::to_value(Config::default()),
            }
            .unwrap();
            value["git_branch_prefix"] = serde_json::json!("retained");
            value["workspace_dir"] = serde_json::json!("/custom/workspaces");
            value["editor"] = serde_json::json!({"editor_type":"FUTURE_IDE","custom_command":"never execute", "remote_ssh_host":"old"});
            let migrated = Config::from(value.to_string());
            // Verify the existing v6→v10 migration path and the current format.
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
        let mut legacy = serde_json::to_value(v9::Config::default()).unwrap();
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
