import type { RunObservationPage } from './runObservationPolling';

export type RunObservation = {
  run_id: string;
  attempt: number;
  issue: string;
  session_number: number;
  other_active_sessions: number;
  provider: string;
  payload: { type: string; data: Record<string, unknown> };
};

export type PendingQuestion = {
  run_id: string;
  issue: string;
  reference: string;
};

type Entry = {
  run: string;
  kind: 'start' | 'terminal' | 'waiting' | 'commentary';
  text: string;
  prefix?: string;
};

type Speaker = {
  shouldSpeak?: (kind: Entry['kind']) => boolean;
  speak: (text: string, done: () => void, prefix?: string) => void;
  cancel: () => void;
};

/** Owns only pending utterances; speech already in progress is never preempted. */
export class RunSpeechQueue {
  private pending: Entry[] = [];
  private speaking = false;
  private enabled = false;
  private generation = 0;
  private started = new Set<string>();
  private ended = new Set<string>();
  private attempts = new Map<string, number>();
  private questions = new Map<string, Set<string>>();
  private candidates = new Map<string, { id: string; content: string }>();
  private readyAt = -Infinity;

  constructor(private readonly speaker: Speaker) {}

  enable() {
    this.enabled = true;
  }
  disable() {
    if (!this.enabled) return false;
    this.enabled = false;
    this.generation++;
    this.pending = [];
    this.started.clear();
    this.ended.clear();
    this.attempts.clear();
    this.questions.clear();
    this.candidates.clear();
    this.readyAt = -Infinity;
    this.speaking = false;
    this.speaker.cancel();
    return true;
  }

  accept(
    {
      events,
      pending,
      active,
    }: Pick<RunObservationPage, 'events' | 'pending' | 'active'>,
    baseline: boolean,
    requestedAt?: number
  ) {
    if (!this.enabled) return;
    const current = new Map<string, Set<string>>();
    for (const question of pending) {
      if (!current.has(question.run_id))
        current.set(question.run_id, new Set());
      current.get(question.run_id)!.add(question.reference);
    }
    if (baseline) {
      this.candidates.clear();
      // A reconnect may have skipped answers or a retry's lifecycle events.
      // Retain an older wait only when one of its original questions is still open.
      this.pending = this.pending.filter(
        (entry) =>
          entry.kind !== 'waiting' ||
          [...(this.questions.get(entry.run) ?? [])].some((ref) =>
            current.get(entry.run)?.has(ref)
          )
      );
      this.questions = new Map(
        [...current].map(([run, refs]) => [run, new Set(refs)])
      );
    }
    for (const observation of events) {
      const {
        run_id: run,
        attempt,
        issue,
        payload,
        session_number,
        provider,
      } = observation;
      const session = `${issue} セッション${session_number}`;
      const source = observation.other_active_sessions > 0 ? session : issue;
      const previousAttempt = this.attempts.get(run);
      if (previousAttempt !== undefined && attempt < previousAttempt) continue;
      if (previousAttempt !== undefined && attempt > previousAttempt) {
        this.started.delete(run);
        this.ended.delete(run);
        this.questions.delete(run);
        this.candidates.delete(run);
        this.pending = this.pending.filter(
          (entry) => entry.run !== run || entry.kind === 'terminal'
        );
      }
      this.attempts.set(run, attempt);
      const d = payload.data;
      if (payload.type === 'lifecycle_changed') {
        const status = d.status;
        if (
          status === 'starting' &&
          !this.started.has(run) &&
          !this.ended.has(run)
        ) {
          this.started.add(run);
          this.pending.push({
            run,
            kind: 'start',
            text: `${session}の作業を ${provider === 'claude_code' ? 'Claude Code' : 'Codex'} が開始しました`,
          });
        } else if (
          typeof status === 'string' &&
          [
            'succeeded',
            'failed',
            'cancelled',
            'crashed',
            'audit_failed',
          ].includes(status) &&
          !this.ended.has(run)
        ) {
          this.ended.add(run);
          this.candidates.delete(run);
          this.pending = this.pending.filter((e) => e.run !== run);
          const text =
            status === 'succeeded'
              ? '作業を終了しました'
              : status === 'cancelled'
                ? '作業が停止しました'
                : '作業が失敗しました';
          this.pending.push({
            run,
            kind: 'terminal',
            text: `${source}${observation.other_active_sessions > 0 ? '' : ' '}の${text}`,
          });
        }
      } else if (
        payload.type === 'input_resolved' ||
        payload.type === 'approval_resolved'
      ) {
        const reference = String(d.input_id ?? d.approval_id ?? '');
        const known = this.questions.get(run);
        known?.delete(reference);
        if (known?.size === 0) {
          this.questions.delete(run);
          this.pending = this.pending.filter(
            (entry) => entry.run !== run || entry.kind !== 'waiting'
          );
        }
      } else if (
        ['input_requested', 'approval_requested', 'async_questions'].includes(
          payload.type
        ) &&
        !baseline &&
        !this.ended.has(run)
      ) {
        const references =
          payload.type === 'async_questions' && Array.isArray(d.references)
            ? d.references.filter(
                (ref): ref is string => typeof ref === 'string'
              )
            : [String(d.input_id ?? d.approval_id ?? '')];
        const valid = references.filter((ref) => current.get(run)?.has(ref));
        if (valid.length) {
          const known = this.questions.get(run) ?? new Set<string>();
          if (known.size === 0)
            this.pending.push({
              run,
              kind: 'waiting',
              text: `${issue} は回答を待っています`,
            });
          for (const ref of valid) known.add(ref);
          this.questions.set(run, known);
        }
      } else if (
        payload.type === 'commentary_candidate' &&
        !this.ended.has(run)
      ) {
        const message = d.message as
          | { message_id?: string; content?: string }
          | undefined;
        if (message?.message_id && message.content?.trim()) {
          // A later text block may become the next commentary. Do not start
          // an older pending report while its classification is unresolved.
          this.pending = this.pending.filter(
            (entry) => !(entry.run === run && entry.kind === 'commentary')
          );
          this.candidates.set(run, {
            id: message.message_id,
            content: message.content,
          });
        }
      } else if (
        payload.type === 'commentary_confirmed' &&
        !this.ended.has(run)
      ) {
        const candidate = this.candidates.get(run);
        if (candidate && candidate.id === d.message_id) {
          this.candidates.delete(run);
          this.pending = this.pending.filter(
            (entry) => !(entry.run === run && entry.kind === 'commentary')
          );
          this.pending.push({
            run,
            kind: 'commentary',
            text: candidate.content,
            prefix: `${source}：`,
          });
        }
      } else if (payload.type === 'message' && !this.ended.has(run)) {
        this.candidates.delete(run);
        const message = d.message as
          | { role?: string; content?: string }
          | undefined;
        if (
          d.final_output === false &&
          message?.role === 'assistant' &&
          message.content?.trim()
        ) {
          this.pending = this.pending.filter(
            (e) => !(e.run === run && e.kind === 'commentary')
          );
          this.pending.push({
            run,
            kind: 'commentary',
            text: message.content,
            prefix: `${source}：`,
          });
        }
      }
    }
    this.pending = this.pending.filter(
      (entry) => entry.kind !== 'waiting' || current.has(entry.run)
    );
    for (const [run, refs] of this.questions) {
      for (const ref of refs) if (!current.get(run)?.has(ref)) refs.delete(ref);
      if (!refs.size) this.questions.delete(run);
    }
    this.pump(
      requestedAt !== undefined && requestedAt >= this.readyAt
        ? active
        : undefined
    );
  }

  private pump(active?: string[]) {
    // Discard excluded pending speech, but keep all event state/dedup updates.
    this.pending = this.pending.filter(
      (entry) => this.speaker.shouldSpeak?.(entry.kind) !== false
    );
    if (!this.enabled || this.speaking || !this.pending.length) return;
    if (active) {
      const activeRuns = new Set(active);
      this.pending = this.pending.filter(
        (entry) =>
          entry.kind === 'terminal' ||
          entry.kind === 'waiting' ||
          activeRuns.has(entry.run)
      );
    }
    const priority = (entry: Entry) =>
      entry.kind === 'terminal' || entry.kind === 'waiting'
        ? 0
        : entry.kind === 'start'
          ? 1
          : 2;
    const generation = this.generation;
    while (
      generation === this.generation &&
      !this.speaking &&
      this.pending.length
    ) {
      let index = 0;
      for (let i = 1; i < this.pending.length; i++)
        if (priority(this.pending[i]) < priority(this.pending[index]))
          index = i;
      const entry = this.pending[index];
      // Between polls, only a terminal at the front of the priority order
      // can start. Other entries need a shared request made while ready.
      if (!active && entry.kind !== 'terminal') return;

      this.pending.splice(index, 1);
      this.speaking = true;
      let submitting = true;
      let finished = false;
      const done = () => {
        if (generation !== this.generation || finished) return;
        finished = true;
        this.speaking = false;
        if (submitting) return;
        this.readyAt = performance.now();
        this.pump();
      };
      try {
        this.speaker.speak(entry.text, done, entry.prefix);
      } catch {
        done();
      } finally {
        submitting = false;
      }
    }
  }
}
