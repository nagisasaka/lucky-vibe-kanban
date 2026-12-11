use std::{collections::HashSet, ops::Range};

use serde::Serialize;
use similar::{Algorithm, DiffTag, capture_diff_slices};

const CONTEXT: usize = 24;

#[derive(Debug, PartialEq, Eq)]
struct Change {
    old: Range<usize>,
    new: Range<usize>,
}

impl Change {
    fn size(&self) -> usize {
        self.old.len().max(self.new.len())
    }

    fn gap(&self, next: &Self) -> usize {
        next.old.start - self.old.end
    }
}

fn changes(old: &[char], new: &[char]) -> Vec<Change> {
    if !have_common_scalar(old, new) {
        return vec![Change {
            old: 0..old.len(),
            new: 0..new.len(),
        }];
    }
    let (mut old_start, mut new_start) = (0, 0);
    let mut changes = Vec::new();
    for op in capture_diff_slices(Algorithm::Myers, old, new) {
        // similar may shift an insertion or deletion across a shared run while
        // retaining its empty-side index. Op lengths still describe the stream.
        let old_end = old_start + op.old_range().len();
        let new_end = new_start + op.new_range().len();
        if op.tag() != DiffTag::Equal {
            changes.push(Change {
                old: old_start..old_end,
                new: new_start..new_end,
            });
        }
        (old_start, new_start) = (old_end, new_end);
    }
    changes
}

fn have_common_scalar(old: &[char], new: &[char]) -> bool {
    let (Some(old_first), Some(new_first)) = (old.first(), new.first()) else {
        return false;
    };
    if old_first == new_first || old.last() == new.last() {
        return true;
    }
    let old: HashSet<_> = old.iter().copied().collect();
    new.iter().any(|scalar| old.contains(scalar))
}

// Absorb a shared run when it is no longer than the change on either side.
// A merge can make the preceding shared run eligible, so recheck it as well.
fn cleanup(changes: Vec<Change>) -> Vec<Change> {
    let mut cleaned: Vec<Change> = Vec::with_capacity(changes.len());
    for mut change in changes {
        while let Some(previous) = cleaned.last() {
            if previous.gap(&change) > previous.size().min(change.size()) {
                break;
            }
            change.old.start = previous.old.start;
            change.new.start = previous.new.start;
            cleaned.pop();
        }
        cleaned.push(change);
    }
    cleaned
}

#[derive(Serialize)]
#[serde(untagged)]
enum Part {
    Same { same: String },
    Change { before: String, after: String },
}

#[derive(Serialize)]
struct Record<'a> {
    field: &'a str,
    from: [usize; 2],
    to: [usize; 2],
    parts: Vec<Part>,
}

fn render(field: &str, old: &[char], new: &[char], changes: &[Change]) -> String {
    let mut output = String::new();
    for group in changes.chunk_by(|a, b| a.gap(b) <= CONTEXT * 2) {
        let first = &group[0];
        let last = &group[group.len() - 1];
        let from = [
            first.old.start.saturating_sub(CONTEXT),
            (last.old.end + CONTEXT).min(old.len()),
        ];
        let to = [
            first.new.start.saturating_sub(CONTEXT),
            (last.new.end + CONTEXT).min(new.len()),
        ];
        let mut parts = Vec::new();
        let mut cursor = from[0];
        for change in group {
            if cursor < change.old.start {
                parts.push(Part::Same {
                    same: old[cursor..change.old.start].iter().collect(),
                });
            }
            parts.push(Part::Change {
                before: old[change.old.clone()].iter().collect(),
                after: new[change.new.clone()].iter().collect(),
            });
            cursor = change.old.end;
        }
        if cursor < from[1] {
            parts.push(Part::Same {
                same: old[cursor..from[1]].iter().collect(),
            });
        }
        let record = Record {
            field,
            from,
            to,
            parts,
        };
        output.push_str(&serde_json::to_string(&record).expect("serializable Issue diff"));
        output.push('\n');
    }
    output
}

/// Render changes for one Issue specification field, with Unicode scalar offsets.
pub fn json_lines(field: &str, old: &str, new: &str) -> String {
    if old == new {
        return String::new();
    }
    let old: Vec<_> = old.chars().collect();
    let new: Vec<_> = new.chars().collect();
    render(field, &old, &new, &cleanup(changes(&old, &new)))
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    fn records(output: &str) -> Vec<Value> {
        output
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn check_reconstruction(old: &str, new: &str, output: &str) {
        let old: Vec<char> = old.chars().collect();
        let new: Vec<char> = new.chars().collect();
        let (mut old_end, mut new_end) = (0, 0);
        let (mut old_rebuilt, mut new_rebuilt) = (Vec::new(), Vec::new());
        for record in records(output) {
            assert_eq!(record["field"], "description");
            let [a, b]: [usize; 2] = serde_json::from_value(record["from"].clone()).unwrap();
            let [c, d]: [usize; 2] = serde_json::from_value(record["to"].clone()).unwrap();
            assert_eq!(old[old_end..a], new[new_end..c]);
            old_rebuilt.extend_from_slice(&new[new_end..c]);
            new_rebuilt.extend_from_slice(&old[old_end..a]);
            let parts = record["parts"].as_array().unwrap();
            let reconstruct = |side: &str| -> Vec<char> {
                parts
                    .iter()
                    .flat_map(|part| {
                        part.get("same")
                            .unwrap_or(&part[side])
                            .as_str()
                            .unwrap()
                            .chars()
                    })
                    .collect()
            };
            let before = reconstruct("before");
            let after = reconstruct("after");
            assert_eq!(before, old[a..b], "{old:?} => {new:?}: {record}");
            assert_eq!(after, new[c..d], "{old:?} => {new:?}: {record}");
            old_rebuilt.extend(before);
            new_rebuilt.extend(after);
            (old_end, new_end) = (b, d);
        }
        old_rebuilt.extend_from_slice(&new[new_end..]);
        new_rebuilt.extend_from_slice(&old[old_end..]);
        assert_eq!(old_rebuilt, old);
        assert_eq!(new_rebuilt, new);
    }

    #[test]
    fn small_changes_keep_twenty_four_scalars_and_far_apart_hunks() {
        let old = format!(
            "{}甲{}丁{}",
            "👩".repeat(50),
            "字".repeat(4200),
            "界".repeat(50)
        );
        let new = old.replace('甲', "乙丙").replace('丁', "戊");
        let output = json_lines("description", &old, &new);
        let records = records(&output);
        assert_eq!(records.len(), 2);
        assert_eq!(records[0]["from"], json!([26, 75]));
        assert_eq!(records[0]["to"], json!([26, 76]));
        assert_eq!(
            records[0]["parts"],
            json!([
                {"same": "👩".repeat(24)},
                {"before": "甲", "after": "乙丙"},
                {"same": "字".repeat(24)}
            ])
        );
        assert_eq!(records[1]["from"], json!([4227, 4276]));
        assert_eq!(records[1]["to"], json!([4228, 4277]));
        check_reconstruction(&old, &new, &output);
        assert_eq!(output, json_lines("description", &old, &new));
        let english = "The same paragraph remains available. ".repeat(120);
        let old = format!("{english}Save now.{english}");
        let new = old.replace("Save now", "Save all now");
        let output = json_lines("description", &old, &new);
        assert!(output.chars().count() < 300);
        check_reconstruction(&old, &new, &output);
    }

    #[test]
    fn touching_context_windows_share_one_record() {
        for (gap, groups) in [(48, 1), (49, 2)] {
            let old = format!("A{}B", "α".repeat(gap));
            let new = format!("C{}D", "α".repeat(gap));
            let output = json_lines("description", &old, &new);
            assert_eq!(records(&output).len(), groups);
            check_reconstruction(&old, &new, &output);
        }
    }

    #[test]
    fn cleanup_revisits_preceding_shared_runs_and_keeps_a_longer_one() {
        let old = "始甲甲あい乙う丙長い共有部分丁末";
        let new = "始あいう長い共有部分戊末";
        let output = json_lines("description", old, new);
        assert_eq!(
            records(&output)[0]["parts"],
            json!([
                {"same":"始"},
                {"before":"甲甲あい乙う丙", "after":"あいう"},
                {"same":"長い共有部分"},
                {"before":"丁", "after":"戊"},
                {"same":"末"}
            ])
        );
        check_reconstruction(old, new, &output);
    }

    #[test]
    fn preserves_scalar_ranges_and_original_text_in_both_directions() {
        let disjoint_old = "何".repeat(8000);
        let disjoint_new = "x".repeat(8000);
        for (old, new) in [
            ("", ""),
            ("", "新\n"),
            ("旧\r\n", ""),
            ("か\u{3099}👩‍💻\r\n\0\t\"\\末\n", "か\u{309A}👩‍🔧\n\0\t\"\\末"),
            (&disjoint_old, &disjoint_new),
        ] {
            check_reconstruction(old, new, &json_lines("description", old, new));
        }
        let input: Vec<String> = (0..=4)
            .flat_map(|size| {
                (0..(1 << size)).map(move |bits| {
                    (0..size)
                        .map(|index| {
                            if bits & (1 << index) == 0 {
                                '文'
                            } else {
                                '🧪'
                            }
                        })
                        .collect()
                })
            })
            .collect();
        for a in &input {
            for b in &input {
                check_reconstruction(a, b, &json_lines("description", a, b));
            }
        }
    }
}
