// Build local-web and the debug server first. Run with node --test tests/server/config-preservation.mjs.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import {
  mkdir,
  mkdtemp,
  readFile,
  rm,
  writeFile,
  stat,
  chmod,
} from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { chromium, expect } from '@playwright/test';

async function isolated(t) {
  const root = await mkdtemp(join(tmpdir(), 'lvk-config-'));
  const instance = join(root, 'instance');
  const path = join(instance, 'data/config.json');
  const ports = join(instance, 'ports/vibe-kanban.port');
  const home = join(root, 'home');
  await mkdir(home);
  // Make recommendation deterministic without running a real agent.
  await writeFile(join(home, 'codex'), '#!/bin/sh\nexit 1\n', { mode: 0o700 });
  await mkdir(join(instance, 'data'), { recursive: true });
  let child, closed, base;
  async function stop() {
    if (child && child.exitCode === null && !child.signalCode)
      child.kill('SIGTERM');
    if (closed) await closed;
  }
  t.after(async () => {
    await stop();
    await rm(root, { recursive: true });
  });
  async function start(expectedFailure) {
    await rm(ports, { force: true });
    child = spawn(resolve('target/debug/server'), [], {
      cwd: root,
      env: {
        HOME: home,
        TMPDIR: root,
        PATH: home + ':/usr/bin:/bin',
        GIT_CONFIG_NOSYSTEM: '1',
        LVK_INSTANCE_DIR: instance,
        LVK_REQUIRE_ISOLATED_INSTANCE: '1',
        LVK_AUTH_MODE: 'local',
        LVK_ACCESS_DEPLOYMENT: 'local',
        HOST: '127.0.0.1',
        BACKEND_PORT: base ? new URL(base).port : '0',
        DISABLE_WORKTREE_CLEANUP: '1',
      },
      stdio: ['ignore', 'pipe', 'pipe'],
    });
    closed = once(child, 'close');
    let log = '';
    for (const pipe of [child.stdout, child.stderr])
      pipe.on('data', (d) => {
        log += d;
      });
    for (let i = 0; i < 300; i++) {
      if (child.exitCode !== null) {
        await closed;
        assert.ok(
          expectedFailure && child.exitCode !== 0,
          'unexpected server exit',
        );
        assert.ok(!log.includes('fixture-canary'));
        assert.ok(expectedFailure.test(log), 'missing safe config diagnostic');
        return;
      }
      try {
        const { main_port } = JSON.parse(await readFile(ports));
        base = 'http://127.0.0.1:' + main_port;
        if ((await fetch(base + '/api/info')).ok) break;
      } catch {
        await delay(100);
      }
      if (i === 299) assert.fail('server startup timeout');
    }
    assert.ok(!expectedFailure, 'invalid config admitted');
    return base;
  }
  async function snapshot() {
    const { config, revision } = (
      await (await fetch(base + '/api/info')).json()
    ).data;
    return { config, revision };
  }
  const put = ({ config, revision }, patch) =>
    fetch(base + '/api/config', {
      method: 'PUT',
      headers: {
        'content-type': 'application/json',
        'x-lvk-csrf': 'local',
        origin: base,
      },
      body: JSON.stringify({
        config: { ...config, ...patch },
        expected_revision: revision,
      }),
    });
  return { path, start, stop, snapshot, put };
}

test('invalid files stop startup without leaking input or changing bytes', async (t) => {
  const { path, start } = await isolated(t);
  for (const [bytes, diagnostic] of [
    [Buffer.from('{"fixture-canary":'), /syntax/],
    [Buffer.from([255]), /syntax/],
    [Buffer.from('{"config_version":"v9"}'), /unsupported/],
    [Buffer.from('{"config_version":"fixture-canary"}'), /unsupported/],
    [
      Buffer.from('{"config_version":"v10","theme":"fixture-canary"}'),
      /Invalid v10/,
    ],
  ]) {
    await writeFile(path, bytes);
    await start(diagnostic);
    assert.deepEqual(await readFile(path), bytes);
  }
  if (process.getuid?.() !== 0) {
    await chmod(path, 0o200);
    await start(/config.json I\/O/);
    await chmod(path, 0o600);
    assert.equal(JSON.parse(await readFile(path)).theme, 'fixture-canary');
  }
});

test('only one writer wins and startup never rewrites an existing v10 file', async (t) => {
  const { start, stop, path, snapshot, put } = await isolated(t);
  await start();
  const first = await snapshot();
  assert.equal(first.config.config_version, 'v10');
  assert.equal(first.config.executor_profile.executor, 'CODEX');
  if (process.getuid?.() !== 0) {
    const original = await readFile(path);
    await chmod(dirname(path), 0o500);
    try {
      assert.equal(
        (await put(first, { git_branch_prefix: 'blocked' })).status,
        500,
      );
    } finally {
      await chmod(dirname(path), 0o700);
    }
    assert.deepEqual(await readFile(path), original);
    assert.deepEqual(await snapshot(), first);
  }
  assert.equal(
    first.config.editor.entries[0].uri_template,
    'vscode://vscode-remote/ssh-remote+<lvk_hostname><lvk_workspace_dir>',
  );
  for (const count of [2, 6]) {
    const base = await snapshot();
    const results = await Promise.all(
      Array.from({ length: count }, (_, i) =>
        put(base, {
          git_branch_prefix: 'p' + i,
          pr_auto_description_prompt: 'x'.repeat(250 * i),
        }),
      ),
    );
    assert.equal(results.filter((r) => r.status === 409).length, count - 1);
    const winner = results.find((r) => r.ok);
    assert.ok(winner);
    const saved = (await winner.json()).data;
    assert.notEqual(saved.revision, base.revision);
    assert.deepEqual(await snapshot(), saved);
    assert.deepEqual(JSON.parse(await readFile(path)), saved.config);
  }
  const last = await snapshot();
  assert.equal(
    (await put(last, { git_branch_prefix: 'invalid/prefix' })).status,
    400,
  );
  assert.equal((await put(last, { config_version: 'v9' })).status, 400);
  assert.equal((await put({ config: last.config }, {})).status, 422);
  assert.deepEqual(await snapshot(), last);
  await stop();
  const bytes =
    JSON.stringify({
      ...last.config,
      onboarding_acknowledged: false,
      executor_profile: { executor: 'CLAUDE_CODE', variant: 'KEEP' },
      editor: { entries: [] },
      integration_validation_mode: 'skip',
      showcases: { seen_features: ['workspaces-guide'] },
      language: 'JA',
    }) + '\n';
  await writeFile(path, bytes);
  const before = await stat(path);
  await start();
  const current = await snapshot();
  assert.deepEqual(current.config.executor_profile, {
    executor: 'CLAUDE_CODE',
    variant: 'KEEP',
  });
  assert.equal(current.config.language, 'ja');
  assert.deepEqual(current.config.editor.entries, []);
  assert.ok(
    !(
      'showcases' in current.config ||
      'integration_validation_mode' in current.config
    ),
  );
  assert.equal((await put(last, { language: 'fr' })).status, 409);
  assert.equal((await stat(path)).mtimeMs, before.mtimeMs);
  assert.equal(await readFile(path, 'utf8'), bytes);
});

test('two real tabs keep drafts through conflicts, refetch, failed reload and restart', async (t) => {
  const { start, stop, snapshot, put } = await isolated(t);
  const base = await start();
  const browser = await chromium.launch({
    executablePath: process.env.LVK_E2E_CHROMIUM,
  });
  t.after(() => browser.close());
  const context = await browser.newContext({
    locale: 'en-US',
    viewport: { width: 1440, height: 980 },
  });
  context.setDefaultTimeout(8000);
  let writes = 0;
  context.on('request', (r) => {
    if (r.url() === base + '/api/config') writes++;
  });
  const button = (p, name) =>
    p
      .getByRole('button', { name, exact: true })
      .filter({ visible: true })
      .first();
  const tab = async () => {
    const p = await context.newPage();
    await p.goto(base + '/workspaces/create');
    await button(p, 'Settings').waitFor();
    await expect(p.getByText('Ask LVK', { exact: true })).toHaveCount(0);
    await p.keyboard.press('Escape');
    return p;
  };
  const settings = async (p, section) => {
    await button(p, 'Settings').click();
    await button(p, section).click();
  };
  const prefix = (p) => p.getByPlaceholder('vk', { exact: true });
  const editPrefix = async (p, value) => {
    await settings(p, 'Work defaults');
    await prefix(p).fill(value);
  };
  const editLanguage = async (p) => {
    await settings(p, 'Appearance and input');
    await button(p, 'Browser Default').click();
    await p.getByText('日本語', { exact: true }).click();
  };
  const save = async (p, status) => {
    const response = p.waitForResponse(base + '/api/config');
    await button(p, 'Save').click();
    assert.equal((await response).status(), status);
    if (status === 409)
      await expect(p.getByRole('alert')).toContainText(
        'Settings changed elsewhere',
      );
  };
  const reset = async () => {
    const x = await snapshot();
    assert.ok(
      (await put(x, { language: 'BROWSER', git_branch_prefix: 'vk' })).ok,
    );
  };
  const guide = await tab();
  await guide.keyboard.press('Control+k');
  await guide.getByText('Workspaces Guide', { exact: true }).first().click();
  await expect(
    guide.getByText('Ask LVK', { exact: true }).first(),
  ).toBeVisible();
  await guide.close();
  assert.equal(writes, 0);
  for (const reverse of [false, true]) {
    await reset();
    const prior = await snapshot();
    const a = await tab(),
      b = await tab();
    await editLanguage(a);
    await editPrefix(b, 'review');
    await save(reverse ? b : a, 200);
    await save(reverse ? a : b, 409);
    const { config } = await snapshot();
    assert.deepEqual(config, {
      ...prior.config,
      ...(reverse ? { git_branch_prefix: 'review' } : { language: 'ja' }),
    });
    assert.equal(config.onboarding_acknowledged, false);
    assert.equal(config.disclaimer_acknowledged, false);
    if (reverse) await expect(button(a, '日本語')).toBeVisible();
    else await expect(prefix(b)).toHaveValue('review');
    await a.close();
    await b.close();
  }
  await reset();
  const a = await tab(),
    b = await tab();
  await editPrefix(a, 'winner');
  await editPrefix(b, 'draft');
  await save(a, 200);
  // Reconnection refetches a stale query. The edit must keep its original revision.
  const next = b.waitForResponse(base + '/api/info');
  await b.evaluate(() => {
    const original = Date.now;
    Date.now = () => original() + 360000;
    window.dispatchEvent(new Event('offline'));
    window.dispatchEvent(new Event('online'));
  });
  await next;
  await expect(prefix(b)).toHaveValue('draft');
  await save(b, 409);
  const reload = button(b, 'Discard draft and reload');
  await b.route('**/api/info', (route) =>
    route.fulfill({ status: 503, json: { success: false } }),
  );
  await reload.click();
  await expect(b.getByRole('alert')).toContainText('Reload failed', {
    timeout: 15000,
  });
  await expect(prefix(b)).toHaveValue('draft');
  await b.unroute('**/api/info');
  await reload.click();
  await expect(prefix(b)).toHaveValue('winner');
  await prefix(b).fill('reapplied');
  await save(b, 200);
  assert.equal((await snapshot()).config.git_branch_prefix, 'reapplied');
  await a.close();
  await b.close();
  const old = await tab();
  await editPrefix(old, 'old');
  await stop();
  await start();
  await save(old, 409);
  await expect(prefix(old)).toHaveValue('old');
  await old.close();
  const agents = await tab();
  await settings(agents, 'AI agents');
  const toggle = agents.getByRole('switch', { name: 'Disable agent' }).first();
  await toggle.waitFor();
  const before = await snapshot();
  assert.ok((await put(before, { git_branch_prefix: 'keep' })).ok);
  const count = writes;
  const conflict = agents.waitForResponse(base + '/api/config');
  const refresh = agents.waitForResponse(base + '/api/info');
  await toggle.click();
  assert.equal((await conflict).status(), 409);
  await refresh;
  await expect(agents.getByRole('alert')).toContainText(
    'Settings changed elsewhere',
  );
  assert.equal(writes, count + 1);
  const success = agents.waitForResponse(base + '/api/config');
  await toggle.click();
  assert.equal((await success).status(), 200);
  const updated = await snapshot();
  assert.equal(updated.config.hidden_agents.length, 1);
  assert.equal(updated.config.git_branch_prefix, 'keep');
  assert.equal(updated.config.onboarding_acknowledged, false);
  const restored = agents.waitForResponse(base + '/api/config');
  await agents.getByRole('switch', { name: 'Enable agent' }).first().click();
  assert.equal((await restored).status(), 200);
  assert.deepEqual((await snapshot()).config.hidden_agents, []);
});
