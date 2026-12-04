//! Side-effect-free startup probe for copied developer bundles.
use std::collections::BTreeMap;

use anyhow::{Result, ensure};
use serde_json::{Value, json};

#[cfg(any(not(debug_assertions), feature = "developer-runtime"))]
fn collect_frontend(assets: &mut BTreeMap<String, String>) -> Result<()> {
    use std::borrow::Cow;

    use sha2::{Digest, Sha256};

    use crate::routes::frontend::Assets;

    for name in Assets::iter() {
        let file = Assets::get(&name).ok_or_else(|| anyhow::anyhow!("Missing payload"))?;
        ensure!(
            matches!(file.data, Cow::Borrowed(_)),
            "Payload reads source files"
        );
        assets.insert(
            format!("frontend/{name}"),
            format!("{:x}", Sha256::digest(&file.data)),
        );
    }
    Ok(())
}

#[cfg(all(debug_assertions, not(feature = "developer-runtime")))]
fn collect_frontend(_: &mut BTreeMap<String, String>) -> Result<()> {
    anyhow::bail!("Payload reads source files");
}

pub fn inspect() -> Result<Value> {
    let mut assets = BTreeMap::new();
    collect_frontend(&mut assets)?;
    ensure!(
        assets.contains_key("frontend/index.html"),
        "Missing frontend entry"
    );
    Ok(json!({
        "embedded": true,
        "assets": assets,
        "revision": env!("LVK_BUILD_REVISION"),
        "external_frontend": cfg!(feature = "developer-runtime"),
        "issue_embedding": crate::issue_embedding::packaged_files()?,
    }))
}
