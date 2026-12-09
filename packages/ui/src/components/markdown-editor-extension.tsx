import {
  $convertToMarkdownString,
  $generateNodesFromMarkdownString,
  MdastCommonMarkExtension,
  MdastExtension,
  MdastGfmExtension,
  MdastQuoteContainerExtension,
  MdastShortcutsExtension,
  type MdastNode,
  type MdastConfig,
  type MdastExportHandler,
  type RootContent,
} from '@lexical/mdast';
import { gfmFootnote } from 'micromark-extension-gfm-footnote';
import {
  gfmFootnoteFromMarkdown,
  gfmFootnoteToMarkdown,
} from 'mdast-util-gfm-footnote';
import {
  $getSelection,
  $isDecoratorNode,
  $isParagraphNode,
  $isRangeSelection,
  $isRootNode,
  $isTextNode,
  COMMAND_PRIORITY_BEFORE_EDITOR,
  configExtension,
  defineExtension,
  KEY_ENTER_COMMAND,
  type LexicalNode,
} from 'lexical';
import { $isTableNode } from '@lexical/table';
import { createDecoratorNode } from './create-decorator-node';
import { createImageNode } from './image-node';
import { attachmentMdast, createAttachmentNode } from './attachment-node';
import {
  $createPrCommentNode,
  PrCommentNode,
  parsePrComment,
} from './pr-comment-node';
import {
  $createComponentInfoNode,
  ComponentInfoNode,
  parseComponentInfo,
} from './component-info-node';
import { isMarkdownAttachment } from '../lib/markdownAttachments';
import { getMarkdownAlert } from '../lib/markdownAlert';
import { isMarkdownTableBreak } from '../lib/markdownTable';

const protectedBlock = createDecoratorNode({
  type: 'protected-markdown',
  inline: false,
  source: (data: string) => data,
  component: ({ data }) => (
    <pre className="markdown-code-block whitespace-pre-wrap">{data}</pre>
  ),
});

const footnote = createDecoratorNode({
  type: 'markdown-footnote-reference',
  source: (data: Extract<MdastNode, { type: 'footnoteReference' }>) =>
    '[^' + (data.label ?? data.identifier) + ']',
  component: ({ data }) => <sup>{data.label ?? data.identifier}</sup>,
});

export function $isMarkdownBlockDecorator(
  node: LexicalNode | null | undefined
) {
  return $isDecoratorNode(node) && !node.isInline();
}

const protectedBlocks = new WeakSet<MdastNode>();

function descendants(
  node: MdastNode,
  visit: (node: MdastNode, inCell: boolean) => void,
  inCell = false
) {
  visit(node, inCell);
  if ('children' in node) {
    node.children.forEach((child) =>
      descendants(child, visit, inCell || node.type === 'tableCell')
    );
  }
}

function listsCanMerge(previous: MdastNode | undefined, next: MdastNode) {
  return (
    previous?.type === 'list' &&
    next.type === 'list' &&
    Boolean(previous.ordered) === Boolean(next.ordered)
  );
}

/** The parser's offsets protect entire flow blocks, including container prefixes. */
function protectBlocks(blocks: RootContent[], source: string): RootContent[] {
  const definitions: Extract<MdastNode, { type: 'definition' }>[] = [];
  const result = blocks.map((block, index): RootContent => {
    let preserve = listsCanMerge(blocks[index - 1], block);
    descendants(block, (node, inCell) => {
      if (node.type === 'definition') {
        // Keep the original definition in place and let the official importer
        // still resolve references against its document-wide definition map.
        definitions.push(node);
        preserve = true;
      }
      if (
        node.type === 'footnoteDefinition' ||
        ('children' in node &&
          node.children.some((child, index) =>
            listsCanMerge(node.children[index - 1], child)
          )) ||
        // Lexical represents nested lists after the parent item's flow.
        // If source flow continues below one, importing it would reorder it.
        (node.type === 'listItem' &&
          node.children.slice(0, -1).some((child) => child.type === 'list')) ||
        (node.type === 'html' && !(inCell && isMarkdownTableBreak(node.value)))
      ) {
        preserve = true;
      }
    });
    if (!preserve) return block;
    const start = block.position?.start.offset;
    const end = block.position?.end.offset;
    if (start == null || end == null)
      throw new Error('Missing Markdown source range');
    const lineStart =
      Math.max(
        source.lastIndexOf('\n', start - 1),
        source.lastIndexOf('\r', start - 1)
      ) + 1;
    const raw = { type: 'html' as const, value: source.slice(lineStart, end) };
    protectedBlocks.add(raw);
    return raw;
  });
  return [...result, ...definitions];
}

function inlineLabel(node: MdastNode): string {
  if (node.type === 'image') return node.alt ?? '';
  if ('value' in node && typeof node.value === 'string') return node.value;
  return 'children' in node ? node.children.map(inlineLabel).join('') : '';
}

// GitHub and LVK recognise these markers literally at the top of a quote.
const $exportAlert: MdastExportHandler = (_node, context) => {
  const blocks = context.next();
  for (const quote of blocks) {
    if (quote.type !== 'blockquote') continue;
    const paragraph = quote.children[0];
    if (paragraph?.type !== 'paragraph') continue;
    const [first, next] = paragraph.children;
    if (first?.type !== 'text' || (next && next.type !== 'break')) continue;
    const alert = getMarkdownAlert(first.value);
    if (alert?.marker === first.value) {
      paragraph.children[0] = { type: 'html', value: alert.marker };
    }
  }
  return blocks;
};

export function createMarkdownEditorExtension({
  image,
  attachment,
  plainText,
}: {
  image: ReturnType<typeof createImageNode>;
  attachment: ReturnType<typeof createAttachmentNode>;
  plainText: boolean;
}) {
  const { ImageNode } = image;
  const { AttachmentNode } = attachment;
  // The from-markdown transform receives the full tree before Lexical's
  // import walk. Scope its source to one synchronous import. Passing a
  // pre-parsed tree would discard the official source-aware mappings.
  let source: string | undefined;
  function $parse(markdown: string): LexicalNode[] {
    const previous = source;
    source = markdown;
    try {
      return $generateNodesFromMarkdownString(markdown);
    } finally {
      source = previous;
    }
  }

  return {
    $parse,
    extension: defineExtension({
      name: '@vibe/markdown',
      register: plainText
        ? undefined
        : (editor) =>
            editor.registerCommand(
              KEY_ENTER_COMMAND,
              (event) => {
                if (
                  !event ||
                  event.shiftKey ||
                  event.metaKey ||
                  event.ctrlKey ||
                  event.altKey ||
                  event.isComposing ||
                  event.keyCode === 229 ||
                  editor.isComposing()
                )
                  return false;
                const selection = $getSelection();
                if (!$isRangeSelection(selection) || !selection.isCollapsed())
                  return false;
                const text = selection.anchor.getNode();
                if (
                  !$isTextNode(text) ||
                  text.getNextSibling() ||
                  selection.anchor.offset !== text.getTextContentSize()
                )
                  return false;
                const delimiter = text.getParent();
                if (
                  !$isParagraphNode(delimiter) ||
                  !$isRootNode(delimiter.getParent()) ||
                  delimiter.getChildrenSize() !== 1 ||
                  !text.getTextContent().includes('-')
                )
                  return false;
                const header = delimiter.getPreviousSibling();
                if (
                  !$isParagraphNode(header) ||
                  !header.getTextContent().includes('|') ||
                  !header
                    .getChildren()
                    .every((child) => $isTextNode(child) && !child.getFormat())
                )
                  return false;
                const [table, extra] = $parse(
                  header.getTextContent() + '\n' + delimiter.getTextContent()
                );
                if (!$isTableNode(table) || extra) return false;
                event.preventDefault();
                header.replace(table);
                delimiter.remove();
                table.selectEnd();
                return true;
              },
              COMMAND_PRIORITY_BEFORE_EDITOR
            ),
      nodes: [
        ImageNode,
        AttachmentNode,
        PrCommentNode,
        ComponentInfoNode,
        protectedBlock.Node,
        footnote.Node,
      ],
      dependencies: plainText
        ? []
        : [
            MdastCommonMarkExtension,
            MdastQuoteContainerExtension,
            MdastGfmExtension,
            MdastShortcutsExtension,
            configExtension(MdastExtension, {
              importPunctuation: 'cjk-friendly',
              exportPunctuation: 'strict-commonmark',
              inlineShortcutTypes: ['image'],
              // Lexical pins distinct patch versions of the micromark/compiler
              // types. The upstream footnote extensions use the same runtime API.
              micromarkExtensions: [
                gfmFootnote() as unknown as MdastConfig['micromarkExtensions'][number],
              ],
              mdastExtensions: [
                gfmFootnoteFromMarkdown() as unknown as MdastConfig['mdastExtensions'][number],
                {
                  transforms: [
                    (tree) => {
                      if (source !== undefined)
                        tree.children = protectBlocks(tree.children, source);
                    },
                  ],
                },
              ],
              toMarkdownExtensions: [gfmFootnoteToMarkdown()],
              importRules: [
                {
                  type: 'html',
                  $import: (node, ctx) =>
                    protectedBlocks.has(node)
                      ? protectedBlock.createNode(node.value)
                      : ctx.next(),
                },
                {
                  type: 'footnoteReference',
                  $import: (node) => footnote.createNode(node),
                },
                {
                  type: 'image',
                  $import: (node) =>
                    image.$createImageNode(
                      node.url,
                      node.alt ?? '',
                      node.title
                    ),
                },
                {
                  type: 'imageReference',
                  $import: (node, ctx) => {
                    const definition = ctx.getDefinition(node.identifier);
                    return definition
                      ? image.$createImageNode(
                          definition.url,
                          node.alt ?? '',
                          definition.title
                        )
                      : ctx.next();
                  },
                },
                {
                  type: 'link',
                  $import: (node, ctx) =>
                    isMarkdownAttachment(node.url)
                      ? attachment.$createAttachmentNode({
                          src: node.url,
                          label: inlineLabel(node),
                          title: node.title,
                          children: node.children,
                        })
                      : ctx.next(),
                },
                {
                  type: 'linkReference',
                  $import: (node, ctx) => {
                    const definition = ctx.getDefinition(node.identifier);
                    return definition && isMarkdownAttachment(definition.url)
                      ? attachment.$createAttachmentNode({
                          src: definition.url,
                          label: inlineLabel(node),
                          title: definition.title,
                          children: node.children,
                        })
                      : ctx.next();
                  },
                },
                {
                  type: 'code',
                  $import: (node, ctx) => {
                    if (node.lang === 'gh-comment' && !node.meta) {
                      const data = parsePrComment(node.value);
                      if (data) return $createPrCommentNode(data);
                    }
                    if (node.lang === 'vk-component' && !node.meta) {
                      const data = parseComponentInfo(node.value);
                      if (data) return $createComponentInfoNode(data);
                    }
                    return ctx.next();
                  },
                },
              ],
              exportRules: [
                {
                  type: 'paragraph',
                  $export: (node, ctx) =>
                    $isParagraphNode(node) &&
                    node.getChildrenSize() === 0 &&
                    ($isMarkdownBlockDecorator(node.getPreviousSibling()) ||
                      $isMarkdownBlockDecorator(node.getNextSibling()))
                      ? []
                      : ctx.next(),
                },
                { type: 'quote', $export: $exportAlert },
                { type: 'quote-container', $export: $exportAlert },
                {
                  type: protectedBlock.Node,
                  $export: (node) => ({ type: 'html', value: node.getData() }),
                },
                { type: footnote.Node, $export: (node) => node.getData() },
                {
                  type: ImageNode,
                  $export: (node) => {
                    const { src, altText, title } = node.getData();
                    return { type: 'image', url: src, alt: altText, title };
                  },
                },
                {
                  type: AttachmentNode,
                  $export: (node) => attachmentMdast(node.getData()),
                },
                {
                  type: PrCommentNode,
                  $export: (node) => ({
                    type: 'code',
                    lang: 'gh-comment',
                    value: JSON.stringify(node.getData(), null, 2),
                  }),
                },
                {
                  type: ComponentInfoNode,
                  $export: (node) => ({
                    type: 'code',
                    lang: 'vk-component',
                    value: JSON.stringify(node.getData()),
                  }),
                },
              ],
            }),
          ],
    }),
  };
}

export function $serializeMarkdown() {
  return $convertToMarkdownString().replace(/\n$/, '');
}
