import type {
  InteractionSettingsView,
  SaveInteractionSettings,
} from 'shared/types';
import { makeLocalApiRequest } from './localApiTransport';

export class InteractionSettingsError extends Error {
  constructor(readonly status: number) {
    super(`Interaction settings request failed (${status})`);
  }
}

export async function interactionSettings(
  input?: SaveInteractionSettings
): Promise<InteractionSettingsView> {
  const response = await makeLocalApiRequest('/api/interaction-settings', {
    method: input ? 'PUT' : 'GET',
    headers: { 'Content-Type': 'application/json' },
    ...(input ? { body: JSON.stringify(input) } : {}),
  });
  if (!response.ok) throw new InteractionSettingsError(response.status);
  return response.json();
}
