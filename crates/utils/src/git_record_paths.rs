//! Text projection for Git records using explicitly supplied LVK roots.
//! Matches literal UTF-8 POSIX paths at common prose, Markdown and shell
//! boundaries, including selected unquoted Japanese prose forms. Other adjacent
//! text can be indistinguishable from a filename. A standalone URL route with
//! the same spelling as a known root is also ambiguous. Aliases, escapes,
//! encoded paths and Windows path spellings are outside this projection.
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
            if start < cursor {
                continue;
            }
            let quote = before
                .chars()
                .next_back()
                .filter(|c| matches!(c, '\'' | '"' | '`' | '*' | '_' | '~'));
            let delimited_start = starts_path(before.trim_end_matches(['*', '_', '~']));
            if !(delimited_start || quote.is_none() && starts_after_japanese_particle(before)) {
                continue;
            }
            // Even URL-like tokens that LinkFinder does not recognize can
            // contain Japanese text next to a slash, especially in queries.
            let japanese_prose = quote.is_none()
                && before
                    .rsplit(char::is_whitespace)
                    .next()
                    .is_none_or(|token| {
                        !token.contains(['?', '#', '&', '='])
                            && !token.contains("://")
                            && !token.starts_with("//")
                    });
            if !delimited_start && !japanese_prose {
                continue;
            }
            while urls.peek().is_some_and(|url| url.end() <= start) {
                urls.next();
            }
            if urls.peek().is_some_and(|url| url.start() <= start) {
                continue;
            }
            let path = &text[start..];
            let mut matches = self.roots.iter().filter(|(root, _)| {
                path.strip_prefix(root).is_some_and(|after| {
                    ends_root(after, quote) || japanese_prose && ends_before_japanese_phrase(after)
                })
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

fn starts_after_japanese_particle(before: &str) -> bool {
    // Require a Japanese word before the particle. A slash, scheme or query
    // delimiter inside this token is evidence for a path or URL instead.
    let Some(prefix) = before.strip_suffix(['は', 'が', 'を', 'に', 'で', 'と', 'へ', 'も'])
    else {
        return false;
    };
    let leading = prefix.trim_end_matches(
        |c| matches!(c, 'ぁ'..='ゖ' | 'ァ'..='ヿ' | '㐀'..='䶿' | '一'..='鿿' | '々'),
    );
    leading.len() < prefix.len()
        && leading
            .chars()
            .next_back()
            .is_none_or(|c| delimiter(c) && !matches!(c, '\'' | '"' | '`'))
}

fn ends_before_japanese_phrase(after: &str) -> bool {
    // At the end of the known root, require a whole common phrase. A
    // Japanese suffix on its own could be part of another directory name.
    after.starts_with(['を', 'に'])
        && matches!(
            after.split(delimiter).next(),
            Some(
                "を参照"
                    | "を参照する"
                    | "を参照してください"
                    | "を参照します"
                    | "を確認"
                    | "を確認する"
                    | "を確認してください"
                    | "にある"
                    | "にあります"
            )
        )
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
    fn projects_known_paths_adjacent_to_japanese_prose() {
        let id = Uuid::from_u128(1);
        let mut paths = GitRecordPaths::default();
        paths.add_repository(Path::new("/repos/lvk"), id, id);
        paths.add_repository(Path::new("/repos/日本語"), id, id);

        for (input, expected) in [
            ("設定は/repos/lvk/src/a.rsにある", "設定はsrc/a.rsにある"),
            ("/repos/lvkを参照", ".を参照"),
            ("起点は/repos/lvkを参照。", "起点は.を参照。"),
            (
                "設定は/repos/日本語/資料/設定.tomlにある",
                "設定は資料/設定.tomlにある",
            ),
            (
                "/repos/lvk/を参照するための資料/設定",
                "を参照するための資料/設定",
            ),
            ("設定は`/repos/lvk/資料`を参照", "設定は`資料`を参照"),
            (
                "[/repos/日本語/資料](https://example.test/a)",
                "[資料](https://example.test/a)",
            ),
        ] {
            assert_eq!(paths.project(input), expected, "{input}");
        }

        for input in [
            "/repos/lvk日本語/資料",
            "/repos/lvkを参照/資料",
            "/repos/lvkを参照用",
            "設定は/repos/lvk-other/src/a.rsにある",
            r#""/repos/lvkを参照""#,
            "`/repos/lvkを参照`",
            "`設定は/repos/lvk/src/a.rs`",
            r#""設定は/repos/lvk/src/a.rs""#,
            "資料/repos/lvk/src/a.rs",
            "./設定は/repos/lvk/src/a.rs",
            "親/設定は/repos/lvk/src/a.rs",
            "https://example.test/設定は/repos/lvk/src/a.rs",
            "https://example.test/?q=設定は/repos/lvk",
            "/api?file=設定は/repos/lvk",
            "//example.test/?q=(設定は/repos/lvk)",
        ] {
            assert_eq!(paths.project(input), input);
        }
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
