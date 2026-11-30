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
  for (const item of evidence) {
    if (item.kind === 'blame') {
      kind = 'blame';
      arrowStart ||= item.source === target && item.target === source;
      arrowEnd ||= item.source === source && item.target === target;
    } else if (item.kind === 'overlap' && kind === 'path') {
      kind = 'overlap';
    }
  }
  return { kind, arrowStart, arrowEnd };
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
