export function isMarkdownAttachment(url: string): boolean {
  return /^(?:\.lvk\/attachments\/|(?:pending-)?attachment:\/\/)/.test(url);
}

/** react-markdown encodes non-ASCII destinations for use in browser URLs. */
export function workspaceAttachmentPath(url: string): string {
  if (!url.startsWith('.lvk/attachments/')) return url;
  try {
    return decodeURI(url);
  } catch {
    return url;
  }
}
