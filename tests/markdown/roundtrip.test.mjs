import assert from 'node:assert/strict';
import { test } from 'node:test';
import { build } from 'esbuild';
import { createRequire } from 'node:module';
import { pathToFileURL } from 'node:url';

const [{ text }] = (await build({
  entryPoints: ['tests/markdown/roundtrip.fixture.ts'],
  bundle: true,
  platform: 'node',
  format: 'cjs',
  jsx: 'automatic',
  write: false,
  nodePaths: ['packages/web-core/node_modules', 'packages/ui/node_modules'],
})).outputFiles;
const compiled = { exports: {} };
new Function('require', 'module', 'exports', text)(createRequire(import.meta.url), compiled, compiled.exports);
const { roundTrip } = compiled.exports;
const requireWeb = createRequire(new URL('../../packages/web-core/package.json', import.meta.url));
const { unified } = await import(pathToFileURL(requireWeb.resolve('unified')));
const { default: remarkParse } = await import(pathToFileURL(requireWeb.resolve('remark-parse')));
const { default: remarkGfm } = await import(pathToFileURL(requireWeb.resolve('remark-gfm')));
const { default: cjk } = await import(pathToFileURL(requireWeb.resolve('remark-cjk-friendly')));
const { default: strike } = await import(pathToFileURL(requireWeb.resolve('remark-cjk-friendly-gfm-strikethrough/parseOnly')));
const gfm = unified().use(remarkParse).use(remarkGfm).use(cjk).use(strike);
const parse = (text) => JSON.parse(JSON.stringify(gfm.parse(text), (key, value) => key === 'position' ? undefined : value));

function edited(source) {
  const result = roundTrip(source, true);
  assert.equal(roundTrip(result), result, 'second save should be stable');
  return result;
}

for (const marker of ['DECISION', 'NOTE', 'TIP', 'IMPORTANT', 'WARNING', 'CAUTION']) {
  test(`${marker}, nested quote and hard/soft breaks survive editing`, () => {
    const source = `> [!${marker}]\n> 日本語の判断事項\n> ソフト改行\n> HardOne  \n> HardTwo\n>\n> 複数段落の補足\n>\n> > **人間の意図**\n> > 通常引用を保つ`;
    const result = edited(source);
    assert.deepEqual(parse(result).children[0], parse(source).children[0]);
    assert.ok(result.includes(`> [!${marker}]`), result);
  });
}

test('GFM tables retain alignment, empty cells, escaped pipes, and line breaks', () => {
  const source = 'Name | Empty | Description\n:--- | :---: | ---:\na \\| b | | `c\\|d`<br>next\nsecond | | |';
  const result = edited(source);
  assert.deepEqual(parse(result).children[0], parse(source).children[0]);
});

test('reference labels, image titles, and unused definitions retain meaning', () => {
  const source = '[Doc][d] ![Example][image]\n\n[d]: <https://example.test/a> "Docs"\n[image]: <https://example.test/b> "Image"\n[unused]: /elsewhere';
  const result = edited(source);
  const [link, , image] = parse(result).children[0].children;
  assert.deepEqual([link.type, link.url, link.title], ['link', 'https://example.test/a', 'Docs']);
  assert.deepEqual([image.type, image.url, image.title, image.alt], ['image', 'https://example.test/b', 'Image', 'Example']);
  assert.ok(result.includes('[unused]: /elsewhere'));
});

test('unsupported HTML in containers and footnote definitions stay intact', () => {
  const source = 'A reference[^n].\n\n> A quote\n>\n> <aside>Raw</aside>\n\n1. Item\n\n   Second with <kbd>Key</kbd>.\n\n[^n]: **note**\n\n    with a second paragraph';
  const result = edited(source);
  assert.deepEqual(parse(result).children.slice(0, -1), parse(source).children);
  assert.ok(result.startsWith(source + '\n'), result);
});

test('Japanese emphasis keeps natural source in CJK-friendly GFM', () => {
  const source = '**日本語。**本文と*強調。*続きと~~削除。~~本文';
  const result = edited(source);
  assert.ok(result.startsWith(source + '\n'));
  assert.doesNotMatch(result, /&#[xX]?[\da-fA-F]+;/);
  assert.deepEqual(parse(result).children[0].children.map((node) => node.type), [
    'strong', 'text', 'emphasis', 'text', 'delete', 'text',
  ]);
});

test('fences keep content and metadata and LVK attachments keep scoped destinations', () => {
  const source = '~~~sql title=query\n  select 1;  \n~~~\n\n[**Report**](<.lvk/attachments/report (1).pdf> "Title")\n\n![Photo](attachment://one "Photo title")\n\n```vk-component\n{"framework":"react","component":"Test","htmlPreview":"<p>Test</p>"}\n```';
  const result = edited(source);
  assert.deepEqual(parse(result).children.slice(0, -1), parse(source).children);
});


test('list ordering and task state survive editing in another paragraph', () => {
  const sources = [
    '- outer\n  - nested\n\n  Continuation after nested list.',
    '+ left\n\n- right',
    '1. First\n\n3) Second',
    '- [x] done\n- [ ] next\n  - subitem',
  ];
  for (const source of sources) {
    assert.deepEqual(parse(edited(source)).children.slice(0, -1), parse(source).children, source);
  }
});

test('footnotes inside quotes and lists remain linked after another block is edited', () => {
  const source = '> Quote[^quoted]\n>\n> [^quoted]: A quoted note\n\n- List[^listed]\n\n  [^listed]: A list note\n\nBoth notes[^quoted][^listed].';
  const result = edited(source);
  assert.deepEqual(parse(result).children.slice(0, -1), parse(source).children);
  assert.ok(result.startsWith(source + '\n'));
});

test('list thematic breaks do not become setext headings', () => {
  const source = '- a\n\n  ---';
  const result = edited(source);
  assert.equal(parse(result).children[0].children[0].children[1].type, 'thematicBreak');
});

test('unfinished HTML stays literal and cannot absorb a following edit', () => {
  const source = '<textarea>Existing';
  assert.equal(roundTrip(source), source);
  assert.throws(() => roundTrip(source, true), /unfinished Markdown block/);
});

test('attachment and image marks and formatted labels survive unrelated edits', () => {
  const source = '~~[**report**](.lvk/attachments/test.pdf)~~ and **![image](attachment://one)**';
  assert.deepEqual(parse(edited(source)).children[0], parse(source).children[0]);
});

test('formatting stays around inline HTML and footnote references', () => {
  const source = '手順: **保存は <kbd>Ctrl</kbd>+<kbd>S</kbd> で行う**\n\n~~text <span>x</span>~~\n\n**note[^1]**\n\n[^1]: note';
  const result = edited(source);
  assert.ok(result.startsWith(source + '\n'), result);
});

test('autolinking leaves code and existing link destinations intact', () => {
  const source = '`https://example.test/code` [www.example.test](https://example.test/target "label")\n\n```txt\nhttp://example.test/code\n```';
  assert.deepEqual(parse(edited(source)).children.slice(0, -1), parse(source).children);
});
