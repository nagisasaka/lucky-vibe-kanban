use std::{
    fs,
    io::{self, Write},
    path::Path,
};

use serde::{Deserialize, Serialize};
use thiserror::Error;
use ts_rs::TS;
use uuid::Uuid;

pub mod editor;
mod schema;
pub use editor::{EditorConfig, EditorOpenError};
pub use schema::*;

pub const DEFAULT_PR_DESCRIPTION_PROMPT: &str =
    include_str!("../../../../../assets/instructions/pr/description.md");

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("config.json I/O failure: {0}")]
    Io(#[from] io::Error),
    #[error("Invalid config.json syntax at line {line}, column {column}")]
    Syntax { line: usize, column: usize },
    #[error("Missing or unsupported config.json schema (expected v10)")]
    Unsupported,
    #[error("Invalid v10 config.json field at line {line}, column {column}")]
    Invalid { line: usize, column: usize },
    #[error("Validation error: {0}")]
    ValidationError(String),
}

/// The revision is process-local and never part of config.json.
#[derive(Clone, Debug, Serialize, TS)]
pub struct ConfigSnapshot {
    pub config: Config,
    pub revision: Uuid,
}

impl ConfigSnapshot {
    pub fn new(config: Config) -> Self {
        Self {
            config,
            revision: Uuid::new_v4(),
        }
    }
}

pub fn load_config_from_file(path: &Path) -> Result<Option<Config>, ConfigError> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    // Serde errors can include input values. Only surface category and location.
    #[derive(Deserialize)]
    struct Header {
        config_version: String,
    }
    let header: Header = serde_json::from_slice(&bytes).map_err(|e| {
        if e.is_data() {
            ConfigError::Unsupported
        } else {
            ConfigError::Syntax {
                line: e.line(),
                column: e.column(),
            }
        }
    })?;
    if header.config_version != Config::VERSION {
        return Err(ConfigError::Unsupported);
    }
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|e| ConfigError::Invalid {
            line: e.line(),
            column: e.column(),
        })
}

pub fn save_config_to_file(config: &Config, path: &Path, create: bool) -> Result<(), ConfigError> {
    let mut file = tempfile::NamedTempFile::new_in(
        path.parent()
            .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?,
    )?;
    let bytes = serde_json::to_vec_pretty(config)
        .map_err(|_| io::Error::other("Cannot serialize config.json"))?;
    file.write_all(&bytes)?;
    file.as_file().sync_all()?;
    if create {
        file.persist_noclobber(path).map_err(|e| e.error)?;
    } else {
        file.persist(path).map_err(|e| e.error)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_absence_allows_creation_and_errors_never_echo_input() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        assert!(load_config_from_file(&path).unwrap().is_none());
        for raw in [
            &b"{\"canary\":"[..],
            b"\xff",
            b"null",
            b"{}",
            br#"{"config_version":"v9","theme":"canary"}"#,
            br#"{"config_version":"canary"}"#,
            br#"{"config_version":"v10","theme":"canary"}"#,
        ] {
            fs::write(&path, raw).unwrap();
            let error = load_config_from_file(&path).unwrap_err();
            assert!(!format!("{error:?} {error}").contains("canary"));
            assert!(save_config_to_file(&Config::default(), &path, true).is_err());
            assert_eq!(fs::read(&path).unwrap(), raw);
        }
    }

    #[test]
    fn existing_v10_keeps_user_values_and_retires_old_preferences() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        for mode in ["full", "skip"] {
            let mut data = serde_json::to_value(Config::default()).unwrap();
            data["integration_validation_mode"] = mode.into();
            data["showcases"] = serde_json::json!({"seen_features":["workspaces-guide"]});
            data["language"] = "JA".into();
            data["manifest_in_commit_body"] = true.into();
            data["editor"] =
                serde_json::json!({"entries":[{"name":"Fixed","uri_template":"custom:/fixed"}]});
            let original = data.to_string();
            fs::write(&path, &original).unwrap();
            let config = load_config_from_file(&path).unwrap().unwrap();
            assert_eq!(fs::read_to_string(&path).unwrap(), original);
            assert_eq!(config.language, "ja");
            assert!(config.manifest_in_commit_body);
            assert_eq!(config.editor.entries[0].uri_template, "custom:/fixed");
            save_config_to_file(&config, &path, false).unwrap();
            let saved: serde_json::Value =
                serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            for key in ["revision", "showcases", "integration_validation_mode"] {
                assert!(saved.get(key).is_none());
            }
            assert_eq!(saved, serde_json::to_value(&config).unwrap());
        }
    }
}
