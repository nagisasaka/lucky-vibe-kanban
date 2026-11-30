use std::collections::{BTreeMap, BTreeSet};

use git::change_history::{BlamedLines, Change, Edit, LineRange};
use uuid::Uuid;

use super::{
    CodeHistoryCoverage, CodeHistoryEdge, CodeHistoryEvidence as Evidence, CodeIssueHistoryState,
    cache::{BlameKey, Facts, intersection, normalize},
    source::{Comparison, Inputs, Unit},
};

const WEAK_NEIGHBORS: usize = 5;
const WEAK_MINIMUM: f64 = 0.1;
const DIRECTORY_WEIGHT: f64 = 0.5;

type Pair = (Uuid, Uuid);
type Edges = BTreeMap<Pair, Vec<Evidence>>;
type Edits<'a> = BTreeMap<&'a Unit, Vec<&'a Edit>>;
type Claims = BTreeMap<(Uuid, String), BTreeSet<Uuid>>;
type LineClaims = BTreeMap<(Uuid, String, String), Vec<(Uuid, LineRange)>>;

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct Region {
    repository_id: Uuid,
    path: String,
    blob: String,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct Feature {
    repository_id: Uuid,
    path: String,
    directory: bool,
}

pub(super) fn rank(
    eligible: &BTreeSet<Uuid>,
    input: &Inputs,
    facts: &Facts,
    metrics: &mut CodeHistoryCoverage,
) -> (Vec<CodeHistoryEdge>, BTreeMap<Uuid, CodeIssueHistoryState>) {
    let mut partial = input.unavailable.clone();
    let mut observed = BTreeMap::<Uuid, bool>::new();
    let (edits, owners) = attributed(input, &facts.changes, &mut partial, metrics);
    let claims = line_claims(&edits, &owners, facts, &mut partial);
    let mut by_region = BTreeMap::<Region, BTreeMap<Uuid, Vec<LineRange>>>::new();
    let mut blame = BTreeMap::<(Region, Uuid, Uuid), Vec<LineRange>>::new();
    let mut features = BTreeMap::<Uuid, BTreeSet<Feature>>::new();

    for (unit, files) in edits {
        let known = observed.entry(unit.issue).or_default();
        *known |= !files.is_empty();
        let issue_features = features.entry(unit.issue).or_default();
        for file in files {
            let repository_id = unit.comparison.repository;
            add_features(issue_features, repository_id, &file.path);
            if let Some(path) = &file.old_path {
                add_features(issue_features, repository_id, path);
            }
            if !file.comparable && file.old_blob != file.new_blob {
                metrics.incomparable_files += 1;
                partial.insert(unit.issue);
            }
            let (Some(path), Some(blob)) = (&file.old_path, &file.old_blob) else {
                continue;
            };
            if file.old_lines.is_empty() {
                continue;
            }
            let region = Region {
                repository_id,
                path: path.clone(),
                blob: blob.clone(),
            };
            by_region
                .entry(region.clone())
                .or_default()
                .entry(unit.issue)
                .or_default()
                .extend(&file.old_lines);
            let key = BlameKey {
                repository: repository_id,
                base: unit.comparison.base.clone(),
                path: path.clone(),
            };
            if facts.failed_blame.contains(&key) {
                partial.insert(unit.issue);
            }
            for line in facts.blame.get(&key).into_iter().flatten() {
                for overlap in file
                    .old_lines
                    .iter()
                    .filter_map(|&range| intersection(range, line.range))
                {
                    for (origin, subrange) in attribution(&key, line, overlap, &claims) {
                        if origin != unit.issue {
                            blame
                                .entry((region.clone(), origin, unit.issue))
                                .or_default()
                                .push(subrange);
                        }
                    }
                }
            }
        }
    }

    let mut edges = Edges::new();
    for groups in by_region.values_mut() {
        for ranges in groups.values_mut() {
            normalize(ranges);
        }
    }
    for (region, groups) in &by_region {
        for (&source, source_ranges) in groups {
            for (&target, target_ranges) in groups.range((
                std::ops::Bound::Excluded(source),
                std::ops::Bound::Unbounded,
            )) {
                let lines = overlap_count(source_ranges, target_ranges);
                if lines > 0 {
                    edges
                        .entry((source, target))
                        .or_default()
                        .push(Evidence::Overlap {
                            repository_id: region.repository_id,
                            path: region.path.clone(),
                            old_blob: region.blob.clone(),
                            lines,
                            source_lines: line_count(source_ranges),
                            target_lines: line_count(target_ranges),
                        });
                }
            }
        }
    }
    for ((region, source, target), mut ranges) in blame {
        normalize(&mut ranges);
        let target_lines = line_count(&by_region[&region][&target]);
        edges
            .entry(pair(source, target))
            .or_default()
            .push(Evidence::Blame {
                repository_id: region.repository_id,
                path: region.path,
                old_blob: region.blob,
                source,
                target,
                lines: line_count(&ranges),
                target_lines,
            });
    }
    metrics.weak_candidates = weak_edges(&features, &mut edges);
    let edges = edges
        .into_iter()
        .map(|((source, target), evidence)| CodeHistoryEdge {
            source,
            target,
            evidence,
        })
        .collect();
    let states = eligible
        .iter()
        .map(|&id| {
            let state = match (observed.get(&id), partial.contains(&id)) {
                (None, _) => CodeIssueHistoryState::Unavailable,
                (Some(_), true) => CodeIssueHistoryState::Partial,
                (Some(false), false) => CodeIssueHistoryState::NoChanges,
                (Some(true), false) => CodeIssueHistoryState::Observed,
            };
            (id, state)
        })
        .collect();
    (edges, states)
}

pub(super) fn attributed<'a>(
    input: &'a Inputs,
    changes: &'a BTreeMap<Comparison, Change>,
    partial: &mut BTreeSet<Uuid>,
    metrics: &mut CodeHistoryCoverage,
) -> (Edits<'a>, Claims) {
    let mut edits = BTreeMap::new();
    let mut claims = Claims::new();
    let mut sources = BTreeMap::<_, Vec<&Unit>>::new();
    for unit in &input.units {
        sources
            .entry((unit.comparison.repository, &unit.comparison.source))
            .or_default()
            .push(unit);
    }
    for unit in &input.units {
        let Some(change) = changes.get(&unit.comparison) else {
            partial.insert(unit.issue);
            metrics.unavailable_units += 1;
            continue;
        };
        let mut excluded = change.merge_paths.clone();
        let mut other_commits = BTreeSet::new();
        let mut missing_foreign = false;
        for commit in &change.first_parent_commits {
            if let Some(others) = sources.get(&(unit.comparison.repository, commit)) {
                for other in others.iter().filter(|other| other.issue != unit.issue) {
                    if let Some(other_change) = changes.get(&other.comparison) {
                        other_commits.extend(&other_change.first_parent_commits);
                        for file in &other_change.files {
                            excluded.insert(file.path.clone());
                            excluded.extend(file.old_path.clone());
                        }
                    } else {
                        missing_foreign = true;
                    }
                }
            }
        }
        if change.skipped_paths > 0 || missing_foreign {
            partial.insert(unit.issue);
            metrics.incomparable_files += change.skipped_paths;
        }
        if missing_foreign {
            continue;
        }
        let files: Vec<_> = change
            .files
            .iter()
            .filter(|file| {
                !excluded.contains(&file.path)
                    && !file
                        .old_path
                        .as_ref()
                        .is_some_and(|path| excluded.contains(path))
            })
            .collect();
        let unattributed = files.len() != change.files.len();
        if unattributed {
            partial.insert(unit.issue);
            metrics.incomparable_files += (change.files.len() - files.len()) as u32;
        }
        for commit in change
            .first_parent_commits
            .iter()
            .filter(|commit| !other_commits.contains(commit))
        {
            // Retain ambiguity rather than assigning the same commit to every
            // Issue whose source branch happens to reach it.
            claims
                .entry((unit.comparison.repository, commit.clone()))
                .or_default()
                .insert(unit.issue);
        }
        edits.insert(unit, files);
    }
    (edits, claims)
}

fn line_claims(
    edits: &Edits<'_>,
    owners: &Claims,
    facts: &Facts,
    partial: &mut BTreeSet<Uuid>,
) -> LineClaims {
    let mut claims = LineClaims::new();
    for (unit, files) in edits {
        let repo = unit.comparison.repository;
        for file in files {
            if file.new_lines.is_empty() {
                continue;
            }
            let key = BlameKey {
                repository: repo,
                base: unit.comparison.source.clone(),
                path: file.path.clone(),
            };
            if facts.failed_blame.contains(&key) {
                partial.insert(unit.issue);
            }
            for line in facts.blame.get(&key).into_iter().flatten() {
                // Only author lines that survive the fixed result's net diff.
                // A commit may have touched or restored many additional lines.
                if !owners
                    .get(&(repo, line.commit.clone()))
                    .is_some_and(|issues| issues.contains(&unit.issue))
                {
                    continue;
                }
                let origin = line.path.as_ref().unwrap_or(&key.path);
                let spans = claims
                    .entry((repo, line.commit.clone(), origin.clone()))
                    .or_default();
                spans.extend(
                    file.new_lines
                        .iter()
                        .filter_map(|&range| intersection(range, line.range))
                        .map(|range| (unit.issue, in_origin(line, range))),
                );
            }

            // A publication made by squashing may not retain the source
            // commit ancestry. Prove a mapping using the exact resulting blob.
            if let Some(publication) = &unit.publication {
                let key = (repo, publication.clone(), file.path.clone());
                if file
                    .new_blob
                    .as_ref()
                    .is_some_and(|blob| facts.publication_blobs.get(&key) == Some(blob))
                {
                    claims
                        .entry(key)
                        .or_default()
                        .extend(file.new_lines.iter().map(|&range| (unit.issue, range)));
                }
            }
        }
    }
    claims
}

fn in_origin(blamed: &BlamedLines, range: LineRange) -> LineRange {
    let offset = range.start - blamed.range.start;
    let start = blamed.original_start + offset;
    LineRange {
        start,
        end: start + range.end - range.start,
    }
}

fn attribution(
    key: &BlameKey,
    blamed: &BlamedLines,
    target_range: LineRange,
    claims: &LineClaims,
) -> Vec<(Uuid, LineRange)> {
    let origin = blamed.path.as_ref().unwrap_or(&key.path);
    let Some(candidates) = claims.get(&(key.repository, blamed.commit.clone(), origin.clone()))
    else {
        return Vec::new();
    };
    let edit_origin = in_origin(blamed, target_range);
    let candidates: Vec<_> = candidates
        .iter()
        .filter_map(|(issue, range)| intersection(edit_origin, *range).map(|range| (*issue, range)))
        .collect();
    // A range claimed by multiple Issues does not identify a unique origin.
    candidates
        .iter()
        .filter(|(issue, range)| {
            !candidates.iter().any(|(other, other_range)| {
                issue != other && intersection(*range, *other_range).is_some()
            })
        })
        .map(|(issue, range)| {
            let translated = target_range.start + range.start - edit_origin.start;
            (
                *issue,
                LineRange {
                    start: translated,
                    end: translated + range.end - range.start,
                },
            )
        })
        .collect()
}

fn add_features(features: &mut BTreeSet<Feature>, repository_id: Uuid, path: &str) {
    features.insert(Feature {
        repository_id,
        path: path.to_owned(),
        directory: false,
    });
    // Root directories alone have too little information for a candidate.
    for (offset, _) in path.match_indices('/').skip(1) {
        features.insert(Feature {
            repository_id,
            path: path[..offset].to_owned(),
            directory: true,
        });
    }
}

fn weak_edges(features: &BTreeMap<Uuid, BTreeSet<Feature>>, edges: &mut Edges) -> u32 {
    let mut inverted = BTreeMap::<_, Vec<Uuid>>::new();
    for (&issue, paths) in features {
        for path in paths {
            inverted.entry(path).or_default().push(issue);
        }
    }
    let observed = features.len() as f64;
    let mut norms = BTreeMap::<Uuid, f64>::new();
    let mut dots = BTreeMap::<Pair, Vec<(&Feature, f64)>>::new();
    for (feature, issues) in inverted {
        let idf = ((observed + 1.) / (issues.len() as f64 + 1.)).ln() + 0.15;
        let weight = idf
            * if feature.directory {
                DIRECTORY_WEIGHT
            } else {
                1.
            };
        let square = weight * weight;
        let broad_prefix =
            feature.directory && observed >= 6. && (issues.len() as f64) * 2. >= observed;
        for (index, &a) in issues.iter().enumerate() {
            *norms.entry(a).or_default() += square;
            if broad_prefix {
                continue;
            }
            for &b in &issues[index + 1..] {
                dots.entry((a, b)).or_default().push((feature, square));
            }
        }
    }
    let mut ranks = BTreeMap::<Uuid, Vec<(Uuid, f64)>>::new();
    let mut candidates = 0_u32;
    for (&(a, b), terms) in &dots {
        let normalizer = (norms[&a] * norms[&b]).sqrt();
        let score = terms
            .iter()
            .map(|(_, weight)| weight / normalizer)
            .sum::<f64>();
        if !edges.contains_key(&(a, b)) {
            candidates += 1;
            if score >= WEAK_MINIMUM {
                ranks.entry(a).or_default().push((b, score));
                ranks.entry(b).or_default().push((a, score));
            }
        }
    }
    for neighbors in ranks.values_mut() {
        neighbors.sort_unstable_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        neighbors.truncate(WEAK_NEIGHBORS);
    }
    for ((a, b), terms) in dots {
        let is_neighbor = |a, b| {
            ranks
                .get(&a)
                .is_some_and(|rows| rows.iter().any(|(id, _)| *id == b))
        };
        if edges.contains_key(&(a, b)) || (is_neighbor(a, b) && is_neighbor(b, a)) {
            let normalizer = (norms[&a] * norms[&b]).sqrt();
            edges
                .entry((a, b))
                .or_default()
                .extend(terms.into_iter().map(|(feature, weight)| Evidence::Path {
                    repository_id: feature.repository_id,
                    path: if feature.directory {
                        format!("{}/", feature.path)
                    } else {
                        feature.path.clone()
                    },
                    score: weight / normalizer,
                }));
        }
    }
    candidates
}

fn pair(a: Uuid, b: Uuid) -> Pair {
    if a < b { (a, b) } else { (b, a) }
}

fn line_count(lines: &[LineRange]) -> u32 {
    lines.iter().map(|line| line.end - line.start).sum()
}

fn overlap_count(a: &[LineRange], b: &[LineRange]) -> u32 {
    let mut count = 0;
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        if let Some(overlap) = intersection(a[i], b[j]) {
            count += overlap.end - overlap.start;
        }
        if a[i].end <= b[j].end {
            i += 1;
        } else {
            j += 1;
        }
    }
    count
}

#[cfg(test)]
mod tests {
    use git::change_history::Change;

    use super::*;
    use crate::services::kanban_code_history::source::Comparison;

    fn id(n: u128) -> Uuid {
        Uuid::from_u128(n)
    }

    fn edit(path: &str, old_blob: &str, start: u32, end: u32) -> Edit {
        Edit {
            path: path.to_owned(),
            old_path: Some(path.to_owned()),
            old_blob: Some(old_blob.to_owned()),
            new_blob: Some("new".to_owned()),
            old_lines: vec![LineRange { start, end }],
            new_lines: vec![LineRange { start, end }],
            comparable: true,
        }
    }

    fn unit(issue: Uuid, repository: Uuid, base: &str, source: &str) -> Unit {
        Unit {
            issue,
            comparison: Comparison {
                repository,
                base: base.to_owned(),
                source: source.to_owned(),
            },
            publication: None,
        }
    }

    fn change(source: &str, files: Vec<Edit>) -> Change {
        Change {
            files,
            first_parent_commits: vec![source.to_owned()],
            merge_paths: BTreeSet::new(),
            skipped_paths: 0,
        }
    }

    #[test]
    fn does_not_claim_a_line_restored_inside_a_unit_or_compare_unrelated_blobs() {
        let a = unit(id(1), id(7), "a0", "a1");
        let b = unit(id(2), id(7), "a1", "b1");
        let c = unit(id(3), id(7), "c0", "c1");
        let mut facts = Facts::default();
        facts.changes.insert(
            a.comparison.clone(),
            change("a1", vec![edit("moved.rs", "old", 1, 2)]),
        );
        facts.changes.insert(
            b.comparison.clone(),
            change("b1", vec![edit("restored.rs", "after", 1, 4)]),
        );
        facts.changes.insert(
            c.comparison.clone(),
            change("c1", vec![edit("restored.rs", "different", 2, 4)]),
        );
        facts.blame.insert(
            BlameKey {
                repository: id(7),
                base: "a1".to_owned(),
                path: "restored.rs".to_owned(),
            },
            vec![BlamedLines {
                commit: "a1".to_owned(),
                path: Some("restored.rs".to_owned()),
                original_start: 1,
                range: LineRange { start: 1, end: 4 },
            }],
        );
        let inputs = Inputs {
            units: BTreeSet::from([a, b, c]),
            ..Inputs::default()
        };
        let (edges, _) = rank(
            &BTreeSet::from([id(1), id(2), id(3)]),
            &inputs,
            &facts,
            &mut CodeHistoryCoverage::default(),
        );
        assert_eq!(edges.len(), 1);
        assert_eq!((edges[0].source, edges[0].target), (id(2), id(3)));
        assert!(
            edges[0]
                .evidence
                .iter()
                .all(|e| matches!(e, Evidence::Path { .. }))
        );
    }

    #[test]
    fn inherited_foreign_changes_are_not_attributed_to_the_descendant() {
        let a = unit(id(1), id(7), "root", "a1");
        let b = unit(id(2), id(7), "root", "b1");
        let mut facts = Facts::default();
        facts.changes.insert(
            a.comparison.clone(),
            change("a1", vec![edit("foreign", "old", 1, 2)]),
        );
        let mut inherited = change(
            "b1",
            vec![edit("foreign", "old", 1, 2), edit("own", "old", 1, 2)],
        );
        inherited.first_parent_commits.push("a1".to_owned());
        facts.changes.insert(b.comparison.clone(), inherited);
        let inputs = Inputs {
            units: BTreeSet::from([a, b]),
            ..Inputs::default()
        };
        let (edges, states) = rank(
            &BTreeSet::from([id(1), id(2)]),
            &inputs,
            &facts,
            &mut CodeHistoryCoverage::default(),
        );
        assert!(edges.is_empty());
        assert!(matches!(states[&id(2)], CodeIssueHistoryState::Partial));
    }

    #[test]
    fn weak_mutual_k_respects_repository_and_keeps_direct_line_evidence() {
        let mut features = BTreeMap::<Uuid, BTreeSet<Feature>>::new();
        for n in 1..=9 {
            let repo = if n < 9 { id(1) } else { id(2) };
            add_features(
                features.entry(id(n)).or_default(),
                repo,
                "src/pkg/shared.rs",
            );
        }
        let mut edges = BTreeMap::from([(
            (id(1), id(8)),
            vec![Evidence::Overlap {
                repository_id: id(1),
                path: "src/pkg/shared.rs".to_owned(),
                old_blob: "same".to_owned(),
                lines: 1,
                source_lines: 2,
                target_lines: 5,
            }],
        )]);
        let candidates = weak_edges(&features, &mut edges);
        assert_eq!(candidates, 27);
        assert!(matches!(
            edges[&(id(1), id(8))][0],
            Evidence::Overlap { lines: 1, .. }
        ));
        for n in 1..=8 {
            assert!(
                edges
                    .iter()
                    .filter(|((a, b), evidence)| {
                        (*a == id(n) || *b == id(n))
                            && evidence.iter().all(|e| matches!(e, Evidence::Path { .. }))
                    })
                    .count()
                    <= WEAK_NEIGHBORS
            );
        }
        assert!(edges.keys().all(|(_, b)| *b != id(9)));
    }

    #[test]
    fn shared_rare_path_can_connect_and_a_broad_prefix_alone_does_not() {
        let mut features = BTreeMap::<Uuid, BTreeSet<Feature>>::new();
        for (n, path) in [
            "src/pkg/feature/a.rs",
            "src/pkg/feature/b.rs",
            "src/pkg/other/c.rs",
            "src/pkg/unique/d.rs",
            "src/pkg/five/e.rs",
            "src/pkg/six/f.rs",
            "src/pkg/seven/g.rs",
            "src/pkg/eight/h.rs",
        ]
        .into_iter()
        .enumerate()
        {
            add_features(features.entry(id(n as u128)).or_default(), id(1), path);
        }
        let mut edges = Edges::new();
        weak_edges(&features, &mut edges);
        assert_eq!(edges.len(), 1);
        assert_eq!(edges[&(id(0), id(1))].iter().filter(|reason|
            matches!(reason, Evidence::Path { path, .. } if path == "src/pkg/feature/")
        ).count(), 1);
    }
}
