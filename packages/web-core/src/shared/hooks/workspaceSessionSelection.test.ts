import { describe, expect, it } from 'vitest';
import { resolveSessionSelection as select } from './workspaceSessionSelection';

describe('saved session inspection selection', () => {
  const sessions = [{ id: 'latest' }, { id: 'older' }];
  it('keeps a chosen log and new-session draft across refetches', () => {
    expect(
      select(sessions, { mode: 'existing', sessionId: 'older' }, null, false)
    ).toEqual({ mode: 'existing', sessionId: 'older' });
    expect(select(sessions, { mode: 'new' }, null, false)).toEqual({
      mode: 'new',
    });
    expect(
      select(
        sessions,
        { mode: 'existing', sessionId: 'older' },
        'latest',
        false
      )
    ).toEqual({
      mode: 'existing',
      sessionId: 'older',
    });
  });
  it('keeps an edited empty composer while allowing an untouched one to select the first Session', () => {
    const editing = select([], { mode: 'new' }, null, false);
    expect(select(sessions, editing, null, false)).toEqual({ mode: 'new' });
    expect(select(sessions, undefined, null, false)).toEqual({
      mode: 'existing',
      sessionId: 'latest',
    });
  });
  it('uses latest on a new workspace/host and honours explicit session links', () => {
    expect(select(sessions, { mode: 'new' }, null, true)).toEqual({
      mode: 'existing',
      sessionId: 'latest',
    });
    expect(select(sessions, undefined, 'older', true)).toEqual({
      mode: 'existing',
      sessionId: 'older',
    });
    expect(select([], undefined, null, true)).toBeUndefined();
  });
});
