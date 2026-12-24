// Only a literal template token survives server-side path encoding.
export function editorHref(url: string, hostname: string): string {
  return url.replaceAll('<lvk_hostname>', () => hostname);
}

// Diff streams always prefix paths with the owning repository's name. File
// previews already use repo-relative paths; keep this conversion at the source.
export function editorFilePathFromDiff(path: string): string {
  const slash = path.indexOf('/');
  return slash < 0 ? '' : path.slice(slash + 1);
}
