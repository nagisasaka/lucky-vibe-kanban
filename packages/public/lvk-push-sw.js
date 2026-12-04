/* No fetch handler: authenticated pages and API responses are never cached. */
self.addEventListener('install', () => self.skipWaiting());
self.addEventListener('activate', (event) => event.waitUntil(self.clients.claim()));

const eventKinds = new Set([
  'started',
  'succeeded',
  'failed',
  'cancelled',
  'input_requested',
  'async_questions',
  'approval_requested',
]);

function sameOriginUrl(value) {
  if (typeof value !== 'string' || !value) return null;
  try {
    const url = new URL(value, self.location.origin);
    return url.origin === self.location.origin && !url.username && !url.password
      ? url
      : null;
  } catch {
    return null;
  }
}

function readPush(data) {
  if (
    !data ||
    data.title !== 'LVK' ||
    typeof data.body !== 'string' ||
    typeof data.tag !== 'string' ||
    new TextEncoder().encode(JSON.stringify(data)).length > 3800
  ) return null;
  const url = sameOriginUrl(data.url);
  if (!url || !/^\/projects\/[0-9a-f-]+\/issues\/[0-9a-f-]+\/workspaces\/[0-9a-f-]+$/.test(url.pathname)) return null;
  const { event, event_title, issue_line, tag } = data;
  const extended = ['event', 'event_title', 'issue_line'].some(
    (field) => Object.hasOwn(data, field)
  );
  if (!extended) {
    // Previously sent notifications can still arrive after worker activation.
    return /^lvk:[1-9][0-9]{0,18}$/.test(tag)
      ? { title: data.title, body: data.body, tag, url }
      : null;
  }
  if (
    !/^lvk:[0-9]{39}$/.test(tag) ||
    !eventKinds.has(event) ||
    typeof event_title !== 'string' ||
    !event_title.trim() ||
    typeof issue_line !== 'string' ||
    !issue_line.trim() ||
    data.body !== `${event_title} · ${issue_line}`
  ) return null;
  return { title: event_title, body: issue_line, event, tag, url };
}

const petState = {
  started: 'running-right',
  succeeded: 'jumping',
  failed: 'failed',
  cancelled: 'failed',
  input_requested: 'waving',
  async_questions: 'waiting',
  approval_requested: 'waving',
};
const defaultIcon = '/apple-touch-icon.png?v=white-1';

async function petIcon(kind) {
  if (!kind) return defaultIcon;
  try {
    const cache = await caches.open('lvk-push-pet-v1');
    const entry = await cache.match(new URL('/__lvk_push_pet__', self.location.origin));
    if (!entry) return defaultIcon;
    const subscription = await self.registration.pushManager.getSubscription();
    if (!subscription) return defaultIcon;
    const digest = await crypto.subtle.digest('SHA-256', new TextEncoder().encode(subscription.endpoint));
    const hash = Array.from(new Uint8Array(digest), (byte) =>
      byte.toString(16).padStart(2, '0')
    ).join('');
    const stored = await entry.json();
    const icon = stored.icons?.[petState[kind]];
    if (stored.hash === hash && typeof icon === 'string' &&
        icon.length <= 64 * 1024 && icon.startsWith('data:image/png;base64,iVBORw0KGgo')) {
      return icon;
    }
  } catch {
    // A cache or image failure still allows text delivery.
  }
  return defaultIcon;
}

let pending = Promise.resolve();
self.addEventListener('push', (event) => {
  pending = pending.catch(() => {}).then(async () => {
    if (!event.data) return;
    let data;
    try {
      data = readPush(event.data.json());
    } catch {
      return;
    }
    if (!data) return;
    let receipts;
    const key = new Request(`${self.location.origin}/__lvk_push_receipt__/${data.tag}`);
    try {
      receipts = await caches.open('lvk-push-receipts-v1');
      if (await receipts.match(key)) return;
    } catch {
      // Cache Storage is optional for delivery.
    }
    const icon = await petIcon(data.event);
    const options = {
      body: data.body, tag: data.tag, renotify: false,
      data: { url: data.url.href }, icon, badge: '/lvk-push-badge.png',
    };
    try {
      await self.registration.showNotification(data.title, options);
    } catch (error) {
      if (icon === defaultIcon) throw error;
      await self.registration.showNotification(data.title, { ...options, icon: defaultIcon });
    }
    if (receipts) await receipts.put(key, new Response('seen')).then(async () => {
      const keys = await receipts.keys();
      for (const old of keys.slice(0, Math.max(0, keys.length - 256))) await receipts.delete(old);
    }).catch(() => {});
  });
  event.waitUntil(pending);
});

self.addEventListener('notificationclick', (event) => {
  event.notification.close();
  event.waitUntil((async () => {
    const url = sameOriginUrl(event.notification.data?.url || '/');
    if (!url) return;
    const windows = await self.clients.matchAll({ type: 'window', includeUncontrolled: true });
    const existing = windows.find((client) => client.url === url.href);
    if (existing) await existing.focus();
    else await self.clients.openWindow(url.href);
  })());
});
