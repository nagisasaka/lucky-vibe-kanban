// Chromium regression on the real Board and Workspace routes with isolated SQLite.
// Optional LVK_TEST_FRONTEND serves a separately built candidate on the test origin.
import assert from 'node:assert/strict';
import { execFileSync, spawn } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import { once } from 'node:events';
import { createWriteStream, existsSync } from 'node:fs';
import { mkdir, mkdtemp, readFile, writeFile } from 'node:fs/promises';
import { join, resolve, sep } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { chromium, expect } from '@playwright/test';
import { isolatedEnvironment } from '../server/fixtures/issue-comments-env.mjs';

const root = process.cwd();
const evidence = resolve(
  process.env.LVK_TEST_EVIDENCE ?? '.build/markdown-isolated'
);
await mkdir(evidence, { recursive: true });
const instance = await mkdtemp(join(evidence, 'instance-'));
const bin = join(instance, 'bin');
const home = join(instance, 'home');
await mkdir(bin);
await mkdir(home);
for (const executable of ['codex', 'claude'])
  await writeFile(join(bin, executable), '#!/bin/sh\nexit 1\n', {
    mode: 0o755,
  });

const env = {
  ...isolatedEnvironment(process.env, instance, root),
  HOME: home,
  XDG_DATA_HOME: await mkdtemp(join(evidence, 'xdg-data-')),
  PATH: `${bin}:/usr/bin:/bin`,
  LVK_REQUIRE_ISOLATED_INSTANCE: '1',
  BROWSER: 'true',
};
const browserErrors = [];
const measurements = {};
const writes = [];
const serverLog = createWriteStream(join(evidence, 'server.log'));
let server, origin, browser, page;

async function start() {
  server = spawn(
    resolve(process.env.LVK_TEST_SERVER ?? 'target/debug/server'),
    [],
    {
      cwd: instance,
      env,
      stdio: ['ignore', 'pipe', 'pipe'],
    }
  );
  server.stdout.pipe(serverLog, { end: false });
  server.stderr.pipe(serverLog, { end: false });
  await expect
    .poll(
      async () => {
        assert.equal(
          server.exitCode,
          null,
          'Isolated server exited during startup'
        );
        try {
          const ports = JSON.parse(
            await readFile(join(instance, 'ports/vibe-kanban.port'), 'utf8')
          );
          origin = `http://127.0.0.1:${ports.main_port}`;
          return (await fetch(origin + '/api/health', { redirect: 'error' }))
            .ok;
        } catch {
          return false;
        }
      },
      { timeout: 60000 }
    )
    .toBe(true);
}
async function stop() {
  if (!server || server.exitCode !== null || server.signalCode !== null) return;
  const exited = once(server, 'exit');
  server.kill('SIGTERM');
  const timeout = setTimeout(() => server.kill('SIGKILL'), 5000);
  await exited;
  clearTimeout(timeout);
}
async function api(endpoint, method = 'GET', input) {
  const result = await fetch(origin + endpoint, {
    method,
    redirect: 'error',
    headers: { 'content-type': 'application/json', 'x-lvk-csrf': 'local' },
    body: input === undefined ? undefined : JSON.stringify(input),
  });
  const body = await result.text();
  assert.equal(result.status, 200, `${method} ${endpoint}: ${body}`);
  const parsed = JSON.parse(body);
  assert.notEqual(parsed.success, false);
  return parsed.data ?? parsed;
}
async function version(id) {
  const route = `/api/local/v1/issues/${id}/versions`;
  return api(`${route}/${(await api(route)).current_version_id}`);
}

const workspace = randomUUID();
const session = randomUUID();
const repository = randomUUID();
const run = randomUUID();
const assistant = [
  'はい。レビューの流れを Mermaid で描くと、こんな感じです。',
  '',
  '```mermaid',
  'flowchart TD',
  '    A["レビューする"] --> B{"修正が必要？"}',
  '    B -->|"はい"| C["修正する"]',
  '    C --> A',
  '    B -->|"いいえ"| D["完了"]',
  '```',
].join('\n');

async function seedWorkspace() {
  const fixture = join(instance, 'fixture-source');
  await mkdir(fixture);
  const gitEnv = { ...env };
  for (const role of ['AUTHOR', 'COMMITTER']) {
    const ident = execFileSync('git', ['var', `GIT_${role}_IDENT`], {
      encoding: 'utf8',
    }).trim();
    const [, name, email] = /^(.*) <([^<>]+)> \d+ [+-]\d+$/.exec(ident);
    gitEnv[`GIT_${role}_NAME`] = name;
    gitEnv[`GIT_${role}_EMAIL`] = email;
  }
  const git = (...args) =>
    execFileSync('git', ['-C', fixture, ...args], {
      env: gitEnv,
      stdio: 'ignore',
    });
  git('init', '-b', 'main');
  await writeFile(
    join(fixture, 'README.md'),
    '# Isolated conversation fixture\n'
  );
  git('add', 'README.md');
  git(
    '-c',
    'core.hooksPath=/dev/null',
    'commit',
    '-m',
    'Seed isolated fixture'
  );
  git('worktree', 'add', '-b', 'fixture', join(instance, 'fixture'), 'main');
  execFileSync('python3', [
    '-c',
    `
import datetime, pathlib, sqlite3, sys, uuid
root, workspace, session, repo = sys.argv[1:]
db = pathlib.Path(root) / 'data/db.v2.sqlite'
assert db.is_file()
now = datetime.datetime.now(datetime.timezone.utc).isoformat()
def key(s): return uuid.UUID(s).bytes
with sqlite3.connect(db) as conn:
  conn.execute("INSERT INTO workspaces (id,branch,name,container_ref,workspace_kind,container_ownership,created_at,updated_at) VALUES (?,?,?,?,?,?,?,?)", (key(workspace), "fixture", "Markdown conversation fixture", root, "worktree", "external", now, now))
  conn.execute("INSERT INTO repos (id,path,name,display_name,created_at,updated_at) VALUES (?,?,?,?,?,?)", (key(repo), str(pathlib.Path(root) / 'fixture-source'), "fixture", "Fixture", now, now))
  conn.execute("INSERT INTO workspace_repos (id,workspace_id,repo_id,target_branch,created_at,updated_at) VALUES (?,?,?,?,?,?)", (uuid.uuid4().bytes,key(workspace),key(repo),"main",now,now))
  conn.execute("INSERT INTO sessions (id,workspace_id,executor,created_at,updated_at) VALUES (?,?,?,?,?)", (key(session),key(workspace),"CODEX",now,now))
`,
    instance,
    workspace,
    session,
    repository,
  ]);
}

async function clipboard(text) {
  await page.evaluate((value) => navigator.clipboard.writeText(value), text);
  await page.keyboard.press('Control+v');
}
const capture = (name) =>
  page.screenshot({ path: join(evidence, name + '.png') });

async function board() {
  const project = await api('/api/local/v1/projects', 'POST', {
    name: 'Markdown Board fixture',
    key: 'MDTEST',
    color: '#6366f1',
  });
  const statuses = await api(
    `/api/local/v1/fallback/project_statuses?project_id=${project.id}`
  );
  const status_id = statuses.project_statuses.find(
    (item) => item.name === 'TODO'
  ).id;
  const body = page.locator('.wysiwyg .issue-section-inset').first();
  const editor = page.locator(
    '[contenteditable="true"].issue-description-editor'
  );
  const tab = (key) => page.keyboard.press(key);
  async function issue(title, description = null) {
    const item = await api('/api/local/v1/issues', 'POST', {
      project_id: project.id,
      title,
      status_id,
      description,
      sort_order: 0,
      extension_metadata: {},
    });
    await page.goto(`${origin}/projects/${project.id}/issues/${item.id}`);
    await expect(page.locator('[data-kanban-column]').first()).toBeVisible({
      timeout: 60000,
    });
    await expect(body).toBeVisible();
    return item.id;
  }
  async function edit() {
    await body.click();
    await expect(editor).toBeVisible();
    await editor.focus();
  }
  const blur = () =>
    page.getByRole('heading', { name: 'Acceptance criteria' }).click();
  const tools = () =>
    editor.locator('xpath=ancestor::div[contains(@class,"wysiwyg")][1]');
  const table = () =>
    tools().getByRole('combobox', { name: 'Table', exact: true });
  const style = () => tools().getByRole('combobox', { name: 'Text style' });
  const checklist = () => tools().getByRole('button', { name: 'Checklist' });
  const history = (name) => tools().getByRole('button', { name, exact: true });
  const cell = (row, col) =>
    editor.locator('tr').nth(row).locator('th, td').nth(col);
  const rows = (el) =>
    el
      .locator('tr')
      .evaluateAll((list) =>
        list.map((row) => [...row.cells].map((cell) => cell.textContent))
      );
  const cursor = () =>
    editor.evaluate(() => {
      const anchor = getSelection()?.anchorNode;
      const cell = anchor?.parentElement?.closest('th,td');
      return cell ? [cell.parentElement.rowIndex, cell.cellIndex] : null;
    });

  measurements.tableAfterBlocks = {};
  for (const [kind, source, selector] of [
    ['heading', '## Heading', 'h2'],
    ['list', '- First\n- Last', 'ul'],
    ['quote', '> Quoted text', 'blockquote'],
    ['code', '```text\n  first\n\nlast\n```', 'code'],
  ]) {
    const issueId = await issue(`Table after ${kind}`, source);
    await edit();
    const lastText = editor.locator(`${selector} [data-lexical-text]`).last();
    await lastText.click();
    await tab('End');
    // Chromium delivers selectionchange after the End key event. Wait for
    // Lexical to receive that caret before selectOption dispatches change.
    await expect
      .poll(() =>
        lastText.evaluate((span) => {
          const text = span.lastChild;
          const selection = document.getSelection();
          const editorRoot = span.closest('[data-lexical-editor]');
          const lexicalCaret =
            editorRoot?.__lexicalEditor.getEditorState()._selection;
          return (
            text !== null &&
            selection?.isCollapsed &&
            selection.anchorNode === text &&
            selection.anchorOffset === text.textContent.length &&
            lexicalCaret?.anchor?.offset === selection.anchorOffset
          );
        })
      )
      .toBe(true);
    const blocks = editor.locator(':scope > *');
    const content = await blocks.first().textContent();
    await table().selectOption('insert');
    await expect.poll(cursor).toEqual([0, 0]);
    await expect(blocks).toHaveCount(2);
    await expect(editor.locator(`:scope > ${selector}`)).toHaveCount(1);
    assert.equal(await blocks.first().textContent(), content);
    await expect(blocks.last()).toHaveJSProperty('tagName', 'TABLE');
    await history('Undo').click();
    await expect(editor.locator('table')).toHaveCount(0);
    await expect(blocks).toHaveCount(1);
    assert.equal(await blocks.first().textContent(), content);
    await history('Redo').click();
    await expect(blocks).toHaveCount(2);
    await cell(0, 0).click();
    await page.keyboard.insertText('X');
    await blur();
    await expect
      .poll(async () => (await version(issueId)).description)
      .toMatch(/\n\n\| X[^\n]*\n\|[^\n]+\n\|[^\n]+$/);
    const saved = (await version(issueId)).description;
    assert.equal(saved.slice(0, saved.indexOf('\n\n| X')), source);
    await page.reload();
    await expect(body.locator('th').first()).toHaveText('X');
    await expect(body.locator(':scope > *')).toHaveCount(2);
    await expect(
      body.locator(kind === 'code' ? 'pre code' : selector)
    ).toHaveCount(1);
    measurements.tableAfterBlocks[kind] = {
      saved,
      html: await body.innerHTML(),
    };
    await capture(`table-after-${kind}`);
  }

  const id = await issue('Table authoring');
  await edit();
  await table().selectOption('insert');
  await expect
    .poll(() => rows(editor))
    .toEqual([
      ['', ''],
      ['', ''],
    ]);
  await expect(editor.locator('th')).toHaveCount(2);
  await cell(0, 0).click();
  await expect(style()).toBeDisabled();
  await expect(checklist()).toBeDisabled();
  await page.keyboard.insertText('項目');
  await tab('Tab');
  await expect.poll(cursor).toEqual([0, 1]);
  await page.keyboard.insertText('値');
  await tab('Tab');
  await expect.poll(cursor).toEqual([1, 0]);
  await page.keyboard.insertText('東京 | 大阪');
  await tab('Tab');
  await expect.poll(cursor).toEqual([1, 1]);
  await tab('Shift+Tab');
  await expect.poll(cursor).toEqual([1, 0]);
  await tab('Shift+F10');
  await expect(table()).toBeFocused();
  // Chromium moves from the placeholder to the first enabled menu operation.
  await page.keyboard.press('ArrowDown');
  await expect.poll(() => rows(editor)).toHaveLength(3);
  await cell(2, 0).click();
  await page.keyboard.insertText('京都');
  await tab('Tab');
  await page.keyboard.insertText('確認済み');
  await tab('Tab');
  await expect.poll(cursor).toBeNull();
  await expect(editor).toBeFocused();
  await expect(style()).toBeEnabled();
  await expect(checklist()).toBeEnabled();
  await expect(editor.locator('tr')).toHaveCount(3);
  await cell(2, 1).click();
  await table().selectOption('columnAfter');
  await expect(editor.locator('tr').first().locator('th')).toHaveCount(3);
  await cell(2, 2).click();
  await table().selectOption('deleteColumn');
  await expect(editor.locator('tr').first().locator('th')).toHaveCount(2);
  await cell(2, 0).click();
  await table().selectOption('deleteRow');
  await expect(editor.locator('tr')).toHaveCount(2);
  await tools().getByRole('button', { name: 'Undo', exact: true }).click();
  const expected = [
    ['項目', '値'],
    ['東京 | 大阪', ''],
    ['京都', '確認済み'],
  ];
  await expect.poll(() => rows(editor)).toEqual(expected);
  await tools().getByRole('button', { name: 'Redo', exact: true }).click();
  await expect(editor.locator('tr')).toHaveCount(2);
  await tools().getByRole('button', { name: 'Undo', exact: true }).click();
  await expect.poll(() => rows(editor)).toEqual(expected);
  await capture('table-edit');
  await blur();
  await expect
    .poll(async () => (await version(id)).description)
    .toContain('東京 \\| 大阪');
  measurements.table = await version(id);
  await page.reload();
  await expect.poll(() => rows(body)).toEqual(expected);
  await capture('table-reload');

  const pasteId = await issue('Markdown paste');
  await edit();
  await clipboard('| Name | Note |\n| --- | --- |\n| first | |');
  await expect
    .poll(() => rows(editor))
    .toEqual([
      ['Name', 'Note'],
      ['first', ''],
    ]);
  await cell(1, 1).click();
  await expect(style()).toBeDisabled();
  await expect(checklist()).toBeDisabled();
  await page.keyboard.insertText('追記');
  await tab('Home');
  await tab('Shift+End');
  await tools().getByRole('button', { name: 'Bold', exact: true }).click();
  await expect(cell(1, 1).locator('strong,b')).toHaveText('追記');
  await capture('table-cell-inline-edit');
  await blur();
  await expect
    .poll(async () => (await version(pasteId)).description)
    .toContain('**追記**');
  await page.reload();
  await expect
    .poll(() => rows(body))
    .toEqual([
      ['Name', 'Note'],
      ['first', '追記'],
    ]);

  await expect(body.locator('td').last().locator('strong,b')).toHaveText(
    '追記'
  );

  const formats = await issue(
    'Standard formatting',
    [
      '見出し候補',
      'チェック項目',
      '引用候補',
      'const answer = 42;',
      '参照先',
    ].join('\n\n')
  );
  await edit();
  await editor.getByText('見出し候補', { exact: true }).click();
  await style().selectOption('heading2');
  await expect(editor.locator('h2')).toHaveText('見出し候補');
  await style().selectOption('paragraph');
  await expect(editor.locator('h2')).toHaveCount(0);
  await style().selectOption('heading2');
  await editor.getByText('チェック項目', { exact: true }).click();
  await tools().getByRole('button', { name: 'Checklist' }).click();
  await expect(editor.locator('li')).toHaveAttribute('aria-checked', 'false');
  await editor.getByText('引用候補', { exact: true }).click();
  await style().selectOption('quote');
  await expect(editor.locator('blockquote')).toHaveText('引用候補');
  await editor.getByText('const answer = 42;', { exact: true }).click();
  await style().selectOption('codeBlock');
  await expect(editor.locator('code')).toHaveText('const answer = 42;');
  await editor.getByText('参照先', { exact: true }).click();
  await tab('Home');
  await tab('Shift+End');
  const link = tools().getByRole('button', { name: 'Add or edit link' });
  const url = tools().getByRole('textbox', { name: 'HTTPS link URL' });
  const apply = tools().getByRole('button', { name: 'Apply link' });
  await link.click();
  await url.fill('http://example.test');
  await apply.click();
  await expect(url).toHaveAttribute('aria-invalid', 'true');
  await expect(editor.locator('a')).toHaveCount(0);
  await url.fill('https://example.test/first');
  await apply.click();
  await expect(editor.locator('a')).toHaveAttribute(
    'href',
    'https://example.test/first'
  );
  await editor.locator('a').click();
  await link.click();
  await expect(url).toHaveValue('https://example.test/first');
  await url.fill('https://example.test/updated');
  await apply.click();
  await expect(editor.locator('a')).toHaveAttribute(
    'href',
    'https://example.test/updated'
  );
  await blur();
  await expect
    .poll(async () => (await version(formats)).description)
    .toContain('[参照先](https://example.test/updated)');
  measurements.formats = await version(formats);
  for (const fragment of [
    '## 見出し候補',
    '- [ ] チェック項目',
    '> 引用候補',
    'const answer = 42;',
  ])
    assert.ok(measurements.formats.description.includes(fragment), fragment);
  await page.reload();
  await expect(body.locator('h2')).toHaveText('見出し候補');
  await expect(body.locator('li input[type=checkbox]')).toHaveCount(1);
  await expect(body.locator('blockquote')).toHaveText('引用候補');
  await expect(body.locator('pre')).toContainText('const answer = 42;');
  await expect(body.getByRole('link', { name: '参照先' })).toHaveAttribute(
    'rel',
    'noopener noreferrer'
  );
  await capture('formatting-reload');
  await edit();
  // The preview anchor retains normal navigation; enter edit mode via the heading.
  await editor.locator('a').click();
  await link.click();
  await tools().getByRole('button', { name: 'Remove link' }).click();
  await expect(editor.locator('a')).toHaveCount(0);
  await blur();
  await expect
    .poll(async () => (await version(formats)).description)
    .not.toContain('https://example.test');
  await page.reload();
  await expect(body.getByText('参照先', { exact: true })).toBeVisible();
  await expect(body.getByRole('link', { name: '参照先' })).toHaveCount(0);

  const seed =
    '```text\nkeep\n\n\n\ninside\n```\n\n最初の段落。\n\n二番目の段落。';
  const paragraphId = await issue('Paragraph spacing', seed);
  async function dimensions(el) {
    return el.locator(':scope > p').evaluateAll((paragraphs) =>
      paragraphs.map((p) => ({
        y: p.getBoundingClientRect().top,
        lineHeight: getComputedStyle(p).lineHeight,
        margin: getComputedStyle(p).marginBottom,
      }))
    );
  }
  const view = await dimensions(body);
  await edit();
  const afterClick = await dimensions(editor);
  assert.equal(view[0].margin, '12.75px');
  assert.equal(afterClick[0].margin, '4px');
  assert.equal(afterClick[0].lineHeight, view[0].lineHeight);
  await capture('paragraph-edit-no-change');
  const beforeBlur = writes.filter((url) => url.includes(paragraphId)).length;
  await blur();
  await expect
    .poll(async () => (await version(paragraphId)).description)
    .toBe(seed);
  assert.equal(
    writes.filter((url) => url.includes(paragraphId)).length,
    beforeBlur
  );
  await edit();
  await editor.press('Control+End');
  await tab('Enter');
  await page.keyboard.insertText('新しい段落。');
  await tab('Shift+Enter');
  await page.keyboard.insertText('同じ段落の改行。');
  await tab('Enter');
  await tab('Enter');
  await page.keyboard.insertText('空段落の後。');
  await expect(editor.locator(':scope > p')).toHaveCount(5);
  await blur();
  const wanted = seed + '\n\n新しい段落。\n同じ段落の改行。\n\n空段落の後。';
  await expect
    .poll(async () => (await version(paragraphId)).description)
    .toBe(wanted);
  await page.reload();
  await expect(body.getByText('空段落の後。', { exact: true })).toBeVisible();
  await edit();
  await expect(editor.locator(':scope > p')).toHaveCount(4);
  await expect(editor.locator(':scope > p').nth(2).locator('br')).toHaveCount(
    1
  );
  measurements.paragraphs = {
    view,
    afterClick,
    saved: await version(paragraphId),
    html: await editor.innerHTML(),
  };
  await capture('paragraph-reedit');
}

async function chat() {
  await page.route('**/api/provider-usage/read', (route) =>
    route.fulfill({ json: { success: true, data: null } })
  );
  await page.routeWebSocket('**/api/agents/discovered-options/ws*', (ws) =>
    ws.send(JSON.stringify({ Ready: true }))
  );
  const stamp = new Date().toISOString();
  const state = {
    state_schema_version: 1,
    reducer_version: 1,
    session_id: session,
    agent_run_id: run,
    turn_id: run,
    status: 'running',
    projection_status: 'current',
    last_run_attempt_id: run,
    last_run_attempt_number: 1,
    last_event_sequence: 0,
    unknown_event_count: 0,
    updated_at: stamp,
  };
  let socket,
    replaying = false,
    ready = 0,
    sequence = 0;
  const event = (payload) => ({
    schema_version: 1,
    payload_version: 1,
    event_id: randomUUID(),
    session_id: session,
    agent_run_id: run,
    turn_id: run,
    run_attempt_id: run,
    run_attempt_number: 1,
    sequence: ++sequence,
    correlation_id: run,
    timestamp: stamp,
    native_refs: [],
    payload,
  });
  const message = (message_id, content, final_output) =>
    event({
      type: 'message',
      data: {
        message: { message_id, role: 'assistant', content },
        final_output,
      },
    });
  const frame = (event, replay) =>
    JSON.stringify({ type: 'event', data: { event, replay } });
  const partial = message(
    'mermaid',
    assistant.split('    B -->')[0].trimEnd(),
    false
  );
  const final = message('mermaid', assistant, true);
  const abnormal = message(
    'fallbacks',
    'Fallback examples\n\n```mermaid\nflowchart TD\n    X[\n```\n\n```text\nordinary code\n```',
    true
  );
  const done = event({
    type: 'lifecycle_changed',
    data: { status: 'succeeded' },
  });
  const terminal = {
    ...state,
    status: 'succeeded',
    last_event_sequence: sequence,
  };
  await page.route(`**/api/agent-runs/session/${session}`, (route) =>
    route.fulfill({
      json: {
        success: true,
        data: [
          {
            agent_run_id: run,
            session_id: session,
            turn_id: run,
            state: replaying ? terminal : state,
            created_at: stamp,
            updated_at: stamp,
            completed_at: replaying ? stamp : null,
          },
        ],
      },
    })
  );
  await page.routeWebSocket(
    `**/api/agent-runs/${run}/events/ws*`,
    async (ws) => {
      let closed = false;
      ws.onClose(() => {
        closed = true;
      });
      await delay(75);
      if (closed) return;
      socket = ws;
      if (replaying) {
        for (const item of [final, abnormal, done]) {
          if (closed) return;
          ws.send(frame(item, true));
          await delay(2);
        }
      }
      if (closed) return;
      ws.send(
        JSON.stringify({
          type: 'ready',
          data: { state: replaying ? terminal : state, cursor: null },
        })
      );
      ready++;
    }
  );
  await page.goto(`${origin}/workspaces/${workspace}?session_id=${session}`);
  await expect.poll(() => ready, { timeout: 60000 }).toBeGreaterThan(0);
  const reply = page
    .locator('.assistant-message-markdown')
    .filter({ hasText: assistant.split('\n')[0] });
  const diagram = reply.locator('[data-mermaid-preview] svg[id]');
  socket.send(frame(partial, false));
  await expect(reply.locator('code[data-language=mermaid]')).toContainText(
    'flowchart TD'
  );
  await expect(diagram).toHaveCount(0);
  await capture('chat-partial');
  socket.send(frame(final, false));
  await expect(diagram).toBeVisible({ timeout: 20000 });
  await expect(diagram).toContainText('修正が必要？');
  socket.send(frame(abnormal, false));
  const fallbacks = page
    .locator('.assistant-message-markdown')
    .filter({ hasText: 'Fallback examples' });
  await expect(fallbacks.locator('[data-mermaid-preview] pre')).toContainText(
    'X['
  );
  await expect(fallbacks.locator('pre').last()).toContainText('ordinary code');
  replaying = true;
  socket.send(frame(done, false));
  socket.send(
    JSON.stringify({ type: 'state', data: { state: terminal, cursor: null } })
  );
  await expect(page.getByTestId('run-elapsed').locator('time')).toHaveCount(1);
  await capture('chat-complete');
  const readyBeforeReload = ready;
  await page.reload();
  await expect.poll(() => ready).toBeGreaterThan(readyBeforeReload);
  await expect(diagram).toBeVisible({ timeout: 20000 });
  await expect(diagram).toHaveCount(1);
  await expect(fallbacks.locator('[data-mermaid-preview] pre')).toContainText(
    'X['
  );
  const row = page.locator('[data-row-index]').filter({ has: reply }).last();
  await row.hover();
  await row.getByRole('button', { name: 'Copy as Markdown' }).click();
  await expect
    .poll(() => page.evaluate(() => navigator.clipboard.readText()))
    .toBe(assistant);
  const composer = page.locator('[contenteditable=true]').last();
  await expect(composer).toBeVisible();
  await composer.click();
  await page.keyboard.insertText('| a | b |');
  await expect(composer).toHaveText('| a | b |');
  await expect(
    page.getByRole('combobox', { name: 'Table', exact: true })
  ).toHaveCount(0);
  measurements.chat = { original: assistant, html: await reply.innerHTML() };
  await capture('chat-replay');
}

try {
  await start();
  const info = await api('/api/info');
  measurements.backend = info.build_info;
  await api('/api/config', 'PUT', {
    ...info.config,
    language: 'EN',
    theme: 'DARK',
    disclaimer_acknowledged: true,
    onboarding_acknowledged: true,
    remote_onboarding_acknowledged: true,
    showcases: { seen_features: ['workspaces-guide'] },
  });
  await stop();
  await seedWorkspace();
  await start();
  browser = await chromium.launch({ headless: true, args: ['--no-sandbox'] });
  measurements.chromium = browser.version();
  const context = await browser.newContext({
    viewport: { width: 1440, height: 1000 },
    colorScheme: 'dark',
    permissions: ['clipboard-read', 'clipboard-write'],
  });
  const frontend =
    process.env.LVK_TEST_FRONTEND && resolve(process.env.LVK_TEST_FRONTEND);
  if (frontend) assert.ok(existsSync(join(frontend, 'index.html')), frontend);
  await context.route('**/*', (route) => {
    const url = new URL(route.request().url());
    if (url.origin !== origin) return route.abort();
    if (!frontend || url.pathname.startsWith('/api/')) return route.fallback();
    const asset = resolve(frontend, '.' + url.pathname);
    return route.fulfill({
      path:
        asset.startsWith(frontend + sep) && existsSync(asset)
          ? asset
          : join(frontend, 'index.html'),
    });
  });
  page = await context.newPage();
  page.setDefaultTimeout(12000);
  page.on('pageerror', (error) =>
    browserErrors.push({ message: error.message, stack: error.stack })
  );
  page.on('console', (entry) => {
    if (entry.type() === 'error') console.log('Browser console:', entry.text());
  });
  page.on('request', (request) => {
    if (request.method() === 'PATCH') writes.push(request.url());
  });
  await board();
  await chat();
  // Playwright's socket shim throws a stackless DOMException if React
  // disposes the old subscription while a mocked frame is in transit.
  assert.deepEqual(
    browserErrors.filter(
      ({ message, stack }) =>
        stack || message !== 'WebSocket is already in CLOSING or CLOSED state.'
    ),
    []
  );
  console.log('Isolated Markdown Board and conversation checks passed.');
} catch (error) {
  if (page) {
    await capture('failure').catch(() => {});
    await writeFile(join(evidence, 'failure.html'), await page.content()).catch(
      () => {}
    );
  }
  throw error;
} finally {
  await browser?.close();
  await stop();
  serverLog.end();
  await writeFile(
    join(evidence, 'observations.json'),
    JSON.stringify({ instance, measurements, writes, browserErrors }, null, 2)
  );
}
