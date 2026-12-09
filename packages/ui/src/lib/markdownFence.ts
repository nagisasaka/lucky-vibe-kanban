/** Check the source range of a parser-recognized fenced code block. */
export function isClosedMarkdownFence(source: string): boolean {
  const marker = /^(`{3,}|~{3,})/.exec(source)?.[1];
  const lastLine = Math.max(source.lastIndexOf('\n'), source.lastIndexOf('\r'));
  if (!marker || lastLine < 0) return false;
  const closer = source
    .slice(lastLine + 1)
    .replace(/^[\t >]+/, '')
    .trimEnd();
  return (
    closer.length >= marker.length &&
    [...closer].every((char) => char === marker[0])
  );
}
