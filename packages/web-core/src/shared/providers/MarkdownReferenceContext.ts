import { createContext } from 'react';

// A containing view may handle references to its own records in scoped Markdown.
export const MarkdownReferenceContext = createContext<
  ((href: string) => (() => void) | undefined) | undefined
>(undefined);
