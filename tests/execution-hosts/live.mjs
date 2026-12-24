// Disposable Main + real Worker and browser. TLS ends at a loopback-only
// proxy. The Worker trusts only the test certificate, even on loopback.
import assert from 'node:assert/strict';
import { spawn, execFileSync } from 'node:child_process';
import { once } from 'node:events';
import {
  copyFile,
  mkdir,
  mkdtemp,
  readFile,
  rm,
  writeFile,
} from 'node:fs/promises';
import { connect } from 'node:net';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { createServer } from 'node:tls';
import { setTimeout as delay } from 'node:timers/promises';
import { chromium, expect } from '@playwright/test';

const root = await mkdtemp(join(tmpdir(), 'lvk-hosts-'));
const main = join(root, 'main');
const workerEnv = { HOME: join(root, 'worker-home'), PATH: '/usr/bin:/bin' };
const worker = join(workerEnv.HOME, '.local/share/lvk-worker');
const address = '127.0.0.1';
const ca = join(root, 'cert.pem');
const key = join(root, 'key.pem');
const binary = join(root, 'bin/lvk-worker');
const children = [];
let logs = '';
let browser, proxy;
const sockets = new Set();
const env = (home) => ({
  HOME: home + '-home',
  LVK_INSTANCE_DIR: home,
  LVK_REQUIRE_ISOLATED_INSTANCE: '1',
  PATH: '/usr/bin:/bin',
  TOKIO_WORKER_THREADS: '2',
});
function start(file, args, env) {
  const process = spawn(file, args, { env, stdio: ['ignore', 'pipe', 'pipe'] });
  children.push(process);
  for (const stream of [process.stderr, process.stdout]) {
    stream.on('data', (data) => {
      logs += data;
    });
  }
  return process;
}
try {
  await mkdir(join(main, 'runtime/worktrees'), { recursive: true });
  await mkdir(workerEnv.HOME);
  await mkdir(join(root, 'bin'));
  await copyFile(
    process.env.LVK_TEST_WORKER ?? 'target/debug/lvk-worker',
    binary,
  );
  await mkdir(env(main).HOME);
  await mkdir(join(main, 'data'));
  const codex = join(main, 'CODEX');
  await writeFile(
    codex,
    await readFile('crates/executors/tests/fixtures/host_query.py'),
    { mode: 0o700 },
  );
  await writeFile(join(main, 'mode'), 'success');
  await writeFile(
    join(main, 'data/profiles.json'),
    JSON.stringify({
      executors: {
        CODEX: {
          DEFAULT: {
            CODEX: {
              base_command_override: "'" + codex.replaceAll("'", "'\\''") + "'",
              env: {
                PROFILE_SENTINEL: 'secret-profile',
                MODEL_FIXTURE: resolve('tests/run-selection'),
                LVK_HOST_QUERY_FIXTURE: main,
              },
            },
          },
        },
      },
    }),
  );
  const startMain = () =>
    start(resolve('target/debug/server'), [], {
      ...env(main),
      HOST: address,
      BACKEND_PORT: '0',
      LVK_AUTH_MODE: 'local',
      LVK_ACCESS_DEPLOYMENT: 'local',
      DISABLE_WORKTREE_CLEANUP: '1',
    });
  let port;
  async function ready(server) {
    await expect
      .poll(
        async () => {
          assert.equal(server.exitCode, null, 'Main stopped before readiness');
          try {
            port = JSON.parse(
              await readFile(join(main, 'ports/vibe-kanban.port'), 'utf8'),
            ).main_port;
            return (await fetch(`http://${address}:${port}/api/health`)).status;
          } catch {
            return 0;
          }
        },
        { timeout: 60000 },
      )
      .toBe(200);
    return `http://${address}:${port}`;
  }
  const server = startMain();
  const base = await ready(server);
  const bearerRequest = await fetch(base + '/api/info', {
    headers: { Authorization: 'Bearer wrong-channel' },
  });
  assert.equal(bearerRequest.status, 401);
  const csrf = (await (await fetch(base + '/api/access/status')).json()).csrf;
  async function api(url, method = 'GET', data) {
    const response = await fetch(base + '/api' + url, {
      method,
      headers: {
        'x-lvk-csrf': csrf,
        Origin: base,
        'Content-Type': 'application/json',
      },
      body: data && JSON.stringify(data),
    });
    assert.equal(response.status, 200, url);
    return (await response.json()).data;
  }
  const alone = (await api('/execution-hosts')).hosts;
  assert.deepEqual(
    alone.map((host) => host.execution_host_id),
    ['main'],
  );
  const internal = await readFile(
    join(main, 'data/access-internal.token'),
    'utf8',
  );
  async function rpc(name, args = {}) {
    const response = await fetch(base + '/api/mcp/native', {
      method: 'POST',
      headers: {
        'x-lvk-internal-token': internal.trim(),
        'Content-Type': 'application/json',
        Accept: 'application/json, text/event-stream',
      },
      body: JSON.stringify({
        jsonrpc: '2.0',
        id: 1,
        method: 'tools/call',
        params: { name, arguments: args },
      }),
    });
    assert.equal(response.status, 200, name);
    const result = (await response.json()).result;
    assert.equal(result?.isError, false, name);
    assert.ok(!JSON.stringify(result).includes('secret-'), name);
    return result.structuredContent;
  }
  const info = await api('/info');
  await api('/config', 'PUT', {
    expected_revision: info.revision,
    config: {
      ...info.config,
      language: 'EN',
      disclaimer_acknowledged: true,
      onboarding_acknowledged: true,
    },
  });
  const project = await api('/local/v1/projects', 'POST', {
    name: 'Worker fixture',
    key: 'HOST',
    color: '210 80% 52%',
  });
  execFileSync(
    'openssl',
    [
      'req',
      '-x509',
      '-newkey',
      'rsa:2048',
      '-nodes',
      '-days',
      '1',
      '-subj',
      '/CN=localhost',
      '-addext',
      'subjectAltName=IP:127.0.0.1',
      '-addext',
      'basicConstraints=critical,CA:FALSE',
      '-keyout',
      key,
      '-out',
      ca,
    ],
    { stdio: 'ignore' },
  );
  proxy = createServer(
    { key: await readFile(key), cert: await readFile(ca) },
    (socket) => {
      const upstream = connect(port, address);
      sockets.add(socket);
      socket.on('close', () => {
        sockets.delete(socket);
        upstream.destroy();
      });
      upstream.on('close', () => socket.destroy());
      upstream.on('error', () => socket.destroy());
      socket.on('error', () => upstream.destroy());
      socket.pipe(upstream).pipe(socket);
    },
  );
  proxy.listen(0, address);
  await once(proxy, 'listening');
  browser = await chromium.launch({ headless: true });
  const page = await browser.newPage({
    viewport: { width: 1440, height: 920 },
  });
  page.setDefaultTimeout(15000);
  await page.route(
    (url) => url.origin !== base,
    (route) => route.abort(),
  );
  await page.goto(base + '/projects/' + project.id);
  const metrics = page.getByTestId('environment-metrics');
  for (const metric of ['CPU', 'RAM', 'DISK']) {
    await expect(
      metrics.getByRole('button', { name: new RegExp(metric, 'i') }),
    ).toContainText(/\d+%/);
  }
  await expect(metrics).toContainText('SWAP');
  await page.getByTestId('environment-hostname').click();
  const button = (name) => page.getByRole('button', { name, exact: true });
  await button('View execution hosts').click();
  await button('Register a Worker').click();
  await page.locator('#worker-display-name').fill('Live Worker');
  await button('Issue registration token').click();
  const token = await page.locator('[role="status"] code').innerText();
  await button('Hide token').click();
  const register = spawn(
    binary,
    ['register', `https://${address}:${proxy.address().port}`, '--ca', ca],
    { env: workerEnv, stdio: 'pipe', timeout: 20000 },
  );
  children.push(register);
  const registered = once(register, 'close');
  let registration = '';
  for (const stream of [register.stdout, register.stderr]) {
    stream.on('data', (chunk) => {
      registration += chunk;
    });
  }
  register.stdin.end(token + '\n');
  assert.equal((await registered)[0], 0, 'Worker registration failed');
  const fingerprint = registration.match(/SHA256:[A-Za-z0-9+/]+/)[0];
  const workerProcess = start(binary, ['run'], workerEnv);
  const row = page.getByRole('article', { name: 'Live Worker' });
  await expect
    .poll(
      async () =>
        (await api('/execution-hosts')).hosts[1]?.observation?.timestamp,
      { timeout: 15000 },
    )
    .toBeTruthy();
  const hosts = await rpc('list_execution_hosts');
  assert.equal(hosts.hosts.length, 2);
  assert.equal(hosts.hosts[1].fingerprint, fingerprint);
  for (const execution_host_id of [undefined, 'main']) {
    const models = await rpc('list_models', {
      engine: 'CODEX',
      execution_host_id,
    });
    assert.ok(models.models.length);
    // Respect the existing Codex account probe rate limit.
    await delay(5100);
    const usage = await rpc('get_provider_usage', {
      engine: 'codex',
      execution_host_id,
    });
    assert.equal(usage.account_context, 'server_default');
    assert.equal(
      usage.result.quota?.status,
      'unsupported',
      usage.result.reason,
    );
  }
  assert.ok((await rpc('get_resource_observation')).timestamp);
  await button('Refresh list').click();
  await expect(row).toContainText(fingerprint);
  await row.locator('summary').click();
  await row
    .getByRole('button', { name: 'Check CLI versions and sign-in' })
    .click();
  await expect(row).toContainText('Not installed');
  const revoke = row.getByRole('button', { name: 'Revoke registration' });
  await revoke.click();
  await revoke.click();
  await expect(row).toContainText('Revoked');
  await expect(row).toContainText('Past observation');
  await expect
    .poll(() => workerProcess.exitCode, { timeout: 10000 })
    .not.toBeNull();
  for (const event of [
    'Worker registered',
    'Worker authentication succeeded',
    'Worker registration revoked',
  ]) {
    assert.ok(logs.includes(event), event);
  }
  const identity = JSON.parse(
    await readFile(join(worker, 'data/worker/identity.json'), 'utf8'),
  );
  await browser.close();
  browser = undefined;
  const stopped = once(server, 'exit');
  server.kill('SIGTERM');
  await stopped;
  const base2 = await ready(startMain());
  const restored = (await (await fetch(base2 + '/api/execution-hosts')).json())
    .data.hosts[1];
  assert.equal(restored.execution_host_id, identity.host_id);
  assert.equal(restored.fingerprint, fingerprint);
  assert.ok(restored.revoked_at);
  assert.equal(restored.online, false);
  assert.equal(restored.observation, null);
  assert.equal(restored.hostname, null);
  assert.ok(!logs.includes(token) && !registration.includes(token));
  assert.ok(!logs.includes(JSON.stringify(identity.key)));
  console.log(
    'PASS isolated UI + Main + TLS Worker registration, fingerprint, status, revocation, historical observation, cold restart and logs',
  );
} finally {
  await browser?.close();
  for (const socket of sockets) socket.destroy();
  proxy?.close();
  for (const child of children.reverse()) {
    if (child.exitCode !== null || child.signalCode !== null) continue;
    const done = once(child, 'exit');
    const force = setTimeout(() => child.kill('SIGKILL'), 15000);
    child.kill('SIGTERM');
    await done;
    clearTimeout(force);
  }
  await rm(root, { recursive: true, force: true });
}
