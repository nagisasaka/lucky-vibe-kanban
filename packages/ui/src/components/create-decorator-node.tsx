import {
  DecoratorNode,
  $createParagraphNode,
  $getNodeByKey,
  $createTextNode,
  $getState,
  $isElementNode,
  $setState,
  IS_BOLD,
  IS_ITALIC,
  IS_STRIKETHROUGH,
  $isRootOrShadowRoot,
  type DOMConversionMap,
  type DOMExportOutput,
  type LexicalNode,
  type NodeKey,
  type SerializedLexicalNode,
} from 'lexical';
import { markdownMarks } from '../lib/markdownDecoration';
import { useLexicalComposerContext } from '@lexical/react/LexicalComposerContext';

export interface GeneratedDecoratorNode<T> extends DecoratorNode<JSX.Element> {
  getData(): T;
}

export interface DecoratorNodeConfig<T> {
  type: string;
  component: React.ComponentType<{
    data: T;
    onDoubleClickEdit?: (event: React.MouseEvent) => void;
    onRemove?: (event: React.MouseEvent) => void;
  }>;
  source?: (data: T) => string;
  $edit?: (data: T) => LexicalNode;
  importDOM?: (createNode: (data: T) => LexicalNode) => DOMConversionMap;
  exportDOM?: (data: T) => HTMLElement;
  domStyle?: Partial<CSSStyleDeclaration>;
  inline?: boolean;
  keyboardSelectable?: boolean;
}

export function createDecoratorNode<T>({
  type,
  component: Component,
  source,
  $edit,
  importDOM,
  exportDOM,
  domStyle,
  inline = true,
  keyboardSelectable = true,
}: DecoratorNodeConfig<T>) {
  class Node extends DecoratorNode<JSX.Element> {
    constructor(
      private data: T,
      key?: NodeKey
    ) {
      super(key);
    }

    static getType(): string {
      return type;
    }

    static clone(node: Node): Node {
      return new Node(node.data, node.getKey());
    }

    static importJSON(json: SerializedLexicalNode & { data: T }): Node {
      return createNode(json.data);
    }

    exportJSON() {
      return { type, version: 1, data: this.getData() };
    }

    static importDOM(): DOMConversionMap | null {
      return importDOM?.(createNode) ?? null;
    }

    createDOM(): HTMLElement {
      const element = document.createElement(inline ? 'span' : 'div');
      if (domStyle) Object.assign(element.style, domStyle);
      return element;
    }

    updateDOM(): false {
      return false;
    }

    exportDOM(): DOMExportOutput {
      if (exportDOM) return { element: exportDOM(this.getData()) };
      const element = this.createDOM();
      element.textContent = this.getTextContent();
      return { element };
    }

    getData(): T {
      return this.getLatest().data;
    }

    getTextContent(): string {
      return source?.(this.getData()) ?? '';
    }

    decorate(): JSX.Element {
      let content = (
        <NodeComponent data={this.getData()} nodeKey={this.getKey()} />
      );
      const format = $getState(this, markdownMarks);
      if (format & IS_BOLD) content = <strong>{content}</strong>;
      if (format & IS_ITALIC) content = <em>{content}</em>;
      if (format & IS_STRIKETHROUGH) content = <del>{content}</del>;
      return content;
    }

    isInline(): boolean {
      return inline;
    }

    isKeyboardSelectable(): boolean {
      return keyboardSelectable;
    }
  }

  function createNode(data: T) {
    return new Node(data);
  }

  function isNode(node: LexicalNode | null | undefined): node is Node {
    return node instanceof Node;
  }

  function NodeComponent({ data, nodeKey }: { data: T; nodeKey: NodeKey }) {
    const [editor] = useLexicalComposerContext();
    const change = (event: React.MouseEvent, edit: boolean) => {
      event.preventDefault();
      event.stopPropagation();
      if (!editor.isEditable()) return;
      editor.update(() => {
        const node = $getNodeByKey(nodeKey);
        if (!isNode(node)) return;
        if (!edit) {
          node.remove();
          return;
        }
        if (inline) {
          const replacement =
            $edit?.(data) ?? $createTextNode(node.getTextContent());
          const format = $getState(node, markdownMarks);
          if ($isElementNode(replacement)) {
            for (const text of replacement.getAllTextNodes())
              text.setFormat(text.getFormat() | format);
          } else {
            $setState(replacement, markdownMarks, format);
          }
          node.replace(replacement).selectEnd();
          return;
        }
        const paragraph = $createParagraphNode();
        if ($isRootOrShadowRoot(node.getParent())) node.replace(paragraph);
        else {
          node.getTopLevelElement()?.insertAfter(paragraph);
          node.remove();
        }
        paragraph.selectEnd().insertRawText(node.getTextContent());
      });
    };
    return (
      <Component
        data={data}
        onDoubleClickEdit={source ? (event) => change(event, true) : undefined}
        onRemove={(event) => change(event, false)}
      />
    );
  }

  return { Node, createNode, isNode };
}
