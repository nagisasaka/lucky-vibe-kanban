import { MarkdownReferenceContext } from '@/shared/providers/MarkdownReferenceContext';
import { isScopedExternalMarkdownUrl } from '@vibe/ui/lib/markdownLinks';
import { getMarkdownAlert } from '@vibe/ui/lib/markdownAlert';
import { createContext, memo, useContext, useId, useMemo } from 'react';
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
import { isClosedMarkdownFence } from '@vibe/ui/lib/markdownFence';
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
  renderMermaid?: boolean | 'closed';
  resolveLocalLink?: (href: string) => (() => void) | undefined;
  findMatchingDiffPath?: (text: string) => string | null;
  onCodeClick?: (path: string) => void;
}

type HtmlRoot = Parameters<ReturnType<typeof rehypeRaw>>[0];

function scopeFragmentIds(prefix: string, sanitized: boolean) {
  return (tree: HtmlRoot) => {
    const elements: Extract<
      HtmlRoot['children'][number],
      { type: 'element' }
    >[] = [];
    const targets = new Map<string, string>();
    let footnoteLabel: string | undefined;
    function visit(
      parent: HtmlRoot | (typeof elements)[number],
      inFootnotes = false
    ) {
      for (const child of parent.children) {
        if (child.type !== 'element') continue;
        elements.push(child);
        const { properties } = child;
        const footnotes = inFootnotes || 'dataFootnotes' in properties;
        for (const key of ['id', 'name']) {
          const original = properties[key];
          if (typeof original !== 'string') continue;
          const id = prefix + elements.length + '-' + key;
          if (!targets.has(original)) targets.set(original, id);
          if (footnotes && /^(?:user-content-)?footnote-label$/.test(original))
            footnoteLabel = id;
          properties[key] = id;
        }
        visit(child, footnotes);
      }
    }
    visit(tree);
    const resolve = (id: string) =>
      targets.get(sanitized ? 'user-content-' + id : id) ?? targets.get(id);
    for (const { properties } of elements) {
      if (
        typeof properties.href === 'string' &&
        properties.href.startsWith('#')
      ) {
        const fragment = properties.href.slice(1);
        let target = resolve(fragment);
        if (!target) {
          try {
            target = resolve(decodeURIComponent(fragment));
          } catch {
            // Invalid percent escapes have no decoded target.
          }
        }
        if (target) properties.href = '#' + target;
      }
      for (const key of ['ariaDescribedBy', 'ariaLabelledBy']) {
        const references = properties[key];
        if (!Array.isArray(references)) continue;
        properties[key] = references.map(
          (id) =>
            ('dataFootnoteRef' in properties &&
            /^(?:user-content-)?footnote-label$/.test(String(id))
              ? footnoteLabel
              : resolve(String(id))) ?? id
        );
      }
    }
  };
}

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
    const { scoped, resolveLocalLink } = useContext(PreviewContext);
    const resolveReference = useContext(MarkdownReferenceContext);
    if (
      href.startsWith('#') &&
      (!scoped ||
        (node &&
          ('dataFootnoteRef' in node.properties ||
            'dataFootnoteBackref' in node.properties)))
    ) {
      return (
        <a {...props} href={href} onClick={(event) => event.stopPropagation()}>
          {children}
        </a>
      );
    }
    if (!scoped) {
      return (
        <a
          {...props}
          href={href}
          title={href || title}
          target="_blank"
          rel="noopener noreferrer"
        >
          {children}
        </a>
      );
    }
    if (isMarkdownAttachment(href)) {
      return (
        <AttachmentMarkdownCard
          labelContent={children}
          data={{
            src: workspaceAttachmentPath(href),
            label: labelText(children),
          }}
        />
      );
    }
    const openReference = resolveReference?.(href);
    if (openReference || isScopedExternalMarkdownUrl(href)) {
      return (
        <a
          href={href}
          title={href}
          target="_blank"
          rel="noopener noreferrer"
          onClick={(event) => {
            event.stopPropagation();
            if (
              openReference &&
              !event.ctrlKey &&
              !event.metaKey &&
              !event.altKey &&
              !event.shiftKey
            ) {
              event.preventDefault();
              openReference();
            }
          }}
        >
          {children}
        </a>
      );
    }
    const openLocal = resolveLocalLink?.(href);
    return (
      <a
        role="link"
        title={href}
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
      const closed =
        offset !== undefined &&
        node?.position?.end.offset !== undefined &&
        isClosedMarkdownFence(content.slice(offset, node.position.end.offset));
      if (
        lang === 'mermaid' &&
        (renderMermaid === true || (renderMermaid === 'closed' && closed))
      ) {
        return (
          <div data-mermaid-preview="">
            <MermaidDiagram chart={text} theme={theme} />
          </div>
        );
      }
      if (scoped && !fence?.[2]?.trim() && closed) {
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
  const fragmentPrefix = 'markdown-' + useId() + '-';
  const rehypePlugins = useMemo<Options['rehypePlugins']>(() => {
    const scope = () => scopeFragmentIds(fragmentPrefix, !scoped);
    return scoped
      ? [scope]
      : [rehypeRaw, [rehypeSanitize, defaultSchema], scope];
  }, [fragmentPrefix, scoped]);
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
            rehypePlugins={rehypePlugins}
            remarkRehypeOptions={
              scoped
                ? {
                    clobberPrefix: fragmentPrefix,
                    handlers: {
                      break: () => ({
                        type: 'element',
                        tagName: 'br',
                        properties: {},
                        children: [],
                      }),
                    },
                  }
                : { clobberPrefix: fragmentPrefix }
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
