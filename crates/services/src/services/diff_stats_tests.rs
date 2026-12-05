use super::*;

#[test]
fn worktree_snapshot_normalizes_binary_and_preserves_unknown_text_counts() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path();
    let git = GitService::new();
    let cli = git::GitCli::new();
    cli.git(path, ["init", "-b", "main"]).unwrap();
    cli.git(path, ["config", "user.name", "Fixture"]).unwrap();
    cli.git(path, ["config", "user.email", "fixture@example.invalid"])
        .unwrap();
    std::fs::write(path.join("base.txt"), "base\n").unwrap();
    git.commit(path, "base").unwrap();
    let base = git.get_head_commit(path).unwrap();
    assert!(
        git.get_diffs_with_binary_flags(path, &base, None)
            .unwrap()
            .is_empty()
    );

    std::fs::write(path.join("base.txt"), "base\nextra\n").unwrap();
    std::fs::write(path.join("binary"), b"binary\0").unwrap();
    std::fs::write(path.join("large.txt"), vec![b'a'; 2 * 1024 * 1024 + 1]).unwrap();
    let counts: HashMap<_, _> = git
        .get_diffs_with_binary_flags(path, &base, None)
        .unwrap()
        .into_iter()
        .map(|(mut diff, binary)| {
            set_binary_line_counts(&mut diff, binary);
            omit_diff_contents(&mut diff);
            (
                GitService::diff_path(&diff),
                (diff.additions, diff.deletions),
            )
        })
        .collect();
    assert_eq!(counts.len(), 3);
    assert_eq!(counts["base.txt"], (Some(1), Some(0)));
    assert_eq!(counts["binary"], (Some(0), Some(0)));
    assert_eq!(counts["large.txt"], (None, None));
}
