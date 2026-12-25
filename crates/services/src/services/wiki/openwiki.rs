//! Read-only OpenWiki layout adapter for the existing Wiki Viewer.
//! No setup, configuration writes, Claims interpretation or OpenWiki execution.
use std::path::Path;

use git::GitService;

use super::*;

/// Read the same target commit used for generation status, even if the
/// registered checkout is dirty or has another branch checked out.
pub fn load_snapshot(repo_root: &Path, source: &str) -> Result<WikiSnapshot, WikiError> {
    let reader = GitService::new().snapshot(repo_root, source)?;
    let mut snapshot = WikiSnapshot {
        quality_warnings: None,
        exists: false,
        config: None,
        index: None,
        pages: Vec::new(),
    };
    let mut total_bytes = 0;
    for entry in reader.entries_under("openwiki")? {
        let relative = entry.path.as_str();
        if relative
            .split('/')
            .any(|part| part.starts_with('.') || part == "INSTRUCTIONS.md")
        {
            continue;
        }
        if !matches!(entry.mode, 0o100644 | 0o100755) {
            return Err(WikiError::UnsafePath(entry.path));
        }
        if !relative.ends_with(".md") {
            continue;
        }
        if snapshot.pages.len() + usize::from(snapshot.index.is_some()) >= MAX_PAGES {
            return Err(WikiError::InvalidLayout(
                "OpenWiki exceeds Viewer page limit (2000)".into(),
            ));
        }
        let bytes = reader
            .read_blob(&entry, MAX_PAGE_BYTES)?
            .ok_or_else(|| WikiError::UnsafePath(relative.into()))?;
        total_bytes += bytes.len();
        if total_bytes > 16 * 1024 * 1024 {
            return Err(WikiError::InvalidLayout(
                "OpenWiki exceeds Viewer total content limit (16 MiB)".into(),
            ));
        }
        let text = std::str::from_utf8(&bytes).map_err(|error| WikiError::InvalidPage {
            path: relative.into(),
            message: error.to_string(),
        })?;
        let page = parse_page(relative, text)?;
        snapshot.exists = true;
        if relative == "index.md" {
            snapshot.index = Some(page);
        } else {
            snapshot.pages.push(page);
        }
    }
    Ok(snapshot)
}

fn parse_page(path: &str, input: &str) -> Result<WikiPage, WikiError> {
    let text = input.replace("\r\n", "\n");
    let Some(rest) = text.strip_prefix("---\n") else {
        return Ok(WikiPage {
            path: path.into(),
            metadata: None,
            content: text,
        });
    };
    let invalid = |message: String| WikiError::InvalidPage {
        path: path.into(),
        message,
    };
    let end = rest
        .find("\n---\n")
        .ok_or_else(|| invalid("unterminated OpenWiki frontmatter".into()))?;
    let value: serde_yaml::Value =
        serde_yaml::from_str(&rest[..end]).map_err(|e| invalid(e.to_string()))?;
    if !value.is_mapping() {
        return Err(invalid("OpenWiki frontmatter must be a mapping".into()));
    }
    let string = |key: &str| value[key].as_str().unwrap_or_default().to_string();
    let strings = |key: &str| {
        value[key]
            .as_sequence()
            .map(|xs| {
                xs.iter()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    };
    let metadata = value["title"].as_str().map(|title| WikiPageMetadata {
        schema_version: 1,
        title: title.into(),
        summary: string("description"),
        language: string("language"),
        tags: strings("tags"),
        sources: strings("sources"),
        repos: Vec::new(),
        created: String::new(),
        updated: String::new(),
    });
    Ok(WikiPage {
        path: path.into(),
        metadata,
        content: rest[end + 5..].into(),
    })
}

#[cfg(test)]
mod tests {
    use std::{fs, process::Command};

    use super::*;

    fn commit(root: &Path) -> String {
        let git = |args: &[&str]| {
            let output = Command::new("git")
                .current_dir(root)
                .args(args)
                .output()
                .unwrap();
            assert!(output.status.success(), "{:?}", output);
            String::from_utf8(output.stdout).unwrap().trim().to_owned()
        };
        git(&["init", "-q"]);
        git(&["add", "-A"]);
        git(&[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.org",
            "commit",
            "--allow-empty",
            "-qm",
            "fixture",
        ]);
        git(&["rev-parse", "HEAD"])
    }

    #[test]
    fn reads_nested_okf_without_mutation() {
        let temp = tempfile::tempdir().unwrap();
        assert!(
            !load_snapshot(temp.path(), &commit(temp.path()))
                .unwrap()
                .exists
        );
        fs::create_dir_all(temp.path().join("openwiki/architecture")).unwrap();
        fs::create_dir_all(temp.path().join("openwiki/.claims")).unwrap();
        fs::write(temp.path().join("openwiki/.claims/hidden.md"), "private").unwrap();
        fs::write(temp.path().join("openwiki/INSTRUCTIONS.md"), "instructions").unwrap();
        fs::write(
            temp.path().join("openwiki/index.md"),
            "# Wiki\n[System](architecture/system.md)",
        )
        .unwrap();
        let page = "---\r\ntype: architecture\r\ntitle: 境界\r\ndescription: 根拠\r\ntags: [runtime]\r\nverified: [{by: openwiki/0.5.1, at: today}]\r\n---\r\n# 境界\r\n本文";
        let path = temp.path().join("openwiki/architecture/system.md");
        fs::write(&path, page).unwrap();
        let published = commit(temp.path());
        fs::write(temp.path().join("openwiki/index.md"), "unpublished").unwrap();
        fs::write(temp.path().join("openwiki/draft.md"), "draft").unwrap();
        let snapshot = load_snapshot(temp.path(), &published).unwrap();
        assert!(snapshot.index.unwrap().content.starts_with("# Wiki"));
        assert_eq!(snapshot.pages.len(), 1);
        assert_eq!(snapshot.pages[0].path, "architecture/system.md");
        assert_eq!(snapshot.pages[0].metadata.as_ref().unwrap().title, "境界");
        assert_eq!(snapshot.pages[0].metadata.as_ref().unwrap().summary, "根拠");
        assert!(snapshot.config.is_none());
        assert_eq!(fs::read_to_string(path).unwrap(), page);
        assert!(parse_page("bad.md", "---\nx: [\n---\nbody").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn invalid_names_only_affect_the_wiki_subtree() {
        use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

        use crate::services::openwiki::management::generated_paths;

        for name in [b"bad\\name.md".as_slice(), b"bad\xff.md"] {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path();
            let wiki = root.join("openwiki");
            fs::create_dir_all(wiki.join("nested")).unwrap();
            fs::write(wiki.join("index.md"), "# Published").unwrap();
            fs::write(wiki.join("INSTRUCTIONS.md"), "private").unwrap();
            let name = OsStr::from_bytes(name);
            fs::write(root.join(name), "outside").unwrap();
            let published = commit(root);
            fs::rename(root.join(name), wiki.join("nested").join(name)).unwrap();
            let invalid = commit(root);

            let snapshot = load_snapshot(root, &published).unwrap();
            assert_eq!(snapshot.index.unwrap().content, "# Published");
            assert_eq!(
                generated_paths(root, &published).unwrap(),
                ["openwiki/index.md"]
            );
            assert!(load_snapshot(root, &invalid).is_err());
            assert!(generated_paths(root, &invalid).is_err());
        }
    }

    #[cfg(unix)]
    #[test]
    fn rejects_external_or_dangling_wiki_and_nested_links() {
        let temp = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let wiki = temp.path().join("openwiki");
        std::os::unix::fs::symlink(other.path().join("missing"), &wiki).unwrap();
        assert!(load_snapshot(temp.path(), &commit(temp.path())).is_err());
        fs::remove_file(&wiki).unwrap();
        fs::create_dir(&wiki).unwrap();
        std::os::unix::fs::symlink(other.path(), wiki.join("nested")).unwrap();
        assert!(load_snapshot(temp.path(), &commit(temp.path())).is_err());
    }

    #[test]
    fn rejects_oversized_pages_instead_of_returning_a_partial_wiki() {
        let temp = tempfile::tempdir().unwrap();
        fs::create_dir(temp.path().join("openwiki")).unwrap();
        fs::write(temp.path().join("openwiki/index.md"), "# Index").unwrap();
        fs::write(
            temp.path().join("openwiki/large.md"),
            vec![b'a'; MAX_PAGE_BYTES + 1],
        )
        .unwrap();
        assert!(load_snapshot(temp.path(), &commit(temp.path())).is_err());
    }
}
