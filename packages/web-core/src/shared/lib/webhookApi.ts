import type { SaveWebhook, WebhookSettings } from 'shared/types';
import { makeLocalApiRequest } from './localApiTransport';

const endpoint = '/api/webhooks';

export async function webhookSettings(): Promise<WebhookSettings> {
  const response = await makeLocalApiRequest(endpoint, { cache: 'no-store' });
  if (!response.ok) throw new Error('Webhook settings unavailable');
  return response.json();
}

// Keep credentials out of query state, error messages and mutation caches.
export async function changeWebhook(
  id: string | undefined,
  input: SaveWebhook | null
) {
  const response = await makeLocalApiRequest(
    id ? `${endpoint}/${encodeURIComponent(id)}` : endpoint,
    {
      method: !input ? 'DELETE' : id ? 'PUT' : 'POST',
      ...(input && {
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(input),
      }),
    }
  );
  return response.status;
}
