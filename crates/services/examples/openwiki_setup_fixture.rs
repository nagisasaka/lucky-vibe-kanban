//! Model-free production preparation and projection for the disposable host fixture.
use std::path::PathBuf;

use anyhow::{bail, ensure};
use services::services::openwiki::{management, setup};

fn main() -> anyhow::Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    ensure!(
        args.len() == 3,
        "Expected operation, fixture root, source commit"
    );
    let root = PathBuf::from(&args[1]).canonicalize()?;
    let temp = std::env::temp_dir().canonicalize()?;
    ensure!(
        root.parent() == Some(temp.as_path())
            && root
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("lvk-openwiki-host-")),
        "This driver only operates on disposable OpenWiki smoke fixtures"
    );
    let source = &args[2];
    match args[0].as_str() {
        "prepare" => {
            let file = std::env::var_os("OPENWIKI_FIXTURE_INSTRUCTIONS")
                .map(PathBuf::from)
                .unwrap_or_else(|| root.join(management::INSTRUCTIONS));
            setup::prepare(&root, &std::fs::read_to_string(file)?)?;
        }
        "remove-generated" => {
            management::remove_generated(&root, source)?;
        }
        "project" => {
            let result = git::GitService::new().project_wiki_commit(
                &root,
                source,
                None,
                "Fixture Wiki publication",
            )?;
            println!("{result}");
        }
        _ => bail!("Unsupported fixture operation"),
    }
    Ok(())
}
