import { type QueryClient, useQueryClient } from '@tanstack/react-query';
import { useEffect } from 'react';
import { openLocalApiWebSocket } from '@/shared/lib/localApiTransport';
import { workspaceSessionKeys } from './workspaceSessionKeys';

const subscriptions = new WeakMap<
  QueryClient,
  Map<string, { users: number; close: () => void }>
>();

export function subscribeWorkspaceSessionChanges(
  client: QueryClient,
  workspaceId: string,
  hostId: string | null
): () => void {
  const queryKey = workspaceSessionKeys.byWorkspace(workspaceId, hostId);
  const scope = JSON.stringify(queryKey);
  let active = subscriptions.get(client);
  if (!active) subscriptions.set(client, (active = new Map()));
  let subscription = active.get(scope);
  if (!subscription) {
    subscription = {
      users: 0,
      close: connectWorkspaceSessionChanges(
        client,
        queryKey,
        workspaceId,
        hostId
      ),
    };
    active.set(scope, subscription);
  }
  subscription.users++;
  const entry = subscription;
  return () => {
    if (--entry.users !== 0) return;
    entry.close();
    active.delete(scope);
  };
}

function connectWorkspaceSessionChanges(
  client: QueryClient,
  queryKey: ReturnType<typeof workspaceSessionKeys.byWorkspace>,
  workspaceId: string,
  hostId: string | null
): () => void {
  const filters = { queryKey, exact: true } as const;
  let closed = false;
  let socket: WebSocket | undefined;
  let retry: ReturnType<typeof setTimeout> | undefined;
  let retryDelay = 1000;
  let pending = false;
  let refreshing = false;

  async function refresh() {
    pending = true;
    if (refreshing) return;
    refreshing = true;
    try {
      while (pending && !closed) {
        // An earlier GET, including the initial load, may predate the commit.
        // Let it settle, then consume all wakeups covered by the next GET.
        await client
          .getQueryCache()
          .find(filters)
          ?.promise?.catch(() => {});
        if (closed) return;
        pending = false;
        await client.invalidateQueries(filters, { cancelRefetch: false });
      }
    } finally {
      refreshing = false;
    }
  }

  function reconnect() {
    if (closed) return;
    retry = setTimeout(connect, retryDelay);
    retryDelay = Math.min(retryDelay * 2, 8000);
  }

  async function connect() {
    try {
      const opened = await openLocalApiWebSocket(
        `/api/workspaces/${encodeURIComponent(workspaceId)}/sessions/changes/ws`,
        { hostScope: 'explicit', hostId }
      );
      if (closed) {
        opened.close();
        return;
      }
      socket = opened;
      socket.onclose = reconnect;
      socket.onmessage = (event) => {
        if (closed || event.data !== '{"Ready":true}') return;
        retryDelay = 1000;
        void refresh();
      };
    } catch {
      reconnect();
    }
  }
  void connect();

  return () => {
    closed = true;
    clearTimeout(retry);
    socket?.close();
  };
}

export function useWorkspaceSessionSync(
  workspaceId: string | undefined,
  hostId: string | null
) {
  const client = useQueryClient();
  useEffect(() => {
    if (workspaceId)
      return subscribeWorkspaceSessionChanges(client, workspaceId, hostId);
  }, [client, workspaceId, hostId]);
}
