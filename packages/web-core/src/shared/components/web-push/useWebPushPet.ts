import { useEffect } from 'react';
import { currentLocalUserId } from '@/shared/lib/localIdentity';
import { endpointHash } from './endpointHash';
import {
  notificationPetFrames,
  notificationPetSource,
} from '@/features/pets/notificationFrames';

import {
  isWebPushPetAccount,
  petCacheKey,
  pushDeviceChanged,
  withPetCache,
} from './petNotificationCache';

const selectionHeader = 'x-lvk-pet-selection';
const endpointHeader = 'x-lvk-pet-endpoint';

export async function synchronizeWebPushPet(
  preferences: unknown,
  signal: AbortSignal
) {
  const owner = currentLocalUserId();
  if (
    !window.isSecureContext ||
    !('caches' in window) ||
    !navigator.locks ||
    !isWebPushPetAccount(owner)
  )
    return;
  const current = () =>
    !signal.aborted &&
    currentLocalUserId() === owner &&
    isWebPushPetAccount(owner);
  const selected = notificationPetSource(preferences, owner);
  const key = petCacheKey();
  const selection = selected
    ? JSON.stringify([owner, selected.url, selected.version])
    : null;
  await withPetCache(async (cache) => {
    if (!current()) return;
    const entry = await cache.match(key);
    if (
      entry &&
      (!selection || entry.headers.get(selectionHeader) !== selection)
    ) {
      await cache.delete(key);
    }
  });
  if (
    !selected ||
    !selection ||
    !current() ||
    !('serviceWorker' in navigator) ||
    !('Notification' in window)
  )
    return;

  const registration = await navigator.serviceWorker.getRegistration('/');
  const subscription = await registration?.pushManager.getSubscription();
  const hash =
    subscription && Notification.permission === 'granted'
      ? await endpointHash(subscription.endpoint)
      : null;

  const cached = await withPetCache(async (cache) => {
    if (!current()) return false;
    const entry = await cache.match(key);
    if (!entry || entry.headers.get(selectionHeader) !== selection)
      return false;
    if (hash && entry.headers.get(endpointHeader) === hash) return true;
    await cache.delete(key);
    return false;
  });
  if (!hash || !current()) return;

  const response = await fetch('/api/web-push', {
    credentials: 'same-origin',
    signal,
  });
  // A network or server error says nothing about ownership. Preserve a
  // matching cache so offline notifications can still use it.
  if (!response.ok) return;
  const status: { registrations: { endpoint_hash: string }[] } =
    await response.json();
  if (!status.registrations.some((item) => item.endpoint_hash === hash)) {
    await withPetCache(async (cache) => {
      const entry = await cache.match(key);
      if (
        current() &&
        entry?.headers.get(selectionHeader) === selection &&
        entry.headers.get(endpointHeader) === hash
      ) {
        await cache.delete(key);
      }
    });
    return;
  }
  if (cached || !current()) return;

  const icons = await notificationPetFrames(selected, signal);
  await withPetCache(async (cache) => {
    if (!current()) return;
    const active = await registration?.pushManager.getSubscription();
    if (!current() || active?.endpoint !== subscription?.endpoint) return;
    await cache.put(
      key,
      new Response(JSON.stringify({ hash, icons }), {
        headers: { [selectionHeader]: selection, [endpointHeader]: hash },
      })
    );
  });
}

export function useWebPushPet(enabled: boolean, preferences: unknown) {
  const owner = currentLocalUserId();
  useEffect(() => {
    if (!enabled) return;
    let operation: AbortController | undefined;
    const sync = () => {
      operation?.abort();
      operation = new AbortController();
      void synchronizeWebPushPet(preferences, operation.signal).catch(() => {});
    };
    const onVisible = () => {
      if (document.visibilityState === 'visible') sync();
    };
    window.addEventListener(pushDeviceChanged, sync);
    window.addEventListener('online', sync);
    document.addEventListener('visibilitychange', onVisible);
    sync();
    return () => {
      operation?.abort();
      window.removeEventListener(pushDeviceChanged, sync);
      window.removeEventListener('online', sync);
      document.removeEventListener('visibilitychange', onVisible);
    };
  }, [enabled, preferences, owner]);
}
