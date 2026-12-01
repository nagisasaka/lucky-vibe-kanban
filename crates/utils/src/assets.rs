use rust_embed::RustEmbed;

pub fn asset_dir() -> std::path::PathBuf {
    let path = crate::instance::instance_dir().join("data");
    std::fs::create_dir_all(&path).expect("Failed to create asset directory");
    path
}

/// Resolve the configured data destination without creating directories.
pub fn asset_dir_path() -> std::io::Result<std::path::PathBuf> {
    Ok(crate::instance::instance_dir_read_only()?.join("data"))
}

pub fn config_path() -> std::path::PathBuf {
    asset_dir().join("config.json")
}

pub fn profiles_path() -> std::path::PathBuf {
    asset_dir().join("profiles.json")
}

#[derive(RustEmbed)]
#[folder = "../../assets/sounds"]
pub struct SoundAssets;

#[derive(RustEmbed)]
#[folder = "../../assets/scripts"]
pub struct ScriptAssets;
