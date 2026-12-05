const cacheName = 'lvk-push-pet-v1';
const entryPath = '/__lvk_push_pet__';
const accountKey = 'lvk:web-push-pet-account';

export function isWebPushPetAccount(owner: string) {
  return localStorage.getItem(accountKey) === owner;
}
export const pushDeviceChanged = 'lvk-web-push-device-changed';

export function petCacheKey() {
  return new URL(entryPath, window.location.origin);
}

export async function withPetCache<T>(action: (cache: Cache) => Promise<T>) {
  if (!('caches' in window) || !navigator.locks) return;
  // Keep account changes and cache replacement ordered across windows.
  return navigator.locks.request(cacheName, async () =>
    action(await caches.open(cacheName))
  );
}

export async function setWebPushPetAccount(owner: string) {
  try {
    if (isWebPushPetAccount(owner)) return;
    await withPetCache(async (cache) => {
      if (isWebPushPetAccount(owner)) return;
      await cache.delete(petCacheKey());
      localStorage.setItem(accountKey, owner);
    });
  } catch {
    // Notification images are optional even if local storage is unavailable.
  }
}
