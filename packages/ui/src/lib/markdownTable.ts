/** Only a bare break tag has Markdown semantics inside a GFM table cell. */
export function isMarkdownTableBreak(value: string): boolean {
  return /^<\/?br\s*\/?>$/i.test(value);
}
