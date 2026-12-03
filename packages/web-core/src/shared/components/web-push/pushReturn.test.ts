import { describe, expect, it } from 'vitest';
import { projectSearchSchema } from '@/project-routes/project-search';
import {
  safePushReturn,
  rememberPushReturn,
  takePushReturn,
} from '../../../../../local-web/src/app/auth/pushReturn';
const id = '11111111-1111-4111-8111-111111111111';
describe('notification login return', () => {
  it('retains only local workspace routes and exact identity search keys', () => {
    const path = `/projects/${id}/issues/${id}/workspaces/${id}?session_id=${id}&agent_run_id=${id}`;
    expect(safePushReturn(path + '&access=recovery#bad')).toBe(path);
    for (const bad of [
      '//evil.example/',
      '/\\evil.example/',
      'https://evil.example/',
      '/api/approvals/id/respond',
      '/?access=settings',
    ])
      expect(safePushReturn(bad)).toBeNull();
  });
  it('keeps the exact question batch through sign-in and rejects unscoped targets', () => {
    const path = `/workspaces/${id}?session_id=${id}&agent_run_id=${id}`;
    const target = encodeURIComponent(`async:${id}:batch-1`);
    const values = new Map<string, string>();
    const storage = {
      getItem: (key: string) => values.get(key) ?? null,
      setItem: (key: string, value: string) => values.set(key, value),
      removeItem: (key: string) => values.delete(key),
    };
    rememberPushReturn(storage, `${path}&push_target=${target}&access=ignore`);
    const restored = takePushReturn(storage);
    expect(restored).toBe(`${path}&push_target=${target}`);
    const search = Object.fromEntries(
      new URL(restored!, 'https://lvk.invalid').searchParams
    );
    expect(projectSearchSchema.parse(search).push_target).toBe(
      `async:${id}:batch-1`
    );
    expect(
      projectSearchSchema.parse({ push_target: 'not-a-question' }).push_target
    ).toBeUndefined();
    expect(safePushReturn(`${path}&push_target=${target}%0A`)).toBe(path);
    expect(safePushReturn(`/workspaces/${id}?push_target=${target}`)).toBe(
      `/workspaces/${id}`
    );
  });
  it('consumes the OAuth return once and expires stale navigation', () => {
    const values = new Map<string, string>();
    const storage = {
      getItem: (k: string) => values.get(k) ?? null,
      setItem: (k: string, v: string) => values.set(k, v),
      removeItem: (k: string) => values.delete(k),
    };
    rememberPushReturn(storage, `/workspaces/${id}?session_id=${id}`);
    expect(takePushReturn(storage)).toBe(`/workspaces/${id}?session_id=${id}`);
    expect(takePushReturn(storage)).toBeNull();
    values.set(
      'lvk:push-login-return',
      JSON.stringify({ path: `/workspaces/${id}`, at: 0 })
    );
    expect(takePushReturn(storage)).toBeNull();
  });
});
