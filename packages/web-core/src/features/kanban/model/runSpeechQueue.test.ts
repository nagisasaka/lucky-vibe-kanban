import { describe, expect, it, vi } from 'vitest';
import {
  RunSpeechQueue,
  type PendingQuestion,
  type RunObservation,
} from './runSpeechQueue';

const event = (
  run_id: string,
  type: string,
  data: Record<string, unknown> = {}
): RunObservation => ({
  run_id,
  attempt: 1,
  session_number: 1,
  other_active_sessions: 0,
  provider: 'codex',
  issue: run_id === 'a' ? 'LOCAL-1' : 'LOCAL-2',
  payload: { type, data },
});
const lifecycle = (run: string, status: string) =>
  event(run, 'lifecycle_changed', { status });
const message = (run: string, content: string) =>
  event(run, 'message', {
    final_output: false,
    message: { role: 'assistant', content },
  });

function createQueue(speaker: ConstructorParameters<typeof RunSpeechQueue>[0]) {
  const queue = new RunSpeechQueue(speaker);
  return {
    enable: () => queue.enable(),
    disable: () => queue.disable(),
    accept(
      events: RunObservation[] = [],
      pending: PendingQuestion[] = [],
      baseline = false,
      active = ['a', 'b', 'c', 'd', 'next-run'],
      requestedAt = performance.now()
    ) {
      queue.accept({ events, pending, active }, baseline, requestedAt);
    },
  };
}

describe('RunSpeechQueue', () => {
  it('serializes two runs, prioritizes urgent events and discards stale work', () => {
    const spoken: string[] = [];
    let done = () => {};
    const queue = createQueue({
      speak: (text, next, prefix = '') => {
        spoken.push(prefix + text);
        done = next;
      },
      cancel: vi.fn(),
    });
    queue.enable();
    queue.accept([message('a', 'first')], []);
    queue.accept(
      [
        lifecycle('a', 'starting'),
        message('a', 'old'),
        message('a', 'new'),
        lifecycle('b', 'starting'),
        event('b', 'input_requested', { input_id: 'q' }),
      ],
      [{ run_id: 'b', issue: 'LOCAL-2', reference: 'q' }]
    );
    expect(spoken).toEqual(['LOCAL-1：first']);
    done();
    queue.accept([], [{ run_id: 'b', issue: 'LOCAL-2', reference: 'q' }]);
    expect(spoken[1]).toContain('LOCAL-2 は回答');
    queue.accept([lifecycle('a', 'succeeded')], []);
    done();
    expect(spoken[2]).toContain('LOCAL-1 の作業を終了');
    done();
    queue.accept();
    expect(spoken[3]).toContain('LOCAL-2 セッション1の作業を Codex が開始');
    done();
    expect(spoken).toHaveLength(4);
  });
  it('replaces queued commentary and drops a question answered before playback', () => {
    const spoken: string[] = [];
    let done = () => {};
    const queue = createQueue({
      speak: (text, next, prefix = '') => {
        spoken.push(prefix + text);
        done = next;
      },
      cancel: vi.fn(),
    });
    queue.enable();
    queue.accept([message('a', 'busy')], []);
    queue.accept(
      [
        message('b', 'old'),
        message('b', 'new'),
        event('b', 'input_requested', { input_id: 'q' }),
      ],
      [{ run_id: 'b', issue: 'LOCAL-2', reference: 'q' }]
    );
    done();
    expect(spoken).toEqual(['LOCAL-1：busy']);
    queue.accept(); // The next observation shows the answer was received.
    expect(spoken).toEqual(['LOCAL-1：busy', 'LOCAL-2：new']);
  });
  it('stops immediately and ignores stale callbacks after off and on', () => {
    const cancel = vi.fn();
    const spoken: string[] = [];
    let done = () => {};
    const queue = createQueue({
      speak: (text, next, prefix = '') => {
        spoken.push(prefix + text);
        done = next;
      },
      cancel,
    });
    queue.enable();
    queue.accept([message('a', 'busy'), message('b', 'queued')], []);
    const stale = done;
    queue.disable();
    expect(cancel).toHaveBeenCalledOnce();
    queue.enable();
    queue.accept([message('a', 'fresh')], []);
    stale();
    expect(spoken).toEqual(['LOCAL-1：busy', 'LOCAL-1：fresh']);
  });
  it('does not replay pending questions at subscription or read an already answered request', () => {
    const speak = vi.fn();
    const queue = createQueue({ speak, cancel: vi.fn() });
    const question = { run_id: 'a', issue: 'LOCAL-1', reference: 'q' };
    queue.enable();
    queue.accept([], [question], true);
    queue.accept(
      [event('a', 'input_requested', { input_id: 'q' })],
      [question]
    );
    queue.accept([], []);
    queue.accept([event('a', 'input_requested', { input_id: 'q' })], []);
    expect(speak).not.toHaveBeenCalled();
  });
  it('announces one transition while any question for the run remains unanswered', () => {
    const spoken: string[] = [];
    let done = () => {};
    const queue = createQueue({
      speak: (text, next, prefix = '') => {
        spoken.push(prefix + text);
        done = next;
      },
      cancel: vi.fn(),
    });
    const one = { run_id: 'a', issue: 'LOCAL-1', reference: 'one' };
    const two = { run_id: 'a', issue: 'LOCAL-1', reference: 'two' };
    queue.enable();
    queue.accept([], [], true);
    queue.accept(
      [event('a', 'async_questions', { references: ['one', 'two'] })],
      [one, two]
    );
    expect(spoken).toEqual(['LOCAL-1 は回答を待っています']);
    queue.accept([], [two]);
    done();
    expect(spoken).toHaveLength(1);
    queue.accept([], []);
    queue.accept([event('a', 'input_requested', { input_id: 'two' })], [two]);
    expect(spoken).toHaveLength(2);
  });
  it('keeps terminal speech moving and checks queued progress against a poll started after completion', () => {
    const speak = vi.fn();
    const queue = createQueue({ speak, cancel: vi.fn() });
    queue.enable();
    queue.accept([message('a', 'busy')]);
    const requestStartedWhileSpeaking = performance.now() - 1;
    queue.accept([message('b', 'obsolete'), lifecycle('c', 'succeeded')]);
    const finish: () => void = speak.mock.calls[0][1];
    finish();
    expect(speak.mock.calls.map(([text]) => text)).toEqual([
      'busy',
      'LOCAL-2 の作業を終了しました',
    ]);
    speak.mock.calls[1][1]();
    queue.accept([], [], false, ['b'], requestStartedWhileSpeaking);
    expect(speak).toHaveBeenCalledTimes(2);
    queue.accept([], [], false, []);
    queue.accept([], [], false, ['b']); // No replay if the run becomes active again.
    expect(speak).toHaveBeenCalledTimes(2);
  });
  it('keeps arrival order between questions and terminal events', () => {
    const spoken: string[] = [];
    let done = () => {};
    const queue = createQueue({
      speak: (text, next, prefix = '') => {
        spoken.push(prefix + text);
        done = next;
      },
      cancel: vi.fn(),
    });
    queue.enable();
    queue.accept([message('a', 'busy')], []);
    queue.accept(
      [
        event('b', 'input_requested', { input_id: 'q' }),
        lifecycle('a', 'failed'),
      ],
      [{ run_id: 'b', issue: 'LOCAL-2', reference: 'q' }]
    );
    done();
    expect(spoken).toHaveLength(1);
    queue.accept([], [{ run_id: 'b', issue: 'LOCAL-2', reference: 'q' }]);
    expect(spoken[1]).toBe('LOCAL-2 は回答を待っています');
    done();
    expect(spoken[2]).toBe('LOCAL-1 の作業が失敗しました');
  });
  it('recognizes a new unanswered question after the previous one is answered in the same batch', () => {
    const spoken: string[] = [];
    let done = () => {};
    const queue = createQueue({
      speak: (text, next, prefix = '') => {
        spoken.push(prefix + text);
        done = next;
      },
      cancel: vi.fn(),
    });
    queue.enable();
    queue.accept(
      [],
      [{ run_id: 'a', issue: 'LOCAL-1', reference: 'old' }],
      true
    );
    queue.accept(
      [
        event('a', 'input_resolved', { input_id: 'old' }),
        event('a', 'input_requested', { input_id: 'new' }),
      ],
      [{ run_id: 'a', issue: 'LOCAL-1', reference: 'new' }]
    );
    expect(spoken).toEqual(['LOCAL-1 は回答を待っています']);
    done();
  });
  it('drops starts from inactive runs even if the terminal event has not reached this page', () => {
    const speak = vi.fn();
    const queue = createQueue({ speak, cancel: vi.fn() });
    queue.enable();
    queue.accept([lifecycle('b', 'starting')], [], false, []);
    expect(speak).not.toHaveBeenCalled();
    queue.accept([lifecycle('b', 'succeeded')]);
    expect(speak.mock.calls.map(([text]) => text)).toEqual([
      'LOCAL-2 の作業を終了しました',
    ]);
  });

  it('does not replay an older wait when a reconnect baseline contains a different question', () => {
    const speak = vi.fn();
    const queue = createQueue({ speak, cancel: vi.fn() });
    const old = { run_id: 'b', issue: 'LOCAL-2', reference: 'old' };
    const current = { ...old, reference: 'new' };
    queue.enable();
    queue.accept([message('a', 'busy')]);
    queue.accept(
      [event('b', 'input_requested', { input_id: old.reference })],
      [old]
    );
    speak.mock.calls[0][1]();
    queue.accept([], [current], true);
    queue.accept(
      [event('b', 'input_requested', { input_id: current.reference })],
      [current]
    );
    expect(speak).toHaveBeenCalledTimes(1);
    queue.accept([], []);
    queue.accept(
      [event('b', 'input_requested', { input_id: old.reference })],
      [old]
    );
    expect(speak.mock.calls.map(([text]) => text)).toEqual([
      'busy',
      'LOCAL-2 は回答を待っています',
    ]);
  });

  it('releases a synchronous failure and ignores its delayed completion callback', () => {
    const callbacks: Array<() => void> = [];
    const speak = vi.fn((text: string, done: () => void) => {
      callbacks.push(done);
      if (text === 'invalid') throw new Error('Speech submission failed');
    });
    const queue = createQueue({ speak, cancel: vi.fn() });
    queue.enable();
    queue.accept([message('a', 'invalid'), message('b', 'valid')]);
    queue.accept([lifecycle('c', 'succeeded')]);
    expect(speak.mock.calls.map(([text]) => text)).toEqual([
      'invalid',
      'valid',
    ]);
    callbacks[0]();
    expect(speak).toHaveBeenCalledTimes(2);
    callbacks[1]();
    expect(speak).toHaveBeenCalledTimes(3);
  });
  it.each([
    ['succeeded', 'LOCAL-1 の作業を終了しました'],
    ['cancelled', 'LOCAL-1 の作業が停止しました'],
    ['failed', 'LOCAL-1 の作業が失敗しました'],
    ['crashed', 'LOCAL-1 の作業が失敗しました'],
    ['audit_failed', 'LOCAL-1 の作業が失敗しました'],
  ])('announces %s distinctly', (status, expected) => {
    const speak = vi.fn();
    const queue = createQueue({ speak, cancel: vi.fn() });
    queue.enable();
    queue.accept([lifecycle('a', status)], []);
    expect(speak).toHaveBeenCalledWith(
      expected,
      expect.any(Function),
      undefined
    );
  });
  it('does not start overlapping speech when a completion callback fires twice', () => {
    const spoken: string[] = [];
    const callbacks: Array<() => void> = [];
    const queue = createQueue({
      speak: (text, done, prefix = '') => {
        spoken.push(prefix + text);
        callbacks.push(done);
      },
      cancel: vi.fn(),
    });
    queue.enable();
    queue.accept([message('a', 'one')], []);
    queue.accept([message('b', 'two'), lifecycle('a', 'starting')], []);
    callbacks[0]();
    queue.accept();
    callbacks[0]();
    queue.accept();
    expect(spoken).toHaveLength(2);
    callbacks[1]();
    queue.accept();
    expect(spoken).toHaveLength(3);
  });
  it('speaks a Claude candidate only after its own explicit confirmation', () => {
    const spoken: string[] = [];
    let done = () => {};
    const queue = createQueue({
      speak: (text, next, prefix = '') => {
        spoken.push(prefix + text);
        done = next;
      },
      cancel: vi.fn(),
    });
    const candidate = (id: string, content: string) =>
      event('a', 'commentary_candidate', {
        message: { message_id: id, content },
      });
    const confirm = (id: string) =>
      event('a', 'commentary_confirmed', { message_id: id });
    queue.enable();
    queue.accept([candidate('one', 'Checking')], []);
    queue.accept([confirm('other')], []);
    expect(spoken).toEqual([]);
    queue.accept([confirm('one')], []);
    expect(spoken).toEqual(['LOCAL-1：Checking']);
    done();
    queue.accept(
      [
        candidate('final', 'Final answer'),
        lifecycle('a', 'succeeded'),
        confirm('final'),
      ],
      []
    );
    expect(spoken).toEqual([
      'LOCAL-1：Checking',
      'LOCAL-1 の作業を終了しました',
    ]);
  });
  it('forgets unconfirmed Claude candidates on reconnect or off', () => {
    const speak = vi.fn();
    const queue = createQueue({ speak, cancel: vi.fn() });
    const candidate = event('a', 'commentary_candidate', {
      message: { message_id: 'one', content: 'old' },
    });
    const confirm = event('a', 'commentary_confirmed', { message_id: 'one' });
    queue.enable();
    queue.accept([candidate], []);
    queue.accept([], [], true);
    queue.accept([confirm], []);
    queue.accept([candidate], []);
    queue.disable();
    queue.enable();
    queue.accept([confirm], []);
    expect(speak).not.toHaveBeenCalled();
  });
  it('retains only the newest unconfirmed text per run', () => {
    const spoken: string[] = [];
    const queue = createQueue({
      speak: (text, _done, prefix = '') => {
        spoken.push(prefix + text);
      },
      cancel: vi.fn(),
    });
    const candidate = (id: string, content: string) =>
      event('a', 'commentary_candidate', {
        message: { message_id: id, content },
      });
    const confirm = (id: string) =>
      event('a', 'commentary_confirmed', { message_id: id });
    queue.enable();
    queue.accept(
      [
        candidate('old', 'old'),
        candidate('new', 'new'),
        confirm('old'),
        confirm('new'),
      ],
      []
    );
    expect(spoken).toEqual(['LOCAL-1：new']);
  });
  it('does not start an older report while a newer Claude text awaits classification', () => {
    const speak = vi.fn();
    const queue = createQueue({ speak, cancel: vi.fn() });
    queue.enable();
    queue.accept([message('b', 'busy')]);
    queue.accept([message('a', 'old')]);
    queue.accept([
      event('a', 'commentary_candidate', {
        message: { message_id: 'new', content: 'new' },
      }),
    ]);
    speak.mock.calls[0][1]();
    queue.accept();
    expect(speak).toHaveBeenCalledTimes(1);
    queue.accept([event('a', 'commentary_confirmed', { message_id: 'new' })]);
    expect(speak.mock.calls.map(([text]) => text)).toEqual(['busy', 'new']);
  });
  it('announces a retried Run and ignores late events from its previous attempt', () => {
    const spoken: string[] = [];
    let done = () => {};
    const queue = createQueue({
      speak: (text, next, prefix = '') => {
        spoken.push(prefix + text);
        done = next;
      },
      cancel: vi.fn(),
    });
    queue.enable();
    queue.accept([lifecycle('a', 'failed')], []);
    queue.accept(
      [
        { ...lifecycle('a', 'starting'), attempt: 2 },
        { ...message('a', 'stale'), attempt: 1 },
      ],
      []
    );
    done();
    queue.accept();
    expect(spoken[1]).toBe('LOCAL-1 セッション1の作業を Codex が開始しました');
    queue.accept([{ ...lifecycle('a', 'succeeded'), attempt: 2 }], []);
    done();
    expect(spoken[2]).toBe('LOCAL-1 の作業を終了しました');
    expect(spoken).toHaveLength(3);
  });
});

describe('speech content selection', () => {
  function setup() {
    let all = true;
    const spoken: string[] = [];
    let done = () => {};
    const cancel = vi.fn();
    const queue = createQueue({
      shouldSpeak: (kind) => all || kind === 'terminal' || kind === 'waiting',
      speak: (text, next, prefix = '') => {
        spoken.push(prefix + text);
        done = next;
      },
      cancel,
    });
    queue.enable();
    return {
      queue,
      spoken,
      cancel,
      finish: () => done(),
      mode: (value: boolean) => {
        all = value;
      },
    };
  }

  it('all retains starts and progress; results excludes them without replaying old events', () => {
    const s = setup();
    s.queue.accept([lifecycle('a', 'starting'), message('a', 'progress')], []);
    expect(s.spoken[0]).toContain('が開始');
    s.finish();
    s.queue.accept();
    expect(s.spoken[1]).toContain('progress');
    s.finish();
    s.mode(false);
    s.queue.accept([lifecycle('b', 'starting'), message('b', 'excluded')], []);
    expect(s.spoken).toHaveLength(2);
    s.mode(true);
    s.queue.accept([lifecycle('b', 'starting')], []);
    expect(s.spoken).toHaveLength(2); // Start remains deduplicated; progress was discarded.
    s.queue.accept([message('b', 'new progress')], []);
    expect(s.spoken[2]).toContain('new progress');
  });

  it.each(['succeeded', 'failed', 'cancelled', 'crashed', 'audit_failed'])(
    'results retains terminal %s and waiting, including deduplication',
    (status) => {
      const s = setup();
      s.mode(false);
      const questions = [{ run_id: 'a', issue: 'LOCAL-1', reference: 'q' }];
      s.queue.accept(
        [
          lifecycle('a', 'starting'),
          message('a', 'excluded'),
          event('a', 'input_requested', { input_id: 'q' }),
        ],
        questions
      );
      expect(s.spoken).toEqual(['LOCAL-1 は回答を待っています']);
      s.queue.accept(
        [
          event('a', 'input_requested', { input_id: 'q' }),
          lifecycle('b', status),
        ],
        questions
      );
      s.finish();
      expect(s.spoken[1]).toBe(
        `LOCAL-2 の作業${status === 'succeeded' ? 'を終了' : status === 'cancelled' ? 'が停止' : 'が失敗'}しました`
      );
      s.finish();
      s.queue.accept([lifecycle('b', status)], questions);
      expect(s.spoken).toHaveLength(2);
    }
  );

  it('switching drops queued starts/reports without interrupting current speech or losing urgent work', () => {
    const s = setup();
    s.queue.accept([message('a', 'in progress')], []);
    const questions = [{ run_id: 'c', issue: 'LOCAL-2', reference: 'q' }];
    s.queue.accept(
      [
        lifecycle('b', 'starting'),
        message('b', 'queued'),
        event('c', 'approval_requested', { approval_id: 'q' }),
        lifecycle('d', 'succeeded'),
      ],
      questions
    );
    s.mode(false);
    expect(s.cancel).not.toHaveBeenCalled();
    expect(s.spoken).toEqual(['LOCAL-1：in progress']);
    s.finish();
    s.queue.accept([], questions);
    expect(s.spoken[1]).toContain('回答を待っています');
    s.finish();
    expect(s.spoken[2]).toContain('作業を終了');
    s.finish();
    s.mode(true);
    s.queue.accept([], questions);
    expect(s.spoken).toHaveLength(3);
  });

  it('checks the current mode while waiting for a fresh observation without replaying an excluded start', () => {
    const s = setup();
    s.queue.accept([message('b', 'busy')]);
    s.queue.accept([lifecycle('a', 'starting')]);
    s.finish();
    s.mode(false);
    s.queue.accept();
    s.mode(true);
    s.queue.accept([lifecycle('a', 'starting')]);
    expect(s.spoken).toEqual(['LOCAL-2：busy']);
    s.queue.accept([lifecycle('a', 'succeeded')]);
    expect(s.spoken[1]).toBe('LOCAL-1 の作業を終了しました');
  });
});

describe('session speech labels', () => {
  it.each(['codex', 'claude_code'])(
    'identifies fixed session numbers with %s, keeps dedup and next Run',
    (provider) => {
      const spoken: string[] = [];
      let finish = () => {};
      const queue = createQueue({
        speak(text, done, prefix = '') {
          spoken.push(prefix + text);
          finish = done;
        },
        cancel: vi.fn(),
      });
      const send = (
        observation: RunObservation,
        number: number,
        others: number
      ) => {
        queue.accept(
          [
            {
              ...observation,
              issue: 'LOCAL-480',
              session_number: number,
              other_active_sessions: others,
              provider,
            },
          ],
          []
        );
        finish();
      };
      queue.enable();
      queue.accept([], [], true);
      send(lifecycle('a', 'starting'), 1, 0);
      send(message('a', '単独'), 1, 0);
      send(lifecycle('b', 'starting'), 2, 1);
      send(message('a', '並行'), 1, 1);
      send(lifecycle('a', 'succeeded'), 1, 1);
      send(lifecycle('a', 'succeeded'), 1, 1);
      queue.accept([], [], true); // reconnect does not reset dedup
      send(lifecycle('a', 'succeeded'), 1, 1);
      send(lifecycle('c', 'starting'), 3, 1);
      send(lifecycle('b', 'succeeded'), 2, 1);
      send(message('c', '残り一つ'), 3, 0);
      send(lifecycle('c', 'succeeded'), 3, 0);
      send(lifecycle('next-run', 'starting'), 1, 0);
      const agent = provider === 'codex' ? 'Codex' : 'Claude Code';
      expect(spoken).toEqual([
        `LOCAL-480 セッション1の作業を ${agent} が開始しました`,
        'LOCAL-480：単独',
        `LOCAL-480 セッション2の作業を ${agent} が開始しました`,
        'LOCAL-480 セッション1：並行',
        'LOCAL-480 セッション1の作業を終了しました',
        `LOCAL-480 セッション3の作業を ${agent} が開始しました`,
        'LOCAL-480 セッション2の作業を終了しました',
        'LOCAL-480：残り一つ',
        'LOCAL-480 の作業を終了しました',
        `LOCAL-480 セッション1の作業を ${agent} が開始しました`,
      ]);
    }
  );
});
