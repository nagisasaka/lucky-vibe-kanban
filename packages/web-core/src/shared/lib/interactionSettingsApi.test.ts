import { describe, expect, it, vi } from 'vitest';
import { interactionSettings } from './interactionSettingsApi';
import { makeLocalApiRequest } from './localApiTransport';

vi.mock('./localApiTransport', () => ({ makeLocalApiRequest: vi.fn() }));

describe('Interaction settings API', () => {
  it('sends only selected changes with the original revision and reports denial or conflict', async () => {
    const request = vi.mocked(makeLocalApiRequest);
    request.mockResolvedValueOnce(new Response(null, { status: 403 }));
    await expect(interactionSettings()).rejects.toMatchObject({ status: 403 });
    const input = {
      revision: 7,
      changes: [
        { function: 'get_run', timing: 'before' as const, content: '' },
        { function: 'get_run_result', timing: 'after' as const, content: null },
      ],
    };
    request.mockResolvedValueOnce(new Response(null, { status: 409 }));
    await expect(interactionSettings(input)).rejects.toMatchObject({
      status: 409,
    });
    expect(request).toHaveBeenLastCalledWith(
      '/api/interaction-settings',
      expect.objectContaining({ method: 'PUT', body: JSON.stringify(input) })
    );
  });
});
