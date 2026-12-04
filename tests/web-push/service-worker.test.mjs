import test from 'node:test';
import assert from 'node:assert/strict';
import vm from 'node:vm';
import { readFileSync } from 'node:fs';
import { webcrypto } from 'node:crypto';

function fixture({ storageUnavailable = false, rejectPetIcon = false } = {}) {
  const handlers = {}, shown = [], attemptedIcons = [], opened = [], focused = [];
  const receipts = new Map();
  const target = 'https://lvk.example/projects/aa/issues/bb/workspaces/cc?session_id=dd';
  const self = {
    location: { origin: 'https://lvk.example' },
    addEventListener: (name, fn) => { handlers[name] = fn; },
    skipWaiting: async () => {},
    registration: {
      pushManager: { getSubscription: async () => ({ endpoint: 'test-endpoint' }) },
      showNotification: async (...args) => {
        attemptedIcons.push(args[1].icon);
        if (rejectPetIcon && args[1].icon.startsWith('data:'))
          throw new Error('fixture rejects custom image');
        shown.push(args);
      },
    },
    clients: {
      claim: async () => {},
      matchAll: async () => [{ url: target, focus: async () => focused.push(target) }],
      openWindow: async (url) => opened.push(url),
    },
  };
  vm.runInNewContext(readFileSync(new URL('../../packages/public/lvk-push-sw.js', import.meta.url), 'utf8'), {
    self, URL, Request, Response, TextEncoder, crypto: webcrypto,
    caches: { open: async (name) => {
      if (storageUnavailable) throw new Error('fixture disables Cache Storage');
      if (rejectPetIcon && name === 'lvk-push-pet-v1') {
        const bytes = new Uint8Array(await webcrypto.subtle.digest(
          'SHA-256', new TextEncoder().encode('test-endpoint')
        ));
        const hash = Buffer.from(bytes).toString('hex');
        return {
          match: async () => Response.json({
            hash, icons: { waving: 'data:image/png;base64,iVBORw0KGgo' }
          })
        };
      }
      return {
        match: async (key) => receipts.get(key.url),
        put: async (key, value) => receipts.set(key.url, value),
        keys: async () => [...receipts.keys()].map((url) => new Request(url)),
        delete: async (key) => receipts.delete(key.url),
      };
    } },
  });
  const emit = async (name, event) => {
    let promise; handlers[name]({ ...event, waitUntil: (p) => { promise = p; } }); await promise;
  };
  return { shown, attemptedIcons, opened, focused, target, emit };
}
test('closed-tab push displays minimal text once across duplicate delivery', async () => {
  const f = fixture();
  const data = { title: 'LVK', body: 'Codex needs an answer.', tag: 'lvk:1', url: f.target };
  await Promise.all([f.emit('push', { data: { json: () => data } }), f.emit('push', { data: { json: () => data } })]);
  assert.equal(f.shown.length, 1);
  assert.equal(f.shown[0][1].renotify, false);
  assert.equal(f.opened.length, 0); // Push never opens/answers/approves on its own.
});
function compatiblePayload(url, event = 'input_requested') {
  const event_title = '回答待ち';
  const issue_line = 'LOCAL-628 Apalisの導入';
  return {
    title: 'LVK',
    body: `${event_title} · ${issue_line}`,
    event,
    event_title,
    issue_line,
    url,
    tag: 'lvk:' + '1'.padStart(39, '0'),
  };
}

test('one payload preserves the old title and body while the new worker uses display fields', async () => {
  const f = fixture();
  const data = compatiblePayload(f.target + '&push_target=input%3Aaa%3Abb');
  assert.equal(data.title, 'LVK');
  assert.match(data.tag, /^lvk:\d+$/);
  assert.equal(data.body, '回答待ち · LOCAL-628 Apalisの導入');
  await f.emit('push', { data: { json: () => data } });
  await f.emit('push', { data: { json: () => data } });
  assert.equal(f.shown.length, 1);
  assert.equal(f.shown[0][0], data.event_title);
  assert.equal(f.shown[0][1].body, data.issue_line);
  assert.equal(f.shown[0][1].data.url, data.url);
  assert.equal(f.shown[0][1].icon, '/apple-touch-icon.png?v=white-1');
  for (const other of [2, 3, 4, 5, 6, 7]) {
    const event = ['started', 'succeeded', 'failed', 'cancelled', 'async_questions', 'approval_requested'][other - 2];
    await f.emit('push', { data: { json: () => ({
      ...compatiblePayload(f.target, event),
      tag: 'lvk:' + String(other).padStart(39, '0'),
    }) } });
  }
  assert.equal(f.shown.length, 7);
  await f.emit('push', { data: { json: () => ({
    title: 'LVK', body: 'Legacy payload', tag: 'lvk:1', url: f.target,
  }) } });
  assert.equal(f.shown.length, 8);
  assert.equal(f.shown[7][0], 'LVK');
  assert.equal(f.shown[7][1].body, 'Legacy payload');
});

test('malformed compatible payloads are discarded without tearing down delivery', async () => {
  const f = fixture();
  const valid = compatiblePayload(f.target);
  for (const data of [
    { ...valid, event: 'unexpected' },
    { ...valid, event_title: [] },
    { ...valid, issue_line: null },
    { ...valid, body: 'inconsistent' },
    { ...valid, tag: 'lvk:1' },
    { ...valid, url: ['relative'] },
    { ...valid, url: 'https://name@lvk.example/projects/aa/issues/bb/workspaces/cc' },
    { ...valid, body: '日'.repeat(3800) },
    { title: 'LVK', body: 'x', tag: valid.tag, url: f.target },
  ]) {
    await f.emit('push', { data: { json: () => data } });
  }
  await f.emit('push', { data: { json: () => { throw new SyntaxError(); } } });
  assert.equal(f.shown.length, 0);
  await f.emit('push', { data: { json: () => valid } });
  assert.equal(f.shown.length, 1);
});

test('notification text survives unavailable Cache Storage or a rejected custom icon', async () => {
  for (const setup of [{ storageUnavailable: true }, { rejectPetIcon: true }]) {
    const f = fixture(setup);
    const data = compatiblePayload(f.target);
    await f.emit('push', { data: { json: () => data } });
    assert.equal(f.shown.length, 1);
    assert.equal(f.shown[0][0], data.event_title);
    assert.equal(f.shown[0][1].icon, '/apple-touch-icon.png?v=white-1');
    if (setup.rejectPetIcon) {
      assert.deepEqual(f.attemptedIcons, [
        'data:image/png;base64,iVBORw0KGgo',
        '/apple-touch-icon.png?v=white-1',
      ]);
    }
  }
});

test('click focuses exact target or opens authenticated SPA path; external URL is rejected', async () => {
  const f = fixture();
  const click = (url) => f.emit('notificationclick', { notification: { close() {}, data: { url } } });
  await click(f.target);
  assert.equal(f.focused.length, 1);
  const questionUrl = f.target + '&agent_run_id=ee&push_target=async%3A11111111-1111-4111-8111-111111111111%3Abatch-1';
  await click(questionUrl);
  assert.deepEqual(f.opened, [questionUrl]);
  await click('https://attacker.example/');
  assert.equal(f.opened.length, 1);
});
test('push refuses foreign origins, arbitrary paths and malformed tags', async () => {
  const f = fixture();
  for (const [url, tag] of [['https://evil.example/projects/aa/issues/bb/workspaces/cc', 'lvk:1'], ['/api/approvals/x/respond', 'lvk:2'], [f.target, 'bad']]) {
    await f.emit('push', { data: { json: () => ({ title: 'LVK', body: 'x', tag, url }) } });
  }
  assert.equal(f.shown.length, 0);
});
test('installed web app and Service Worker share the root scope', () => {
  const manifest=JSON.parse(readFileSync(new URL('../../packages/public/site.webmanifest',import.meta.url),'utf8'));
  assert.equal(manifest.scope,'/');
  assert.equal(manifest.start_url,'/');
  assert.equal(manifest.id,'/');
  assert.equal(manifest.display,'standalone');
});
