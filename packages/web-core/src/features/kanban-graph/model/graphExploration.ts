import { cosineDistance } from './graphVectors';
import { compareIds, type GraphExploration, type GraphInput } from './types';

export function prepareExploration(
  input: GraphInput,
  vectors: ReadonlyMap<string, number[]>
): GraphExploration {
  const adjacent = new Map(
    input.issues.map(({ id }) => [id, new Set<string>()])
  );
  const connect = (a: string, b: string) => {
    if (a !== b && adjacent.has(a) && adjacent.has(b)) {
      adjacent.get(a)!.add(b);
      adjacent.get(b)!.add(a);
    }
  };
  for (const { id, parent_issue_id } of input.issues) {
    if (parent_issue_id) connect(id, parent_issue_id);
  }
  for (const relation of input.relationships) {
    if (relation.kind === 'related' || relation.kind === 'blocking') {
      connect(relation.source, relation.target);
    }
  }
  return {
    direct: Object.fromEntries(
      [...adjacent]
        .sort(([a], [b]) => compareIds(a, b))
        .map(([id, peers]) => [id, [...peers].sort(compareIds)])
    ),
    issues: [...input.issues]
      .sort((a, b) => compareIds(a.id, b.id))
      .map(({ id, created_at }) => ({
        id,
        time: Date.parse(created_at),
        vector: vectors.get(id),
      })),
  };
}

export function exploreIssue(
  index: GraphExploration,
  id: string,
  threshold: number,
  eligible: ReadonlySet<string>
) {
  const origin = index.issues.find((issue) => issue.id === id);
  const direct = new Set(
    [id, ...(index.direct[id] ?? [])].filter((peer) => eligible.has(peer))
  );
  const semantic = new Set<string>();
  if (!eligible.has(id) || !origin?.vector || !Number.isFinite(origin.time)) {
    return { direct, semantic };
  }
  const candidates = index.issues.flatMap((item) =>
    item.vector &&
    Number.isFinite(item.time) &&
    eligible.has(item.id) &&
    item.id !== id &&
    cosineDistance(origin.vector!, item.vector) <= threshold
      ? [{ ...item, vector: item.vector }]
      : []
  );
  for (const direction of [-1, 1]) {
    let time = origin.time;
    let vector = origin.vector;
    for (let hop = 0; hop < 3; hop++) {
      let best: (typeof candidates)[number] | undefined;
      let nearest = Infinity;
      for (const candidate of candidates) {
        if (direction * (candidate.time - time) <= 0) continue;
        const distance = cosineDistance(vector, candidate.vector);
        // Candidates are sorted by ID, preserving tie order.
        if (distance <= threshold && distance < nearest) {
          best = candidate;
          nearest = distance;
        }
      }
      if (!best) break;
      semantic.add(best.id);
      time = best.time;
      vector = best.vector;
    }
  }
  return { direct, semantic };
}
