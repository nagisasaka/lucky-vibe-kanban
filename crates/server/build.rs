mod build_metadata;

use std::{fs, path::PathBuf};

fn main() {
    let workspace_root = PathBuf::from(
        std::env::var_os("CARGO_MANIFEST_DIR")
            .expect("Cargo must supply the build script manifest root"),
    )
    .join("../..");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=build_metadata.rs");
    for name in [
        "LVK_CARGO_CHECKOUT_ROOT",
        "LVK_BUILD_REVISION",
        "LVK_BUILD_KIND",
        "LVK_BUILD_RELEASE_TAG",
        "LVK_BUILD_DIRTY",
    ] {
        println!("cargo:rerun-if-env-changed={name}");
    }
    let metadata = build_metadata::resolve(&workspace_root, |key| std::env::var(key).ok());
    for (name, value) in [
        ("REVISION", metadata.revision),
        ("KIND", metadata.kind),
        ("RELEASE_TAG", metadata.release_tag),
        ("DIRTY", metadata.dirty),
    ] {
        println!("cargo:rustc-env=LVK_BUILD_{name}={value}");
    }
    let locales = workspace_root.join("packages/web-core/src/i18n/locales");
    println!("cargo:rerun-if-changed={}", locales.display());

    // Create packages/local-web/dist directory if it doesn't exist
    let dist_path = workspace_root.join("packages/local-web/dist");
    // Track additions/removals as well as edits to already embedded files.
    println!("cargo:rerun-if-changed={}", dist_path.display());
    if !dist_path.exists() {
        println!("cargo:warning=Creating dummy packages/local-web/dist directory for compilation");
        fs::create_dir_all(&dist_path).unwrap();

        fs::write(
            dist_path.join("index.html"),
            include_str!("frontend-placeholder.html"),
        )
        .unwrap();
    }
}
