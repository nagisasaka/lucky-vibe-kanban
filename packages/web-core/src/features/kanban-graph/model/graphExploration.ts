import { compareIds, type GraphEndpoints, type GraphInput } from './types';

export function prepareExploration(input: GraphInput) {
  const adjacent = new Map(
    input.issues.map(({ id }) => [id, new Set<string>()])
  );
  const connect = (a: string, b: string) => {
    if (a === b) return;
    const left = adjacent.get(a);
    const right = adjacent.get(b);
    if (!left || !right) return;
    left.add(b);
    right.add(a);
  };
  for (const { id, parent_issue_id } of input.issues) {
    if (parent_issue_id) connect(id, parent_issue_id);
  }
  for (const relation of input.relationships) {
    if (relation.kind === 'related' || relation.kind === 'blocking') {
      connect(relation.source, relation.target);
    }
  }
  return Object.fromEntries(
    [...adjacent].map(([id, peers]) => [id, [...peers].sort(compareIds)])
  );
}

export function exploreIssue(
  direct: Readonly<Record<string, readonly string[]>>,
  code: readonly GraphEndpoints[],
  id: string,
  eligible: ReadonlySet<string>
) {
  if (!eligible.has(id)) return new Set<string>();
  const selected = new Set([id, ...(direct[id] ?? [])]);
  for (const { source, target } of code) {
    if (source === id) selected.add(target);
    if (target === id) selected.add(source);
  }
  return new Set([...selected].filter((peer) => eligible.has(peer)));
}
