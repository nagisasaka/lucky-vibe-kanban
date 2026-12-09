import { getMarkdownAlert } from '@vibe/ui/lib/markdownAlert';
import { createContext, memo, useContext, useId } from 'react';
import ReactMarkdown, { type Components, type Options } from 'react-markdown';
import rehypeRaw from 'rehype-raw';
import rehypeSanitize, { defaultSchema } from 'rehype-sanitize';
import { cn } from '@/shared/lib/utils';
import { markdownGrammar } from '@/shared/lib/markdownGrammar';
import { MarkdownReadingSurface } from '@vibe/ui/components/MarkdownReadingSurface';
import {
  isMarkdownAttachment,
  workspaceAttachmentPath,
} from '@vibe/ui/lib/markdownAttachments';
import { AttachmentMarkdownCard } from '@vibe/ui/components/attachment-node';
import {
  ImageMarkdownCard,
  type OpenImagePreviewOptions,
} from '@vibe/ui/components/image-node';
import {
  parsePrComment,
  PrCommentMarkdownCard,
} from '@vibe/ui/components/pr-comment-node';
import {
  parseComponentInfo,
  ComponentInfoMarkdownCard,
} from '@vibe/ui/components/component-info-node';
import { ImagePreviewDialog } from '@/shared/dialogs/wysiwyg/ImagePreviewDialog';
import { MermaidDiagram } from './MermaidDiagram';
import { ChatCode } from '@vibe/ui/components/ChatCode';
import type { PhrasingContent, Root } from 'mdast';
import { isMarkdownTableBreak } from '@vibe/ui/lib/markdownTable';

interface MarkdownPreviewProps {
  content: string;
  theme: 'light' | 'dark';
  className?: string;
  disableImages?: boolean;
  outline?: boolean;
  contentKey?: string;
  density?: 'document' | 'compact' | 'github';
  scoped?: boolean;
  renderMermaid?: boolean;
  resolveLocalLink?: (href: string) => (() => void) | undefined;
  findMatchingDiffPath?: (text: string) => string | null;
  onCodeClick?: (path: string) => void;
}

const sanitizedHtml: Options['rehypePlugins'] = [
  rehypeRaw,
  [rehypeSanitize, defaultSchema],
];

function tableCellBreak(node: PhrasingContent): PhrasingContent {
  if (node.type === 'html' && isMarkdownTableBreak(node.value)) {
    return { type: 'break', position: node.position };
  }
  if ('children' in node) node.children = node.children.map(tableCellBreak);
  return node;
}

function remarkTableBreaks() {
  return (tree: Root) => {
    function visit(node: Root | Root['children'][number]) {
      if (node.type === 'table') {
        for (const row of node.children) {
          for (const cell of row.children) {
            cell.children = cell.children.map(tableCellBreak);
          }
        }
      } else if (
        node.type === 'root' ||
        node.type === 'blockquote' ||
        node.type === 'listItem'
      ) {
        node.children.forEach(visit);
      } else if (node.type === 'list') {
        node.children.forEach(visit);
      }
    }
    visit(tree);
  };
}

const scopedGrammar = [...markdownGrammar, remarkTableBreaks];
const PreviewContext = createContext<MarkdownPreviewProps>({
  content: '',
  theme: 'light',
});
const openImagePreview = (options: OpenImagePreviewOptions) => {
  ImagePreviewDialog.show(options);
};

function labelText(children: React.ReactNode): string {
  if (typeof children === 'string' || typeof children === 'number')
    return String(children);
  if (Array.isArray(children)) return children.map(labelText).join('');
  if (children && typeof children === 'object' && 'props' in children) {
    return labelText(children.props.children);
  }
  return '';
}

const components: Components = {
  p: ({ children, node: _node, ...props }) => {
    // Keep the marker available to the shared reading surface and text copy.
    const parts = Array.isArray(children) ? children : [children];
    const first = parts[0];
    const alert =
      typeof first === 'string' ? getMarkdownAlert(first) : undefined;
    return (
      <p {...props}>
        {alert && typeof first === 'string' ? (
          <>
            <span>{alert.marker}</span>
            {first.slice(alert.marker.length)}
            {parts.slice(1)}
          </>
        ) : (
          children
        )}
      </p>
    );
  },
  a: function MarkdownLink({ children, node, href = '', title, ...props }) {
    const { scoped, content, resolveLocalLink } = useContext(PreviewContext);
    if (!scoped) {
      return (
        <a
          {...props}
          href={href}
          title={title}
          target="_blank"
          rel="noopener noreferrer"
        >
          {children}
        </a>
      );
    }
    if (
      node &&
      ('dataFootnoteRef' in node.properties ||
        'dataFootnoteBackref' in node.properties)
    ) {
      return (
        <a {...props} href={href}>
          {children}
        </a>
      );
    }
    const offset = node?.position?.start.offset;
    const marker = offset === undefined ? undefined : content[offset];
    if (marker !== '[' && marker !== '<') return <>{children}</>;
    if (isMarkdownAttachment(href)) {
      return (
        <AttachmentMarkdownCard
          data={{
            src: workspaceAttachmentPath(href),
            label: labelText(children),
          }}
        />
      );
    }
    if (/^https:\/\//i.test(href)) {
      return (
        <a
          href={href}
          title={title ?? href}
          target="_blank"
          rel="noopener noreferrer"
          onClick={(event) => event.stopPropagation()}
        >
          {children}
        </a>
      );
    }
    const openLocal = resolveLocalLink?.(href);
    return (
      <a
        role="link"
        title={title ?? href}
        aria-disabled={openLocal ? undefined : true}
        tabIndex={openLocal ? 0 : undefined}
        className={openLocal ? 'cursor-pointer' : 'cursor-not-allowed'}
        onClick={(event) => {
          event.preventDefault();
          event.stopPropagation();
          openLocal?.();
        }}
        onKeyDown={(event) => {
          if (event.key !== 'Enter' || !openLocal) return;
          event.preventDefault();
          event.stopPropagation();
          openLocal();
        }}
      >
        {children}
      </a>
    );
  },
  img: function MarkdownImage({ node: _node, alt = '', src = '', ...props }) {
    const { disableImages, scoped } = useContext(PreviewContext);
    if (disableImages) return null;
    if (!scoped) return <img {...props} src={src} alt={alt} />;
    return (
      <ImageMarkdownCard
        data={{ src: workspaceAttachmentPath(src), altText: alt }}
        options={{ openImagePreview }}
      />
    );
  },
  pre: function MarkdownCodeBlock({ children, node, ...props }) {
    const {
      scoped,
      renderMermaid = !scoped,
      theme,
      content,
    } = useContext(PreviewContext);
    const offset = node?.position?.start.offset;
    const child = Array.isArray(children) ? children[0] : children;
    const code =
      child && typeof child === 'object' && 'props' in child
        ? child.props
        : undefined;
    const fence =
      offset === undefined
        ? undefined
        : /^(?:`{3,}|~{3,})[ \t]*(\S+)([^\r\n]*)/.exec(content.slice(offset));
    const lang = fence?.[1];
    if (code && lang && code.className === 'language-' + lang) {
      const text = String(code.children).replace(/\n$/, '');
      if (lang === 'mermaid' && renderMermaid) {
        return (
          <div data-mermaid-preview="">
            <MermaidDiagram chart={text} theme={theme} />
          </div>
        );
      }
      if (scoped && !fence?.[2]?.trim()) {
        if (lang === 'gh-comment') {
          const data = parsePrComment(text);
          if (data) return <PrCommentMarkdownCard data={data} />;
        }
        if (lang === 'vk-component') {
          const data = parseComponentInfo(text);
          if (data) return <ComponentInfoMarkdownCard data={data} />;
        }
      }
    }
    return (
      <pre className="markdown-code-block" {...props}>
        {children}
      </pre>
    );
  },
  code: function MarkdownCode({ className, children, node, ...props }) {
    const { findMatchingDiffPath, onCodeClick, content, scoped } =
      useContext(PreviewContext);
    const language = /(?:^| )language-([^ ]+)/.exec(className ?? '')?.[1];
    const offset = node?.position?.start.offset;
    const inline =
      !language &&
      typeof children === 'string' &&
      offset !== undefined &&
      content[offset] === '`' &&
      !children.endsWith('\n');
    const code =
      scoped && !inline && typeof children === 'string'
        ? children.replace(/\n$/, '')
        : children;
    const path =
      inline && onCodeClick
        ? findMatchingDiffPath?.(children.trim())
        : undefined;
    return (
      <code
        className={cn(className, path && 'clickable-code')}
        data-language={scoped ? language : undefined}
        {...props}
      >
        {path ? (
          <button
            className="cursor-pointer"
            type="button"
            onClick={(event) => {
              event.stopPropagation();
              onCodeClick?.(path);
            }}
          >
            {children}
          </button>
        ) : language ? (
          <ChatCode code={String(code)} language={language} />
        ) : (
          code
        )}
      </code>
    );
  },
  input: ({ node: _node, type, checked, ...props }) => (
    <input
      {...props}
      type={type}
      checked={checked}
      readOnly={type === 'checkbox'}
    />
  ),
};

const scopedUrl = (url: string) => url;

export const MarkdownPreview = memo(function MarkdownPreview(
  props: MarkdownPreviewProps
) {
  const {
    content,
    className,
    outline,
    contentKey = content,
    density = 'document',
    scoped,
  } = props;
  const footnoteId = useId();
  return (
    <PreviewContext.Provider value={props}>
      <MarkdownReadingSurface contentKey={contentKey} outline={outline}>
        <div
          className={cn(
            'markdown-preview markdown-body',
            `markdown-body--${density}`,
            scoped && 'markdown-body--scoped',
            className
          )}
        >
          <ReactMarkdown
            remarkPlugins={scoped ? scopedGrammar : markdownGrammar}
            rehypePlugins={scoped ? undefined : sanitizedHtml}
            remarkRehypeOptions={
              scoped
                ? {
                    clobberPrefix: footnoteId + '-fn-',
                    handlers: {
                      break: () => ({
                        type: 'element',
                        tagName: 'br',
                        properties: {},
                        children: [],
                      }),
                    },
                  }
                : undefined
            }
            urlTransform={scoped ? scopedUrl : undefined}
            components={components}
          >
            {content}
          </ReactMarkdown>
        </div>
      </MarkdownReadingSurface>
    </PreviewContext.Provider>
  );
});
