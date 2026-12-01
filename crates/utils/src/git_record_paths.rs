//! Text projection for Git records using explicitly supplied LVK roots.
//! Matches literal UTF-8 POSIX paths at common prose, Markdown and shell
//! boundaries. Scope is lexical, so a URL route spelled exactly like a known
//! root and written on its own is ambiguous. Aliases, escapes, encoded paths
//! and Windows path spellings are outside this projection.
use std::{borrow::Cow, path::Path};

use uuid::Uuid;

#[derive(Default)]
pub struct GitRecordPaths {
    roots: Vec<(String, String)>,
}

impl GitRecordPaths {
    pub fn add_repository(&mut self, root: &Path, repository_id: Uuid, current: Uuid) {
        let label = if repository_id == current {
            ".".into()
        } else {
            format!("[repo:{repository_id}]")
        };
        self.add_root(root, label);
    }

    pub fn add_workspace(&mut self, root: &Path) {
        self.add_root(root, "[workspace]".into());
    }

    fn add_root(&mut self, root: &Path, label: String) {
        let Some(root) = root
            .to_str()
            .filter(|p| p.starts_with('/') && !p.starts_with("//"))
        else {
            return;
        };
        let root = root.trim_end_matches('/');
        if !root.is_empty() {
            self.roots.push((root.to_owned(), label));
        }
    }

    pub fn project<'a>(&self, text: &'a str) -> Cow<'a, str> {
        if self.roots.is_empty() || !text.contains('/') {
            return Cow::Borrowed(text);
        }
        let mut finder = linkify::LinkFinder::new();
        finder.kinds(&[linkify::LinkKind::Url]);
        let mut urls = finder.links(text).peekable();
        let mut output = String::new();
        let mut cursor = 0;
        for (start, _) in text.match_indices('/') {
            let before = &text[..start];
            if start < cursor || !starts_path(before.trim_end_matches(['*', '_', '~'])) {
                continue;
            }
            while urls.peek().is_some_and(|url| url.end() <= start) {
                urls.next();
            }
            if urls.peek().is_some_and(|url| url.start() <= start) {
                continue;
            }
            let quote = before
                .chars()
                .next_back()
                .filter(|c| matches!(c, '\'' | '"' | '`' | '*' | '_' | '~'));
            let path = &text[start..];
            let mut matches = self.roots.iter().filter(|(root, _)| {
                path.strip_prefix(root)
                    .is_some_and(|after| ends_root(after, quote))
            });
            let Some((root, label)) = matches.clone().max_by_key(|(root, _)| root.len()) else {
                continue;
            };
            if matches.any(|(other, other_label)| other == root && other_label != label) {
                // Two repository identities claim the same path. Keep it literal.
                continue;
            }
            output.push_str(&text[cursor..start]);
            cursor = start + root.len();
            let suffix = &text[cursor..];
            if label == "."
                && suffix.strip_prefix('/').is_some_and(|tail| {
                    tail.chars()
                        .next()
                        .is_some_and(|c| c != '/' && !delimiter(c))
                })
            {
                cursor += 1;
            } else {
                output.push_str(label);
            }
        }
        if cursor == 0 {
            Cow::Borrowed(text)
        } else {
            output.push_str(&text[cursor..]);
            Cow::Owned(output)
        }
    }
}

fn delimiter(c: char) -> bool {
    c.is_whitespace() || "()[]{}<>\"'`、。「」『』（）".contains(c)
}

fn starts_path(before: &str) -> bool {
    before.chars().next_back().is_none_or(|c| {
        delimiter(c)
            || c == '='
                && before[..before.len() - 1]
                    .rsplit(delimiter)
                    .next()
                    .is_some_and(|word| {
                        !word.is_empty()
                            && word
                                .bytes()
                                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
                    })
    })
}

fn ends_root(after: &str, quote: Option<char>) -> bool {
    let mut chars = after.chars();
    chars.next().is_none_or(|c| {
        c == '/'
            || c == ':'
                && chars
                    .clone()
                    .next()
                    .is_some_and(|next| next.is_ascii_digit())
            || match quote {
                Some(quote) => c == quote,
                None => {
                    c.is_whitespace()
                        || ")]}>\"'`、。「」『』（）".contains(c)
                        || ".,:;!?".contains(c) && chars.next().is_none_or(delimiter)
                }
            }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn projects_only_known_roots_at_path_boundaries() {
        let repo = Uuid::from_u128(1);
        let sibling = Uuid::from_u128(2);
        let mut paths = GitRecordPaths::default();
        paths.add_repository(Path::new("/dummy/repo/"), repo, repo);
        paths.add_repository(Path::new("/runtime/ws/repo"), repo, repo);
        paths.add_repository(Path::new("/runtime/ws/repo/vendor"), sibling, repo);
        paths.add_workspace(Path::new("/runtime/ws"));
        paths.add_workspace(Path::new("/"));
        paths.add_workspace(Path::new("relative"));

        let input = "(/dummy/repo), `/dummy/repo/src/main.rs:42` /runtime/ws/repo/src/lib.rs\n\
            /runtime/ws/repo/vendor/README.md /runtime/ws/.lvk/report.md --cwd=/dummy/repo\n\
            [/dummy/repo/file](https://example.test/dummy/repo/file) **/dummy/repo** _/dummy/repo/src_\n\
            [普通](https://example.test/?file=/dummy/repo/file)\n\
            src/main.rs ./dummy/repo ../dummy/repo /api/workspaces /dummy/repo-other\n\
            /dummy/repo.ext /dummy/repo[1]/file \"/dummy/repo copy/file\" /unknown/dummy/repo /runtime/old/repo /relative/file\n\
            //example.test/?file=/dummy/repo/file /api?file=/dummy/repo/file";
        let expected = format!(
            "(.), `src/main.rs:42` src/lib.rs\n\
            [repo:{sibling}]/README.md [workspace]/.lvk/report.md --cwd=.\n\
            [file](https://example.test/dummy/repo/file) **.** _src_\n\
            [普通](https://example.test/?file=/dummy/repo/file)\n\
            src/main.rs ./dummy/repo ../dummy/repo /api/workspaces /dummy/repo-other\n\
            /dummy/repo.ext /dummy/repo[1]/file \"/dummy/repo copy/file\" /unknown/dummy/repo /runtime/old/repo /relative/file\n\
            //example.test/?file=/dummy/repo/file /api?file=/dummy/repo/file"
        );
        assert_eq!(paths.project(input), expected);
        assert_eq!(paths.project(&expected), expected);
        assert_eq!(GitRecordPaths::default().project(input), input);
    }

    #[test]
    fn leaves_ambiguous_repository_roots_literal() {
        let repo = Uuid::from_u128(1);
        let mut paths = GitRecordPaths::default();
        paths.add_repository(Path::new("/ws/repo"), repo, repo);
        paths.add_repository(Path::new("/ws/repo"), Uuid::from_u128(2), repo);
        paths.add_workspace(Path::new("/ws"));
        assert_eq!(paths.project("/ws/repo/file"), "/ws/repo/file");
    }
}
