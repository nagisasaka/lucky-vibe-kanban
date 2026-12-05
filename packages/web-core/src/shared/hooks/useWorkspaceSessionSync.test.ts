import { QueryClient, QueryObserver } from '@tanstack/react-query';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { openLocalApiWebSocket } from '@/shared/lib/localApiTransport';
import { subscribeWorkspaceSessionChanges } from './useWorkspaceSessionSync';
import { workspaceSessionKeys } from './workspaceSessionKeys';

vi.mock('@/shared/lib/localApiTransport', () => ({
  openLocalApiWebSocket: vi.fn(),
}));

class Socket {
  onmessage?: (event: { data: string }) => void;
  onclose?: () => void;
  close = vi.fn(() => this.onclose?.());

  notify() {
    this.onmessage?.({ data: '{"Ready":true}' });
  }
}

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((accept) => {
    resolve = accept;
  });
  return { promise, resolve };
}

describe('workspace Session list synchronization', () => {
  const sockets: Socket[] = [];
  const cleanups: (() => void)[] = [];

  function clientFixture() {
    vi.mocked(openLocalApiWebSocket).mockImplementation(async () => {
      const socket = new Socket();
      sockets.push(socket);
      return socket as unknown as WebSocket;
    });
    const client = new QueryClient({
      defaultOptions: { queries: { retry: false, gcTime: Infinity } },
    });
    cleanups.push(() => client.clear());
    function observe(
      workspaceId: string,
      hostId: string | null,
      queryFn: () => Promise<string[]>
    ) {
      const queryKey = workspaceSessionKeys.byWorkspace(workspaceId, hostId);
      const observer = new QueryObserver(client, { queryKey, queryFn });
      cleanups.push(observer.subscribe(() => {}));
      return () => client.getQueryData<string[]>(queryKey);
    }
    return { client, observe };
  }

  afterEach(() => {
    for (const cleanup of cleanups.splice(0).reverse()) cleanup();
    sockets.length = 0;
    vi.resetAllMocks();
  });

  it('shares the scoped socket and serializes wakeups during initial and later GETs', async () => {
    const { client, observe } = clientFixture();
    const initial = deferred<string[]>();
    const second = deferred<string[]>();
    const fetch = vi.fn(async () => ['latest']);
    fetch.mockImplementationOnce(() => initial.promise);
    fetch.mockImplementationOnce(() => second.promise);
    const sessions = observe('workspace', 'host-a', fetch);
    const otherScopeFetch = vi.fn(async () => ['unrelated']);
    observe('other', 'host-a', otherScopeFetch);
    observe('workspace', 'host-b', otherScopeFetch);

    const close = subscribeWorkspaceSessionChanges(
      client,
      'workspace',
      'host-a'
    );
    cleanups.push(close);
    const closeSecond = subscribeWorkspaceSessionChanges(
      client,
      'workspace',
      'host-a'
    );
    expect(openLocalApiWebSocket).toHaveBeenCalledExactlyOnceWith(
      '/api/workspaces/workspace/sessions/changes/ws',
      { hostScope: 'explicit', hostId: 'host-a' }
    );
    await vi.waitFor(() => expect(sockets[0]?.onmessage).toBeDefined());
    closeSecond();
    expect(sockets[0].close).not.toHaveBeenCalled();
    sockets[0].notify();
    sockets[0].notify();
    expect(fetch).toHaveBeenCalledTimes(1);
    initial.resolve([]);
    await vi.waitFor(() => expect(fetch).toHaveBeenCalledTimes(2));

    sockets[0].notify();
    sockets[0].notify();
    expect(fetch).toHaveBeenCalledTimes(2);
    second.resolve(['earlier']);
    await vi.waitFor(() => expect(sessions()).toEqual(['latest']));
    expect(fetch).toHaveBeenCalledTimes(3);
    expect(otherScopeFetch).toHaveBeenCalledTimes(2);
  });

  it('rereads committed state after reconnect and stops on last unsubscribe', async () => {
    const { client, observe } = clientFixture();
    let persisted = ['first'];
    const fetch = vi.fn(async () => persisted);
    const sessions = observe('workspace', null, fetch);
    const close = subscribeWorkspaceSessionChanges(client, 'workspace', null);
    cleanups.push(close);
    await vi.waitFor(() => expect(sockets[0]?.onmessage).toBeDefined());
    sockets[0].notify();
    await vi.waitFor(() => expect(sessions()).toEqual(['first']));
    await vi.waitFor(() => expect(fetch).toHaveBeenCalledTimes(2));

    sockets[0].close();
    persisted = ['later', 'first'];
    await vi.waitFor(() => expect(sockets[1]?.onmessage).toBeDefined(), {
      timeout: 2500,
    });
    sockets[1].notify();
    await vi.waitFor(() => expect(sessions()).toEqual(['later', 'first']));
    expect(fetch).toHaveBeenCalledTimes(3);
  });
});
