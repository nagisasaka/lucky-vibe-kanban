import {
  $getRoot,
  $isElementNode,
  $createParagraphNode,
  $createTextNode,
  type LexicalNode,
} from 'lexical';

/** The literal composer recognises only the attachment tokens supplied by LVK. */
const attachmentToken =
  /(!?)\[((?:\\.|[^\]\\])*)\]\((?:<([^<>\n]+)>|([^\s)]+))\)/g;

export function $getPlainText(): string {
  const read = (node: LexicalNode): string =>
    $isElementNode(node)
      ? node.getChildren().map(read).join('')
      : node.getTextContent();
  return $getRoot().getChildren().map(read).join('\n');
}

export function $setPlainText(
  value: string,
  createAttachment: (
    url: string,
    label: string,
    image: boolean
  ) => LexicalNode | undefined
) {
  const paragraph = $createParagraphNode();
  let end = 0;
  for (const match of value.matchAll(attachmentToken)) {
    const [token, image, label, angleUrl, url] = match;
    const node = createAttachment(
      angleUrl ?? url,
      label.replace(/\\([\\[\]])/g, '$1'),
      Boolean(image)
    );
    if (!node) continue;
    if (match.index > end)
      paragraph.append($createTextNode(value.slice(end, match.index)));
    paragraph.append(node);
    end = match.index + token.length;
  }
  if (end < value.length) paragraph.append($createTextNode(value.slice(end)));
  $getRoot().clear().append(paragraph);
}
