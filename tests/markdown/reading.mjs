import assert from 'node:assert/strict';
import { checkConversation } from './conversation.mjs';
import { checkHeadingHierarchy } from './headings.mjs';
import { build } from '../build-fixture.mjs';
import { chromium, expect } from '@playwright/test';
import { createRequire } from 'node:module';
import { readFile, mkdir, writeFile } from 'node:fs/promises';
import { execFileSync } from 'node:child_process';
const root = process.cwd();
const output = `${root}/.build/markdown-reading-review`;
await mkdir(output, { recursive: true });
const require = createRequire(`${root}/packages/web-core/package.json`);
const baseline = process.env.MARKDOWN_BASELINE;
const bundle = await build({
  entryPoints: ['tests/markdown/reading.fixture.tsx'],
  bundle: true,
  write: false,
  format: 'iife',
  jsx: 'automatic',
  alias: { '@': `${root}/packages/web-core/src` },
  nodePaths: [`${root}/packages/web-core/node_modules`],
  loader: { '.css': 'empty', '.woff2': 'empty', '.woff': 'empty' },
  define: { 'import.meta.env': '{}' },
  plugins: baseline
    ? [
        {
          name: 'pinned-baseline',
          setup(build) {
            build.onLoad({ filter: /\.(tsx|ts)$/ }, (args) => {
              const relative = args.path.slice(root.length + 1);
              if (!relative.startsWith('packages/')) return;
              try {
                return {
                  contents: execFileSync(
                    'git',
                    ['show', `${baseline}:${relative}`],
                    { encoding: 'utf8', stdio: ['ignore', 'pipe', 'ignore'] }
                  ),
                  loader: args.path.endsWith('tsx') ? 'tsx' : 'ts',
                };
              } catch {
                return;
              }
            });
          },
        },
      ]
    : [],
});
const config = require('tailwindcss/loadConfig')(
  `${root}/packages/local-web/tailwind.new.config.js`
);
const rawCss = baseline
  ? execFileSync(
      'git',
      ['show', `${baseline}:packages/web-core/src/app/styles/new/index.css`],
      { encoding: 'utf8' }
    )
  : await readFile('packages/web-core/src/app/styles/new/index.css', 'utf8');
const css = await require('postcss')([
  require('tailwindcss')({
    ...config,
    content: [
      `${root}/packages/{ui,web-core}/src/**/*.{tsx,ts}`,
      `${root}/tests/markdown/*.tsx`,
    ],
  }),
]).process(rawCss.replace(/^@(import|config).*$/gm, ''), { from: undefined });
const browser = await chromium.launch({
  headless: true,
  args: ['--no-sandbox'],
});
const measurements = [];
try {
  const page = await browser.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  await page.route('https://fixture.invalid/**', (r) =>
    r.fulfill({ contentType: 'text/html', body: '<div id="root"></div>' })
  );
  await page.goto('https://fixture.invalid');
  await page.addStyleTag({ content: css.css });
  await page.addScriptTag({ content: bundle.outputFiles[0].text });
  await expect(page.locator('#lexical h1')).toHaveCount(1);
  if (process.env.MARKDOWN_HEADINGS) await checkHeadingHierarchy(page);
  if (process.env.MARKDOWN_CONVERSATION) await checkConversation(page);
  if (!baseline) {
    await expect(
      page.locator('#lexical [data-markdown-alert="decision"]')
    ).toHaveCount(1);
    await expect(
      page.locator('#preview [data-markdown-alert="decision"]')
    ).toHaveCount(1);
    assert.deepEqual(await page.evaluate(() => window.changes), []);
  }
  for (const dark of [false, true]) {
    await page.evaluate((d) => {
      document.documentElement.classList.toggle('dark', d);
      window.setTheme(d ? 'dark' : 'light');
    }, dark);
    for (const width of [780, 1600]) {
      await page.setViewportSize({ width, height: 1000 });
      await page.locator('#lexical').evaluate((e) => (e.scrollTop = 0));
      await page.locator('#preview').evaluate((e) => (e.scrollTop = 0));
      if (!baseline) {
        const inlineStyles = [];
        for (const selector of [
          '#lexical :not(pre) > code',
          '#preview :not(pre) > code:not(.markdown-code-block)',
        ]) {
          const code = page.locator(selector).filter({ hasText: 'src/example.ts' }).first();
          await expect(code).toBeVisible();
          inlineStyles.push(await code.evaluate((el) => {
            const style = getComputedStyle(el);
            return { font: style.fontFamily, size: style.fontSize,
              background: getComputedStyle(el.closest('code') ?? el).backgroundColor };
          }));
        }
        assert.deepEqual(inlineStyles[0], inlineStyles[1]);
        for (const id of ['lexical', 'preview']) {
          assert.equal(
            await page.locator(`#${id} [data-markdown-alert]`).count(),
            6
          );
          const normal = page
            .locator(`#${id} blockquote`)
            .filter({ hasText: '人間の意図' });
          assert.equal(await normal.getAttribute('data-markdown-alert'), null);
          const geometry = await page
            .locator(`#${id} .markdown-body`)
            .evaluate((e) => ({
              font: getComputedStyle(e).fontSize,
              line: getComputedStyle(e).lineHeight,
              width: e.clientWidth,
              scroll: e.scrollWidth,
              quote: getComputedStyle(
                e.querySelector('[data-markdown-alert="decision"]')
              ).borderLeftColor,
              warning: getComputedStyle(
                e.querySelector('[data-markdown-alert="warning"]')
              ).borderLeftColor,
            }));
          assert.equal(geometry.font, '17px');
          assert.ok(
            geometry.scroll <= geometry.width + 1,
            JSON.stringify(geometry)
          );
          assert.notEqual(geometry.quote, geometry.warning);
          measurements.push({ dark, width, id, ...geometry });
        }
      }
      if (width === 780) {
        await page.locator('#issue').screenshot({
          path: `${output}/${baseline ? 'before' : 'after'}-issue-${dark ? 'dark' : 'light'}.png`,
        });
        await page.evaluate(() => window.scrollTo(0, 0));
      }
      await page.screenshot({
        path: `${output}/${baseline ? 'before' : 'after'}-${width}-${dark ? 'dark' : 'light'}.png`,
      });
    }
  }
  if (!baseline) {
    await page.evaluate(() =>
      Object.defineProperty(navigator, 'clipboard', {
        configurable: true,
        value: {
          writeText: async (value) => {
            window.copiedMarkdown = value;
          },
        },
      })
    );
    await page
      .locator('#lexical')
      .getByRole('button', { name: 'Markdownとしてコピー', exact: true })
      .click();
    assert.equal(
      await page.evaluate(() => window.copiedMarkdown),
      await page.evaluate(() => window.source)
    );
    // Duplicate Japanese headings target distinct nodes; only the selected pane moves.
    await page.locator('#lexical nav > button').click();
    await page
      .locator('#lexical nav li button')
      .filter({ hasText: '日本語の見出し' })
      .nth(1)
      .click();
    assert.ok(await page.locator('#lexical').evaluate((e) => e.scrollTop > 0));
    assert.equal(
      await page.locator('#preview').evaluate((e) => e.scrollTop),
      0
    );
    assert.equal(await page.evaluate(() => location.hash), '');
    assert.equal(
      await page.evaluate(() => document.activeElement.textContent),
      '日本語の見出し'
    );
    assert.deepEqual(await page.evaluate(() => window.changes), []);
    await page.evaluate(() => window.switchDocument());
    await expect(page.locator('#lexical nav > button')).toHaveAttribute(
      'aria-expanded',
      'false'
    );
    // TOC doesn't enter Issue editing or cause an autosave.
    await page.locator('#issue nav > button').click();
    await page.locator('#issue nav li button').last().click();
    await expect(page.locator('#issue [contenteditable]')).toHaveCount(0);
    assert.equal(await page.evaluate(() => window.issueChanges), undefined);
    // Existing safe links and file action retain their behavior.
    await page.locator('#lexical').evaluate((e) => (e.scrollTop = 0));
    assert.equal(
      await page
        .locator('#lexical a')
        .filter({ hasText: '安全なリンク' })
        .getAttribute('rel'),
      'noopener noreferrer'
    );
    assert.equal(
      await page
        .locator('#lexical a')
        .filter({ hasText: '危険なリンク' })
        .getAttribute('href'),
      null
    );
    await page.locator('#lexical .clickable-code').last().click();
    assert.equal(
      await page.evaluate(() => window.fileOpened),
      'src/example.ts'
    );
    // Switching to editing restores the literal marker and removes display decorations.
    await page.evaluate(() => window.setEditing(true));
    await expect(page.locator('#lexical nav')).toHaveCount(0);
    await expect(page.locator('#lexical [data-markdown-alert]')).toHaveCount(0);
    await expect(page.locator('#lexical [contenteditable]')).toContainText(
      '[!DECISION]'
    );
    await page.locator('#lexical [contenteditable]').click();
    await page.keyboard.press('Control+End');
    await page.keyboard.type(' EDIT');
    await expect
      .poll(() => page.evaluate(() => window.currentValue))
      .toContain('EDIT');
    assert.ok(
      (await page.evaluate(() => window.currentValue)).includes('> [!DECISION]')
    );
    await page.evaluate(() => window.setEditing(false));
    await expect(
      page.locator('#lexical [data-markdown-alert="decision"]')
    ).toHaveCount(1);
    // Fewer headings removes the outline and obsolete references.
    await page.evaluate(() =>
      window.changeBody('## 短い本文\n\n> [!DECISION]\n> 判断してください')
    );
    await expect(page.locator('#lexical nav')).toHaveCount(0);
    await expect(page.locator('#preview nav')).toHaveCount(0);
    assert.equal(
      await page
        .locator('#composer [contenteditable]')
        .evaluate((e) => getComputedStyle(e).fontSize),
      '16px'
    );
    // Existing attachment control still uses local metadata and opens its scoped URL.
    await page.evaluate(() => {
      window.open = (url, target, features) => {
        window.openedAttachment = { url, target, features };
        return null;
      };
      window.changeBody(window.sourceAttachment);
    });
    await page
      .locator('#lexical [role="button"]')
      .filter({ hasText: 'sample.txt' })
      .click();
    assert.deepEqual(await page.evaluate(() => window.openedAttachment), {
      url: 'https://fixture.invalid/sample.txt',
      target: '_blank',
      features: 'noopener,noreferrer',
    });
    // Existing sanitized details stays interactive; its closed heading isn't in the TOC.
    await page.evaluate(() =>
      window.changeBody(
        '## 表示1\n\n## 表示2\n\n<details><summary>補足</summary>\n\n## 補足見出し\n\n</details>'
      )
    );
    await expect(page.locator('#preview nav')).toHaveCount(0);
    await page.locator('#preview summary').click();
    await expect(page.locator('#preview nav > button')).toHaveCount(1);
    await page.locator('#preview nav > button').focus();
    await page.keyboard.press('Enter');
    await expect(page.locator('#preview nav li')).toHaveCount(3);
    assert.equal(await page.evaluate(() => location.hash), '');
    // Unknown labels and markers in prose/code are ordinary text, not inferred alerts.
    await page.evaluate(() =>
      window.changeBody(
        '> [!UNKNOWN]\n> ordinary\n\n\x60[!DECISION]\x60\n\n> [!DECISION] inline prose'
      )
    );
    await expect(page.locator('#lexical [data-markdown-alert]')).toHaveCount(0);
    await expect(page.locator('#preview [data-markdown-alert]')).toHaveCount(0);
  }
  // Layout regressions use the same authored Markdown in both real renderers.
  // This inert fixture uses bg-primary; it is not the authenticated Issue pane's bg-secondary.
  await page.evaluate(() => {
    window.changes = [];
    window.changeBody(window.lineBreakSource);
  });
  await expect(page.locator('#preview')).toContainText('SoftOne');
  await expect(page.locator('#lexical')).toContainText('SoftOne');
  await expect(page.locator('#preview [data-markdown-alert]')).toHaveCount(6);
  await expect(page.locator('#lexical [data-markdown-alert]')).toHaveCount(6);
  const linePositions = async (id) =>
    page.locator(`#${id}`).evaluate((root) => {
      const y = (token) => {
        const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
        while (walker.nextNode()) {
          const node = walker.currentNode;
          const start = node.textContent.indexOf(token);
          if (start < 0) continue;
          const range = document.createRange();
          range.setStart(node, start);
          range.setEnd(node, start + token.length);
          return range.getBoundingClientRect().top;
        }
        throw Error(`Missing token: ${token}`);
      };
      const alerts = [...root.querySelectorAll('[data-markdown-alert]')].map(
        (quote) => {
          const first = quote.querySelector('p');
          const type = quote.getAttribute('data-markdown-alert').toUpperCase();
          return {
            type,
            markerHidden:
              getComputedStyle(quote.querySelector('[data-alert-marker]'))
                .display === 'none',
            softDelta: y(`${type}Second`) - y(`${type}First`),
            paragraphDelta: y(`${type}Paragraph`) - y(`${type}First`),
            // A hidden marker + its newline must not leave an extra rendered first line.
            firstLineOffset: first
              ? y(`${type}First`) - first.getBoundingClientRect().top
              : null,
            lineHeight: parseFloat(getComputedStyle(quote).lineHeight),
          };
        }
      );
      return {
        softDelta: y('SoftTwo') - y('SoftOne'),
        hardDelta: y('HardTwo') - y('HardOne'),
        quoteDelta: y('QuoteTwo') - y('QuoteOne'),
        alerts,
      };
    });
  for (const dark of [false, true]) {
    await page.evaluate((d) => {
      document.documentElement.classList.toggle('dark', d);
      window.setTheme(d ? 'dark' : 'light');
    }, dark);
    for (const width of [780, 1600]) {
      await page.setViewportSize({ width, height: 1400 });
      for (const id of ['lexical', 'preview'])
        await page.locator(`#${id}`).evaluate((e) => (e.scrollTop = 0));
      const lexical = await linePositions('lexical');
      const preview = await linePositions('preview');
      measurements.push({
        sample: 'line-breaks',
        dark,
        width,
        lexical,
        preview,
      });
      if (!baseline) {
        assert.equal(preview.softDelta, 0);
        assert.equal(preview.quoteDelta, 0);
        assert.ok(preview.hardDelta > 0);
        assert.ok(lexical.softDelta > 0);
        assert.ok(lexical.quoteDelta > 0);
        assert.ok(lexical.hardDelta > 0);
        for (const a of preview.alerts) {
          assert.ok(a.markerHidden);
          assert.equal(a.softDelta, 0);
          assert.ok(a.paragraphDelta > 0);
          assert.ok(a.firstLineOffset < a.lineHeight, JSON.stringify(a));
        }
        for (const a of lexical.alerts) {
          assert.ok(a.markerHidden);
          assert.ok(a.softDelta > 0);
        }
        assert.deepEqual(await page.evaluate(() => window.changes), []);
      }
      await page.screenshot({
        path: `${output}/${baseline ? 'before' : 'after'}-breaks-${width}-${dark ? 'dark' : 'light'}.png`,
      });
      // Investigation-only border-color candidate; never changes product/background CSS.
      if (!baseline && width === 780) {
        const candidate = await page.addStyleTag({
          content: `.markdown-body blockquote[data-markdown-alert='decision'] { border-inline-start-color: ${dark ? '#2dd4bf' : '#0f766e'}; }`,
        });
        await page.screenshot({
          path: `${output}/candidate-teal-${dark ? 'dark' : 'light'}.png`,
        });
        await candidate.evaluate((e) => e.remove());
      }
    }
  }
  if (!baseline) {
    await page
      .locator('#lexical')
      .getByRole('button', { name: 'Markdownとしてコピー', exact: true })
      .click();
    assert.equal(
      await page.evaluate(() => window.copiedMarkdown),
      await page.evaluate(() => window.lineBreakSource)
    );
    // Changing identity and theme re-runs decoration without changing authored content.
    await page.evaluate(() => {
      window.switchDocument('breaks-rerender');
      window.setEditing(true);
    });
    await expect(page.locator('#lexical [data-markdown-alert]')).toHaveCount(0);
    await page.locator('#lexical [contenteditable]').click();
    await page.keyboard.press('Control+End');
    await page.keyboard.type(' EDITED');
    await expect
      .poll(() => page.evaluate(() => window.currentValue))
      .toContain('EDITED');
    const saved = await page.evaluate(() => window.currentValue);
    for (const type of [
      'DECISION',
      'IMPORTANT',
      'NOTE',
      'TIP',
      'WARNING',
      'CAUTION',
    ])
      assert.ok(saved.includes(`> [!${type}]`));
    assert.ok(saved.includes('HardOne  \nHardTwo'));
    await page.evaluate(() => {
      window.setEditing(false);
      window.changeBody('Reload placeholder');
    });
    await expect(page.locator('#preview')).toContainText('Reload placeholder');
    await page.evaluate((saved) => window.changeBody(saved), saved);
    await expect(page.locator('#lexical [data-markdown-alert]')).toHaveCount(6);
    await expect(page.locator('#preview [data-markdown-alert]')).toHaveCount(6);
    const restored = await linePositions('preview');
    assert.equal(restored.softDelta, 0);
    assert.ok(restored.hardDelta > 0);
    await page
      .locator('#lexical')
      .getByRole('button', { name: 'Markdownとしてコピー', exact: true })
      .click();
    assert.equal(await page.evaluate(() => window.copiedMarkdown), saved);
    // A controlled edit may cross the highlighting budget in either direction.
    const longCode = 'const value = 1;\n'.repeat(1200).trimEnd();
    await page.evaluate((code) => {
      window.setEditing(true);
      window.changeBody('```typescript\n' + code + '\n```');
    }, longCode);
    const editorCode = page.locator('#lexical code[data-language="typescript"]');
    await expect.poll(() => editorCode.innerText()).toBe(longCode);
    await expect(editorCode.locator('span[style*="color"]')).toHaveCount(0);
    await page.evaluate(() => window.changeBody('```typescript\nconst value = 1;\n```'));
    await expect.poll(() => editorCode.innerText()).toBe('const value = 1;');
    await expect.poll(() => editorCode.locator('span[style*="color"]').count(), { timeout: 15000 }).toBeGreaterThan(0);
    await editorCode.click();
    await page.keyboard.press('Control+End');
    await page.keyboard.type('X');
    await expect.poll(() => page.evaluate(() => window.currentValue)).toContain('1;X');
    const beforeThemeChanges = await page.evaluate(() => window.changes.length);
    await page.evaluate(() => window.setTheme('light'));
    await page.waitForTimeout(500);
    assert.equal(await page.evaluate(() => window.changes.length), beforeThemeChanges,
      'theme change must not emit a draft edit');
    await page.keyboard.press('Control+z');
    await expect.poll(() => page.evaluate(() => window.currentValue)).not.toContain('1;X');
  }
  if (!baseline) {
    const view = page.locator('#lexical');
    const gfm = [
      'Name | Empty | Description',
      ':--- | :---: | ---:',
      'a \\| b | | `c\\|d`<br>next',
      '',
      '| H1 | H2 |',
      '| --- | --- |',
      '| | value |',
    ].join('\n');
    await page.evaluate((source) => {
      window.setEditing(false);
      window.switchDocument('gfm');
      window.changeBody(source);
      window.changes = [];
    }, gfm);
    await expect(view.locator('[contenteditable]')).toHaveCount(0);
    await expect(view.locator('table')).toHaveCount(2);
    await expect(view.locator('table').first().locator('thead th')).toHaveText(['Name', 'Empty', 'Description']);
    await expect(view.locator('table').first().locator('tbody td')).toHaveText(['a | b', '', 'c|dnext']);
    await expect(view.locator('table').last().locator('tbody td')).toHaveText(['', 'value']);
    await expect(view.locator('table tbody td br')).toHaveCount(1);
    await expect(view.locator('th').nth(1)).toHaveAttribute('style', /text-align:\s*center/);
    await view.screenshot({ path: `${output}/gfm-tables.png` });
    await page.evaluate(() => window.setEditing(true));
    const editable = view.locator('[contenteditable="true"]');
    await expect(editable.locator('table')).toHaveCount(2);
    await editable.focus();
    await editable.press('Control+Enter');
    assert.equal(await page.evaluate(() => window.submittedMarkdown), gfm);
    assert.deepEqual(await page.evaluate(() => window.changes), []);

    await page.evaluate(() => {
      window.switchDocument('typed-table');
      window.changeBody('');
    });
    await editable.focus();
    await page.keyboard.type('Name | Meaning');
    await editable.press('Enter');
    await page.keyboard.type('| --- | --- |');
    await editable.press('Enter');
    await expect(editable.locator('table th')).toHaveText(['Name', 'Meaning']);
    await editable.locator('th').first().click();
    await page.keyboard.press('Tab');
    await page.keyboard.insertText('追加セル');
    await expect(editable.locator('th').last()).toContainText('追加セル');
    await expect.poll(() => page.evaluate(() => window.currentValue)).toContain('追加セル');
    await page.evaluate(() => {
      window.lockedEditor = document.querySelector('#lexical [contenteditable]');
      window.setLocked(true);
    });
    await expect(view.locator('[contenteditable]')).toHaveAttribute('contenteditable', 'false');
    await page.evaluate(() => window.setLocked(false));
    assert.equal(await editable.evaluate((el) => el === window.lockedEditor), true);

    const securitySource = [
      'https://example.test/bare [HTTPS](https://example.test/ok) [HTTP](http://example.test/no)',
      '[Issue](/projects/p/issues/i) [Unknown](/projects/p/issues/j)',
      '[Local](<src/example path.ts#L2>) [Missing](not-resolved.md) [unsafe](javascript:alert(1))',
      '',
      '![External image](https://example.test/external.png) <img src="https://example.test/raw.png">',
      '',
      '**日本語。**本文 ~~削除。~~本文',
    ].join('\n');
    await page.route('https://example.test/**', (route) => route.abort());
    await page.evaluate((source) => {
      window.setEditing(false);
      window.switchDocument('scoped-links');
      window.changeBody(source);
    }, securitySource);
    await expect(view.getByRole('link', { name: 'HTTPS', exact: true })).toHaveAttribute('href', 'https://example.test/ok');
    await expect(view.getByRole('link', { name: 'HTTP', exact: true })).not.toHaveAttribute('href', /./);
    await expect(view.getByRole('link', { name: 'Missing' })).not.toHaveAttribute('href', /./);
    await expect(view.getByRole('link', { name: 'unsafe' })).not.toHaveAttribute('href', /./);
    await expect(view.getByRole('link', { name: 'https://example.test/bare' })).toHaveAttribute('href', 'https://example.test/bare');
    await expect(view.locator('img')).toHaveCount(0);
    await expect(view.getByText('External image', { exact: true })).toBeVisible();
    await expect(view.getByRole('link', { name: 'Unknown' })).toHaveAttribute('aria-disabled', 'true');
    await view.getByRole('link', { name: 'Issue', exact: true }).click();
    assert.equal(await page.evaluate(() => window.reference), '/projects/p/issues/i');
    await view.getByRole('link', { name: 'Local', exact: true }).press('Enter');
    assert.equal(await page.evaluate(() => window.localLink), 'src/example path.ts#L2');
    await expect(view.locator('strong')).toHaveText('日本語。');
    await expect(view.locator('del')).toHaveText('削除。');

    const show = (key, source, editing) => page.evaluate(({ key, source, editing }) => {
      window.switchDocument(key);
      window.changeBody(source);
      window.setEditing(editing);
      window.changes = [];
      window.submittedMarkdown = undefined;
    }, { key, source, editing });

    const typedAddress = 'https://example.test/a_b';
    const typedLinks = `参照 ${typedAddress} and http://example.test/no www.example.test a@b.co を確認`;
    await show('typed-bare-links', '', true);
    await editable.click();
    await page.keyboard.insertText('参照 ');
    await page.keyboard.type(`${typedAddress} and http://example.test/no www.example.test a@b.co`);
    await page.keyboard.insertText(' を確認');
    await expect.poll(() => page.evaluate(() => window.currentValue)).toBe(typedLinks);
    await editable.press('Control+Enter');
    assert.equal(await page.evaluate(() => window.submittedMarkdown), typedLinks);

    await show('typed-bare-links-reopened', typedLinks, false);
    const viewedLink = view.getByRole('link', { name: typedAddress, exact: true });
    await expect(viewedLink).toHaveAttribute('href', typedAddress);
    const navigationRequests = [];
    const trackNavigation = (route) => {
      navigationRequests.push(route.request().url());
      return route.fulfill({ contentType: 'text/html', body: 'URL fixture' });
    };
    const testHosts = /^https?:\/\/(?:www\.)?example\.test\//;
    await page.context().route(testHosts, trackNavigation);
    await page.unroute('https://example.test/**');
    const [viewedPopup] = await Promise.all([page.waitForEvent('popup'), viewedLink.click()]);
    await expect(viewedPopup).toHaveURL(typedAddress);
    await viewedPopup.close();
    for (const name of ['http://example.test/no', 'www.example.test', 'a@b.co']) {
      const link = view.getByRole('link', { name, exact: true });
      await expect(link).toHaveAttribute('aria-disabled', 'true');
      assert.equal(await link.getAttribute('href'), null);
      await link.click({ force: true });
    }
    await page.evaluate(() => window.setEditing(true));
    await expect(editable.locator('a')).toHaveCount(4);
    const popups = [];
    const onPopup = (popup) => popups.push(popup);
    page.on('popup', onPopup);
    const editorOrigin = page.url();
    for (const [label, href] of [
      [typedAddress, typedAddress],
      ['http://example.test/no', 'http://example.test/no'],
      ['www.example.test', 'http://www.example.test'],
      ['a@b.co', 'mailto:a@b.co'],
    ]) {
      const link = editable.getByRole('link', { name: label, exact: true });
      await expect(link).toHaveAttribute('href', href);
      await link.click();
      await link.click({ modifiers: ['Control'] });
    }
    assert.equal(page.url(), editorOrigin);
    assert.deepEqual(popups, []);
    assert.deepEqual(navigationRequests, [typedAddress]);
    page.off('popup', onPopup);
    await page.context().unroute(testHosts, trackNavigation);
    await page.route('https://example.test/**', (route) => route.abort());
    await editable.press('Control+Enter');
    assert.equal(await page.evaluate(() => window.submittedMarkdown), typedLinks);

    const pastedAddress = 'https://paste.example/x';
    await show('paste-bare-link', '', true);
    await editable.click();
    await editable.evaluate((editor, address) => {
      const clipboardData = new DataTransfer();
      clipboardData.setData('text/plain', address);
      editor.dispatchEvent(new ClipboardEvent('paste', { clipboardData, bubbles: true, cancelable: true }));
    }, pastedAddress);
    await expect(editable.getByRole('link')).toHaveAttribute('href', pastedAddress);
    await expect.poll(() => page.evaluate(() => window.currentValue)).toBe(pastedAddress);
    const pastedMarkdown = await page.evaluate(() => window.currentValue);
    await show('paste-bare-link-reopened', pastedMarkdown, true);
    await expect(editable.getByRole('link')).toHaveAttribute('href', pastedAddress);

    const unfinishedHtml = '<textarea>Existing';
    await show('unfinished-html', unfinishedHtml, true);
    await expect(editable.locator('pre')).toHaveText(unfinishedHtml);
    await editable.locator('p').last().click();
    await page.keyboard.insertText('Keep this draft');
    await expect(view.getByRole('alert')).toBeVisible();
    await editable.press('Control+Enter');
    await expect(editable).toContainText('Keep this draft');
    assert.deepEqual(await page.evaluate(() => window.changes), []);
    assert.equal(await page.evaluate(() => window.currentValue), unfinishedHtml);
    assert.equal(await page.evaluate(() => window.submittedMarkdown), undefined);

    const inlineStart = 'see <textarea> tag\n\nNext para\n\n- item';
    await show('leading-inline-html', inlineStart, true);
    await editable.locator('p').first().click();
    await page.keyboard.press('Home');
    for (let i = 0; i < 4; i++) await page.keyboard.press('Shift+ArrowRight');
    await page.keyboard.press('Delete');
    await expect(view.getByRole('alert')).toBeVisible();
    await expect(editable.locator('p').first()).toHaveText('<textarea> tag');
    await expect(editable.locator('li')).toHaveText('item');
    await editable.press('Control+Enter');
    assert.deepEqual(await page.evaluate(() => window.changes), []);
    assert.equal(await page.evaluate(() => window.submittedMarkdown), undefined);

    const image = 'See ~~![alt](https://example.test/img.png "caption")~~ here';
    await show('image-source', image, true);
    await editable.getByText('alt', { exact: true }).dblclick();
    await expect(editable).toHaveText('See ![alt](https://example.test/img.png "caption") here');
    assert.deepEqual(await page.evaluate(() => window.changes), []);
    await page.keyboard.insertText(' and more');
    await expect.poll(() => page.evaluate(() => window.currentValue)).toBe(
      'See ~~![alt](https://example.test/img.png "caption") and more~~ here'
    );
    await expect(view.getByRole('alert')).toHaveCount(0);

    const file = 'See [sample.txt](.lvk/attachments/sample.txt "caption") here';
    await show('attachment-inline-edit', file, true);
    await page.evaluate(() => {
      window.openedAttachments = [];
      window.open = (url) => { window.openedAttachments.push(url); return null; };
    });
    await editable.getByRole('button', { name: '添付ファイルをダウンロード' }).click();
    assert.deepEqual(await page.evaluate(() => window.openedAttachments), ['https://fixture.invalid/sample.txt']);
    await editable.getByText('sample.txt', { exact: true }).dblclick();
    assert.deepEqual(await page.evaluate(() => window.openedAttachments), ['https://fixture.invalid/sample.txt']);
    const editedLink = editable.getByRole('link', { name: 'sample.txt', exact: true });
    await expect(editedLink).toHaveAttribute('href', '.lvk/attachments/sample.txt');
    await expect(editedLink).toHaveAttribute('title', '.lvk/attachments/sample.txt');
    await expect(editable.locator('p')).toHaveText('See sample.txt here');
    assert.deepEqual(await page.evaluate(() => window.changes), []);
    await show('attachment-preview-open', file, false);
    await view.getByText('sample.txt', { exact: true }).click();
    assert.deepEqual(await page.evaluate(() => window.openedAttachments), [
      'https://fixture.invalid/sample.txt', 'https://fixture.invalid/sample.txt',
    ]);

    const titledLink = '[External](https://example.test/actual "https://example.test/label")';
    await show('editor-link-title', titledLink, true);
    await expect(editable.getByRole('link')).toHaveAttribute('title', 'https://example.test/actual');
    await editable.press('Control+End');
    await page.keyboard.press('ArrowRight');
    await page.keyboard.press('Enter');
    await page.keyboard.insertText('Edited elsewhere');
    await expect.poll(() => page.evaluate(() => window.currentValue)).toContain('Edited elsewhere');
    assert.ok((await page.evaluate(() => window.currentValue)).includes(titledLink));

    const footnotes = '# First\n\n## Second\n\nNote[^n].\n\n[^n]: A note.';
    await show('footnotes', footnotes, false);
    for (const root of [view, page.locator('#preview')]) {
      const link = root.locator('[data-footnote-ref]');
      const fragment = await link.getAttribute('href');
      const label = await link.getAttribute('aria-describedby');
      assert.ok(fragment?.startsWith('#') && label);
      await expect(page.locator(`[id=${JSON.stringify(fragment.slice(1))}]`)).toHaveCount(1);
      await expect(page.locator(`[id=${JSON.stringify(label)}]`)).toHaveCount(1);
      await expect(root.getByRole('button', { name: /目次/ })).toHaveCount(0);
    }
    await show('authored-fragments', '<a id="shared"></a>\n\n<a id="shared"></a>\n\n[Local](#shared)', false);
    const generic = page.locator('#preview');
    const authoredTarget = await generic.getByRole('link', { name: 'Local' }).getAttribute('href');
    assert.ok(authoredTarget?.startsWith('#'));
    await expect(page.locator(`[id=${JSON.stringify(authoredTarget.slice(1))}]`)).toHaveCount(1);
    await expect(generic.getByRole('link', { name: 'Local' })).not.toHaveAttribute('target', '_blank');
    await show('encoded-fragments', '<span id="日本語">Target</span>\n\n[Active](#user-content-%E6%97%A5%E6%9C%AC%E8%AA%9E) [Encoded](#%E6%97%A5%E6%9C%AC%E8%AA%9E) [Invalid](#%E6)', false);
    await expect(generic).toContainText('Active');
    const encodedLink = generic.getByRole('link', { name: 'Active', exact: true });
    const encodedTarget = await encodedLink.getAttribute('href');
    assert.ok(encodedTarget?.startsWith('#'));
    await expect(generic.locator(`[id=${JSON.stringify(encodedTarget.slice(1))}]`)).toHaveText('Target');
    await expect(generic.getByRole('link', { name: 'Encoded', exact: true })).toHaveAttribute('href', encodedTarget);
    await expect(generic.getByRole('link', { name: 'Invalid' })).toHaveAttribute('href', '#%E6');

    const card = '```gh-comment\n' + JSON.stringify({
      id: '1',
      comment_type: 'review',
      author: 'fixture',
      body: 'Comment text',
      created_at: '2026-01-01T00:00:00Z',
      url: 'https://example.test/comment',
    });
    for (const [key, source] of [
      ['unfinished-card', card],
      ['malformed-card', card.replace('"id":"1"', '"id":"1","path":{}') + '\n```'],
    ]) {
      await show(key, source, false);
      await expect(view.locator('pre')).toContainText('"body":"Comment text"');
    }
    await show('closed-card', card + '\n```', false);
    await expect(view.locator('pre')).toHaveCount(0);
    await expect(view).toContainText('Comment text');

    await show('keyboard-checklist', '- [ ] Check it\n- [x] Already checked', true);
    const checkbox = editable.getByRole('checkbox').first();
    await checkbox.getByText('Check it').click();
    await checkbox.focus();
    await expect(checkbox).toBeFocused();
    await page.keyboard.press('Space');
    await expect(checkbox).toHaveAttribute('aria-checked', 'true');
    await expect.poll(() => page.evaluate(() => window.currentValue)).toBe('- [x] Check it\n- [x] Already checked');
  }
  assert.deepEqual(errors, []);
  await writeFile(
    `${output}/${baseline ? 'before' : 'after'}-measurements.json`,
    JSON.stringify(measurements, null, 2)
  );
  console.log(
    `Markdown ${baseline ? 'baseline capture' : 'regressions'} passed; evidence: ${output}`
  );
} finally {
  await browser.close();
}
