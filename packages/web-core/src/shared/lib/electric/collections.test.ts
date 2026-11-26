import { afterEach, expect, it, vi } from 'vitest';
import type { MutationDefinition, ShapeDefinition } from 'shared/remote-types';
import {
  buildSourceKey,
  createShapeCollection,
  refreshShapeFallback,
} from './collections';
import { snapshotActivity } from './snapshotActivity';

const request = vi.hoisted(() => vi.fn());
vi.mock('@/shared/lib/remoteApi', () => ({ makeRequest: request }));

type Row = { id: string; title: string };
const collections: ReturnType<typeof createShapeCollection>[] = [];
afterEach(async () => {
  await Promise.all(
    collections.splice(0).map((collection) => collection.cleanup())
  );
  request.mockReset();
});

it('keeps optimistic edits until a snapshot started after the mutation confirms them', async () => {
  const shape = {
    table: 'issues',
    params: [],
    fallbackUrl: '/v1/fallback/issues',
  } as ShapeDefinition<Row>;
  const mutation = { name: 'issues', url: '/v1/issues' } as MutationDefinition<
    Row,
    Row,
    Partial<Row>
  >;
  const response = (title: string) =>
    Response.json({ issues: [{ id: 'issue', title }] });
  let resolveStale!: (response: Response) => void;
  let resolveFresh!: (response: Response) => void;
  let gets = 0;
  request.mockImplementation((_path: string, options: RequestInit) => {
    if (options.method === 'PATCH') return Promise.resolve(Response.json({}));
    gets += 1;
    if (gets === 1) return Promise.resolve(response('Before'));
    return new Promise<Response>((resolve) => {
      if (gets === 2) resolveStale = resolve;
      else resolveFresh = resolve;
    });
  });
  const collection = createShapeCollection(shape, {}, undefined, mutation);
  collections.push(collection);
  collection.subscribeChanges(() => {});
  await collection.preload();
  refreshShapeFallback(shape, {});
  await vi.waitFor(() => expect(gets).toBe(2));
  const transaction = collection.update('issue', (row) => {
    row.title = 'After';
  });
  await vi.waitFor(() =>
    expect(request).toHaveBeenCalledWith(
      '/v1/issues/issue',
      expect.objectContaining({ method: 'PATCH' })
    )
  );
  resolveStale(response('Before'));
  await vi.waitFor(() => expect(gets).toBe(3));
  expect(collection.get('issue')?.title).toBe('After');
  resolveFresh(response('After'));
  await transaction.isPersisted.promise;
  expect(collection.get('issue')?.title).toBe('After');
});

it('reports actual request freshness and failures independently of row changes', async () => {
  const shape = {
    table: 'issues',
    params: [],
    fallbackUrl: '/v1/fallback/issues',
  } as ShapeDefinition<Row>;
  const params = { project_id: 'motion-freshness' };
  const activity = snapshotActivity(buildSourceKey(shape.table, params));
  let resolve!: (response: Response) => void;
  request.mockImplementation(
    () =>
      new Promise<Response>((done) => {
        resolve = done;
      })
  );
  const collection = createShapeCollection(shape, params);
  collections.push(collection);
  collection.subscribeChanges(() => {});
  const loaded = collection.preload();
  await vi.waitFor(() => expect(activity.pending).toBe(true));
  expect(activity.state.sequence).toBe(0);
  resolve(Response.json({ issues: [{ id: 'a', title: 'unchanged' }] }));
  await loaded;
  expect(activity.pending).toBe(false);
  expect(activity.state).toMatchObject({ sequence: 1, healthy: true });
  const startedAt = activity.state.startedAt;
  refreshShapeFallback(shape, params);
  await vi.waitFor(() => expect(activity.pending).toBe(true));
  expect(activity.state.sequence).toBe(1);
  resolve(Response.json({ message: 'offline' }, { status: 503 }));
  await vi.waitFor(() =>
    expect(activity.state).toMatchObject({ sequence: 2, healthy: false })
  );
  expect(activity.state.startedAt).toBeGreaterThanOrEqual(startedAt);
  refreshShapeFallback(shape, params);
  await vi.waitFor(() => expect(activity.pending).toBe(true));
  resolve(Response.json({ issues: [{ id: 'a', title: 'unchanged' }] }));
  await vi.waitFor(() =>
    expect(activity.state).toMatchObject({ sequence: 3, healthy: true })
  );
  expect(collection.get('a')?.title).toBe('unchanged');
});

it('stops polling with no subscribers during GC grace and fetches on resubscription', async () => {
  vi.useFakeTimers();
  try {
    const shape = {
      table: 'issues',
      params: [],
      fallbackUrl: '/v1/fallback/issues',
    } as ShapeDefinition<Row>;
    const params = { project_id: 'subscriber-lifecycle' };
    let title = 'Before';
    request.mockImplementation(() =>
      Promise.resolve(Response.json({ issues: [{ id: 'issue', title }] }))
    );
    const collection = createShapeCollection(shape, params);
    collections.push(collection);
    const first = collection.subscribeChanges(() => {});
    await collection.preload();
    const second = collection.subscribeChanges(() => {});
    first.unsubscribe();
    await vi.advanceTimersByTimeAsync(30_000);
    expect(request).toHaveBeenCalledTimes(2);
    second.unsubscribe();
    await vi.advanceTimersByTimeAsync(60_000);
    expect(request).toHaveBeenCalledTimes(2);
    title = 'After';
    const resumed = collection.subscribeChanges(() => {});
    await vi.advanceTimersByTimeAsync(0);
    expect(request).toHaveBeenCalledTimes(3);
    expect(collection.get('issue')?.title).toBe('After');
    resumed.unsubscribe();
    await vi.advanceTimersByTimeAsync(300_000);
    expect(request).toHaveBeenCalledTimes(3);
    title = 'After GC';
    const afterGC = collection.subscribeChanges(() => {});
    await vi.advanceTimersByTimeAsync(0);
    expect(request).toHaveBeenCalledTimes(4);
    expect(collection.get('issue')?.title).toBe('After GC');
    afterGC.unsubscribe();
    await collection.cleanup();
    await vi.advanceTimersByTimeAsync(30_000);
    expect(request).toHaveBeenCalledTimes(4);
  } finally {
    vi.useRealTimers();
  }
});

it('binds compatibility description updates to the observed issue revision', async () => {
  type IssueRow = { id: string; description: string; updated_at: string };
  const shape = {
    table: 'issues',
    params: [],
    fallbackUrl: '/v1/fallback/issues',
  } as ShapeDefinition<IssueRow>;
  const mutation = { name: 'Issue', url: '/v1/issues' } as MutationDefinition<
    IssueRow,
    IssueRow,
    Partial<IssueRow>
  >;
  const row = {
    id: 'compat-description',
    description: 'before',
    updated_at: 'observed-revision',
  };
  request.mockImplementation((_path: string, options: RequestInit) =>
    options.method === 'PATCH'
      ? Promise.resolve(Response.json({}))
      : Promise.resolve(Response.json({ issues: [row] }))
  );
  const collection = createShapeCollection(
    shape,
    { project_id: 'description-revision-test' },
    undefined,
    mutation
  );
  collections.push(collection);
  await collection.preload();
  const transaction = collection.update(row.id, (item) => {
    item.description = 'after';
  });
  await transaction.isPersisted.promise;
  expect(request).toHaveBeenCalledWith(
    '/v1/issues/compat-description',
    expect.objectContaining({
      method: 'PATCH',
      body: JSON.stringify({
        description: 'after',
        expected_updated_at: 'observed-revision',
      }),
    })
  );
});

it('refreshes mounted issue scopes after lifecycle and mutation, without refetching dormant archives', async () => {
  const shape = {
    table: 'issues',
    params: ['project_id'],
    fallbackUrl: '/v1/fallback/issues',
  } as ShapeDefinition<Row>;
  const mutation = { name: 'issues', url: '/v1/issues' } as MutationDefinition<
    Row,
    Row,
    Partial<Row>
  >;
  request.mockImplementation(() =>
    Promise.resolve(Response.json({ issues: [{ id: 'a', title: 'before' }] }))
  );
  const active = createShapeCollection(
    shape,
    { project_id: 'scopes' },
    undefined,
    mutation
  );
  const archive = createShapeCollection(shape, {
    project_id: 'scopes',
    scope: 'all',
  });
  const other = createShapeCollection(shape, { project_id: 'different' });
  collections.push(active, archive, other);
  const activeSubscription = active.subscribeChanges(() => {});
  const archiveSubscription = archive.subscribeChanges(() => {});
  const otherSubscription = other.subscribeChanges(() => {});
  await Promise.all([active.preload(), archive.preload(), other.preload()]);
  request.mockClear();
  await refreshShapeFallback(shape, { project_id: 'scopes' });
  expect(request.mock.calls.map(([url]) => url).sort()).toEqual([
    '/v1/fallback/issues?project_id=scopes',
    '/v1/fallback/issues?project_id=scopes&scope=all',
  ]);
  archiveSubscription.unsubscribe();
  request.mockClear();
  const transaction = active.update('a', (row) => {
    row.title = 'after';
  });
  await transaction.isPersisted.promise;
  expect(request.mock.calls.map(([url]) => url)).toEqual([
    '/v1/issues/a',
    '/v1/fallback/issues?project_id=scopes',
  ]);
  activeSubscription.unsubscribe();
  otherSubscription.unsubscribe();
});
