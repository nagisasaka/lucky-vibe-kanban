export function isScopedExternalMarkdownUrl(url: string): boolean {
  return /^https:\/\//i.test(url);
}
