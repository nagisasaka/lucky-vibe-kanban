pub mod git_record_paths;
pub mod github_credentials;
pub mod instance;
use std::{env, sync::OnceLock};

use directories::ProjectDirs;

pub mod approvals;
pub mod assets;
pub mod auto_merge;
pub mod browser;
pub mod command_ext;
pub mod diff;
pub mod execution_logs;
pub mod http_headers;
pub mod issue_diff;
pub mod log_msg;
pub mod lvk_directory;
pub mod mcp_connection;
pub mod mcp_error;
pub mod mcp_request;
pub mod msg_store;
pub mod native_audit;
pub mod path;
pub mod port_file;
pub mod process;
pub mod reference_file;
pub mod response;
pub mod shell;
pub mod stream_lines;
pub mod text;

/// Cache for WSL2 detection result
static WSL2_CACHE: OnceLock<bool> = OnceLock::new();

/// Check if running in WSL2 (cached)
pub fn is_wsl2() -> bool {
    *WSL2_CACHE.get_or_init(|| {
        // Check for WSL environment variables
        if std::env::var("WSL_DISTRO_NAME").is_ok() || std::env::var("WSLENV").is_ok() {
            tracing::debug!("WSL2 detected via environment variables");
            return true;
        }

        // Check /proc/version for WSL2 signature
        if let Ok(version) = std::fs::read_to_string("/proc/version")
            && (version.contains("WSL2") || version.contains("microsoft"))
        {
            tracing::debug!("WSL2 detected via /proc/version");
            return true;
        }

        tracing::debug!("WSL2 not detected");
        false
    })
}

/// Legacy attachment cache location. Attachment ownership is managed separately.
pub fn cache_dir() -> std::path::PathBuf {
    let proj = if cfg!(debug_assertions) {
        ProjectDirs::from("ai", "bloop-dev", env!("CARGO_PKG_NAME"))
            .expect("OS didn't give us a home directory")
    } else {
        ProjectDirs::from("ai", "bloop", env!("CARGO_PKG_NAME"))
            .expect("OS didn't give us a home directory")
    };

    // ✔ macOS → ~/Library/Caches/MyApp
    // ✔ Linux → ~/.cache/myapp (respects XDG_CACHE_HOME)
    // ✔ Windows → %LOCALAPPDATA%\Example\MyApp
    proj.cache_dir().to_path_buf()
}

pub mod change_manifest;
pub mod repository_wiki;

pub mod shared_storage;
