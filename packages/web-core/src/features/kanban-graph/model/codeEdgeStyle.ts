import type { CodeHistoryEdge } from 'shared/types';
import type { CodeEdgeStyle, GraphEndpoints } from './types';

export function codeEdgeStyle({
  source,
  target,
  evidence,
}: CodeHistoryEdge): CodeEdgeStyle {
  let kind: CodeEdgeStyle['kind'] = 'path';
  let arrowStart = false;
  let arrowEnd = false;
  const linesByRegion = new Map<string, number>();
  for (const item of evidence) {
    if (item.kind === 'path') continue;
    // The API reports counts without line positions. Use the largest count
    // per old blob to avoid counting overlapping evidence or directions twice.
    const region = JSON.stringify([
      item.repository_id,
      item.path,
      item.old_blob,
    ]);
    linesByRegion.set(
      region,
      Math.max(linesByRegion.get(region) ?? 0, item.lines)
    );
    if (item.kind === 'blame') {
      kind = 'blame';
      arrowStart ||= item.source === target && item.target === source;
      arrowEnd ||= item.source === source && item.target === target;
    } else if (kind === 'path') {
      kind = 'overlap';
    }
  }
  if (kind === 'path') return { kind, arrowStart, arrowEnd };
  const lines = [...linesByRegion.values()].reduce(
    (total, count) => total + count,
    0
  );
  const baseWidth = Math.min(6, 1.2 + 0.9 * Math.log10(Math.max(1, lines)));
  return { kind, arrowStart, arrowEnd, baseWidth };
}

export function isOutgoingBlame(
  { source, target }: GraphEndpoints,
  style: CodeEdgeStyle | undefined,
  focusId: string | null
): boolean {
  return (
    style?.kind === 'blame' &&
    style.arrowStart !== style.arrowEnd &&
    focusId === (style.arrowEnd ? source : target)
  );
}
