import ReactMarkdown from 'react-markdown';
import { markdownGrammar } from '@/shared/lib/markdownGrammar';
const allowedElements = ['strong', 'em', 'code', 'del'];

/** Non-interactive inline text for disclosure headings. Never mounts a body editor. */
export function MarkdownInline({ content }: { content: string }) {
  return (
    <ReactMarkdown
      remarkPlugins={markdownGrammar}
      allowedElements={allowedElements}
      unwrapDisallowed
      skipHtml
    >
      {content}
    </ReactMarkdown>
  );
}
