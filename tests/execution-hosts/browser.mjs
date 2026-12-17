// Real host settings and i18n, served entirely from memory in a clean browser.
// The HTTP fixtures exercise the UI contract independently of the server tests.
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import path from 'node:path';
import { readFile } from 'node:fs/promises';
import { chromium, expect } from '@playwright/test';
import { build } from '../build-fixture.mjs';

const root = process.cwd();
const atlas = await readFile(
  'packages/public/pets/lvk-rabbit/spritesheet.webp'
);
const bundle = await build({
  entryPoints: ['tests/host-pet/browser.fixture.tsx'],
  bundle: true,
  write: false,
  outdir: 'test-results/execution-hosts',
  format: 'iife',
  jsx: 'automatic',
  define: { 'import.meta.env.DEV': 'false', 'import.meta.hot': 'undefined' },
  alias: {
    '@/shared/dialogs/settings/SettingsDialog': path.resolve(
      'tests/pets/settings-dialog.fixture.ts'
    ),
    'virtual:executor-schemas': path.resolve(
      'tests/pets/integration.schemas.fixture.ts'
    ),
    '@': path.resolve('packages/web-core/src'),
  },
  nodePaths: [path.resolve('packages/web-core/node_modules')],
  loader: {
    '.woff2': 'dataurl',
    '.woff': 'dataurl',
    '.ttf': 'dataurl',
    '.svg': 'dataurl',
  },
});
const script = bundle.outputFiles.find((file) =>
  file.path.endsWith('.js')
).text;
const css = execFileSync(
  path.resolve('packages/local-web/node_modules/.bin/tailwindcss'),
  [
    '-c',
    'tailwind.new.config.js',
    '--content',
    '../web-core/src/**/*.{ts,tsx},../ui/src/**/*.{ts,tsx},../../tests/host-pet/*.tsx',
    '-i',
    '../web-core/src/app/styles/new/index.css',
  ],
  {
    cwd: path.join(root, 'packages/local-web'),
    stdio: 'pipe',
    maxBuffer: 8 * 1024 * 1024,
  }
);
const known = (value) => ({ status: 'known', value });
const workerId = 'fb071dd1-702a-431f-9197-f0e1ac7c3ab9';
const token = 'ephemeral-private-browser-token-fixture';
const fingerprint = 'SHA256:' + 'a'.repeat(43);
const hostile = '<img src=x onerror="window.leaked=true">';
const timestamp = '2025-04-15T14:06:02Z';
const worker = {
  execution_host_id: workerId,
  display_name: 'Compiler ' + hostile,
  hostname: 'same-machine',
  os: 'linux',
  arch: 'x86_64',
  version: '1.2.3',
  fingerprint,
  online: true,
  past: false,
  registered_at: timestamp,
  revoked_at: null,
  observation: {
    timestamp,
    system_visible: {
      cpu_usage: { percent: known(63) },
      online_cpu_count: known(8),
      memory_total_bytes: known(8 * 2 ** 30),
      memory_available_bytes: known(2 * 2 ** 30),
      swap_total_bytes: { status: 'unknown' },
      swap_used_bytes: { status: 'unknown' },
    },
    cgroup: {
      cpu_quota_cores: known(2),
      memory_max_bytes: { status: 'unlimited' },
    },
    disks: [
      {
        target: 'worktree_base',
        observation: known({
          total_bytes: 100 * 2 ** 30,
          used_bytes: 80 * 2 ** 30,
          used_percent: 80,
          available_bytes: 15 * 2 ** 30,
        }),
      },
    ],
  },
};
const browser = await chromium.launch({
  executablePath: process.env.LVK_E2E_CHROMIUM,
});
const errors = [];
try {
  for (const isAdmin of [true, false]) {
    const width = isAdmin ? 360 : 1280;
    const page = await browser.newPage({ viewport: { width, height: 900 } });
    page.on('pageerror', (error) => errors.push(error.message));
    const operations = [];
    let codexQuota = { status: 'unsupported' };
    const host = { ...worker };
    const success = (data) => ({ json: { success: true, data } });
    const api = '/api/execution-hosts';
    await page.route('**/*', async (route) => {
      const request = route.request();
      const url = new URL(request.url()).pathname;
      if (url === '/')
        return route.fulfill({
          contentType: 'text/html',
          body: `<!doctype html><html class="${isAdmin ? 'dark' : ''}"><head><meta name="viewport" content="width=device-width,initial-scale=1"><link rel="stylesheet" href="/style.css"></head><body><div id="root"></div><script src="/app.js"></script></body></html>`,
        });
      if (url === '/app.js')
        return route.fulfill({ contentType: 'text/javascript', body: script });
      if (url === '/style.css')
        return route.fulfill({ contentType: 'text/css', body: css });
      if (url === '/pets/lvk-rabbit/spritesheet.webp')
        return route.fulfill({ contentType: 'image/webp', body: atlas });
      if (url === '/api/host-display-name')
        return route.fulfill(success({ host_display_name: null }));
      if (!url.startsWith(api)) return route.fulfill(success({}));
      if (url === api && request.method() === 'GET')
        return route.fulfill(
          success({
            can_manage: isAdmin,
            can_read_usage: isAdmin,
            hosts: [
              {
                ...worker,
                execution_host_id: 'main',
                display_name: 'Main',
                fingerprint: null,
                observation: null,
              },
              host,
              {
                ...worker,
                execution_host_id: '066f7d69-c658-425a-9fbe-715afbc94e02',
                display_name: 'Offline',
                online: false,
                past: true,
              },
            ],
          })
        );
      const body = request.postDataJSON();
      operations.push([url, request.method(), body]);
      if (url === api + '/tokens')
        return route.fulfill(
          success({
            token,
            expires_at: new Date(Date.now() + 600_000).toISOString(),
          })
        );
      if (url === api + '/' + workerId + '/revoke') {
        Object.assign(host, {
          revoked_at: timestamp,
          online: false,
          past: true,
        });
        return route.fulfill(success(null));
      }
      if (url === api + '/' + workerId + '/query') {
        if (body.kind === 'status')
          return route.fulfill(
            success({
              codex: {
                installed: true,
                version: '0.9.0',
                authentication: 'authenticated',
              },
              claude_code: {
                installed: false,
                version: null,
                authentication: 'not_installed',
              },
            })
          );
        if (body.kind === 'models')
          return route.fulfill(
            success({
              models: [
                {
                  id: 'model-a',
                  name: hostile,
                  reasoning_options: [{ id: 'high', label: 'High' }],
                },
              ],
            })
          );
        if (body.engine === 'codex') return route.fulfill(success(codexQuota));
        return route.fulfill(
          success({
            result: {
              quota: {
                observedAt: new Date(Date.now() - 1000).toISOString(),
                status: 'fresh',
                data: { five_hour: { utilization: 27 } },
              },
            },
          })
        );
      }
      return route.fulfill({ status: 404 });
    });

    await page.goto('http://127.0.0.1/?lang=' + (isAdmin ? 'ja' : 'en'));
    const settings = page.getByTestId('host-pet-settings');
    const current = settings.getByRole('article', { name: host.display_name });
    const past = settings.getByRole('article', { name: 'Offline' });
    await settings
      .getByRole('button', {
        name: isAdmin ? '実行ホスト一覧を開く' : 'View execution hosts',
      })
      .click();
    await expect(settings.getByRole('article')).toHaveCount(3);
    await expect(current).toContainText(fingerprint);
    await expect(current).toContainText(hostile);
    await expect(past).toContainText(
      isAdmin ? '過去の観測値' : 'Past observation'
    );
    for (const text of [
      '2025',
      '63%',
      '6 GiB / 8 GiB',
      '15 GiB / 100 GiB',
      '— / —',
    ])
      await expect(past).toContainText(text);
    await expect(past.locator('summary')).toHaveCount(0);
    await current.locator('summary').click();
    assert.deepEqual(operations, []);
    const button = (where, name) =>
      where.getByRole('button', { name, exact: true });
    await button(
      current,
      isAdmin
        ? 'CLI バージョンと認証状態を確認'
        : 'Check CLI versions and sign-in'
    ).click();
    await expect(current).toContainText(isAdmin ? '認証済み' : 'Signed in');
    await expect(current).toContainText(isAdmin ? '未導入' : 'Not installed');
    await button(
      current,
      isAdmin ? 'Codex のモデル・推論深度' : 'Codex models and reasoning'
    ).click();
    await expect(current).toContainText('High');
    await expect(current.locator('img')).toHaveCount(0);
    assert.equal(await page.evaluate(() => window.leaked), undefined);
    assert.deepEqual(operations, [
      [api + '/' + workerId + '/query', 'POST', { kind: 'status' }],
      [
        api + '/' + workerId + '/query',
        'POST',
        { kind: 'models', engine: 'codex' },
      ],
    ]);
    if (isAdmin) {
      await button(current, 'Codex の利用枠').click();
      await expect(current).toContainText('CLI を更新してください');
      codexQuota = { result: { status: 'unavailable' } };
      await button(current, 'Codex の利用枠').click();
      await expect(current).toContainText('取得不可');
      await expect(current).not.toContainText('期限切れ');
      codexQuota = {
        result: {
          quota: {
            status: 'fresh',
            observedAt: timestamp,
            data: { rateLimits: { primary: { usedPercent: 13 } } },
          },
        },
      };
      await button(current, 'Codex の利用枠').click();
      await expect(current).toContainText('期限切れ');
      await expect(current).not.toContainText('87%');
      await button(current, 'Claude Code の利用枠').click();
      await expect(current).toContainText('73%');
      await expect(current).toContainText('High');
      await expect(current).toContainText('認証済み');
      await settings.getByText('Worker を登録', { exact: true }).click();
      await expect(
        settings.getByText(
          'このWorkerを登録すると、実行環境がLVKインスタンスの信頼範囲に加わります。このWorkerで動作するAgentは、Main上のAgentと同等のLVK操作を実行できます。信頼できる環境だけを登録してください。',
          { exact: true }
        )
      ).toBeVisible();
      await expect(settings).toContainText('OS 権限と CLI 利用枠');
      const issue = button(settings, '登録トークンを発行');
      await expect(settings).toContainText('10分間、1回だけ');
      await expect(issue).toBeDisabled();
      const input = settings.locator('#worker-display-name');
      await input.fill('a'.repeat(81));
      await expect(issue).toBeDisabled();
      await input.fill(' Test worker ');
      await issue.click();
      await expect(settings.getByText(token, { exact: true })).toBeVisible();
      assert.deepEqual(operations.at(-1), [
        api + '/tokens',
        'POST',
        { display_name: 'Test worker' },
      ]);
      await button(settings, 'トークンを非表示にする').click();
      await expect(settings.getByText(token, { exact: true })).toHaveCount(0);
      assert.equal(
        await page.evaluate(
          (t) => JSON.stringify([localStorage, sessionStorage]).includes(t),
          token
        ),
        false
      );
    } else {
      await expect(settings.getByText('Register a Worker')).toHaveCount(0);
      await expect(settings.getByText('Revoke registration')).toHaveCount(0);
      await expect(current.getByRole('button', { name: /quota/ })).toHaveCount(
        0
      );
    }
    assert.equal(
      await page.evaluate(
        () => document.documentElement.scrollWidth > innerWidth
      ),
      false
    );
    if (process.env.LVK_TEST_SCREENSHOTS)
      await page.screenshot({
        path: path.join(
          process.env.LVK_TEST_SCREENSHOTS,
          'execution-hosts-' + width + '.png'
        ),
        fullPage: true,
      });
    if (isAdmin) {
      const revoke = button(current, '登録を失効');
      await revoke.click();
      await button(current, 'キャンセル').click();
      assert.equal(operations.length, 7);
      await revoke.click();
      await revoke.click();
      await expect(current).toContainText('失効済み');
      await expect(current.locator('summary')).toHaveCount(0);
      await expect(current).toContainText('過去の観測値');
      assert.deepEqual(operations.at(-1), [
        api + '/' + workerId + '/revoke',
        'POST',
        {},
      ]);
    } else {
      host.online = false;
      host.past = true;
      await button(settings, 'Refresh list').click();
      await expect(current.locator('summary')).toHaveCount(0);
      await expect(current).toContainText('Past observation');
      host.online = true;
      await button(settings, 'Refresh list').click();
      await expect(current.locator('summary')).toHaveCount(1);
      await expect(current).not.toContainText('Signed in');
      assert.equal(operations.length, 2);
    }
    await page.close();
  }
  assert.deepEqual(errors, []);
  console.log(
    'Execution hosts UI passed: admin/member, JA/EN, mobile dark/desktop light, token, fingerprint, explicit queries, offline, revocation, escaping'
  );
} finally {
  await browser.close();
}
