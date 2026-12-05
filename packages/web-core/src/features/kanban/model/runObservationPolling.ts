import type { PendingQuestion, RunObservation } from './runSpeechQueue';

export type RunObservationPage = {
  cursor: number;
  events: RunObservation[];
  pending: (PendingQuestion & {
    workspace_id?: string;
    needs_async_answer?: boolean;
  })[];
  active: string[];
};

/** A failed connection starts a fresh subscription instead of replaying its gap. */
export function startRunObservationPolling(
  initial: RunObservationPage | undefined,
  load: (
    cursor: number | undefined,
    signal: AbortSignal
  ) => Promise<RunObservationPage>,
  accept: RunObservationListener['page'],
  fail?: () => void
) {
  let stopped = false;
  let cursor: number | undefined = initial?.cursor;
  let timer: ReturnType<typeof setTimeout> | undefined;
  const abort = new AbortController();
  if (initial) accept(initial, true);
  async function poll() {
    try {
      const requestedAt = performance.now();
      const page = await load(cursor, abort.signal);
      if (stopped) return;
      const baseline = cursor === undefined;
      cursor = page.cursor;
      accept(page, baseline, requestedAt);
    } catch {
      cursor = undefined;
      if (!stopped) fail?.();
    }
    if (!stopped) timer = setTimeout(poll, 1000);
  }
  void poll();
  return () => {
    stopped = true;
    abort.abort();
    if (timer) clearTimeout(timer);
  };
}

export type RunObservationListener = {
  // requestedAt is present only for pages from a real poll, including reconnects.
  page: (
    page: RunObservationPage,
    baseline: boolean,
    requestedAt?: number
  ) => void;
  /** Called when polling fails before this listener received any page. */
  error?: () => void;
};

/**
 * One cursor subscription per board Project, shared by speech and card refresh.
 * Polling runs only while at least one consumer listens. A late consumer joins
 * at the latest delivered cursor and never receives earlier events.
 */
export class RunObservationHub {
  // Passive React consumers use the same snapshot; the board/speech listeners
  // retain ownership of polling, including visibility and reconnect behaviour.
  private snapshotListeners = new Set<() => void>();
  getSnapshot = () => this.last;
  subscribeSnapshot = (listener: () => void) => {
    this.snapshotListeners.add(listener);
    return () => {
      this.snapshotListeners.delete(listener);
    };
  };

  private listeners = new Set<RunObservationListener>();
  private waiting = new Set<RunObservationListener>();
  private last: RunObservationPage | null = null;
  private stop: (() => void) | null = null;

  constructor(
    readonly projectId: string,
    private readonly load: (
      cursor: number | undefined,
      signal: AbortSignal
    ) => Promise<RunObservationPage>
  ) {}

  subscribe(listener: RunObservationListener) {
    this.listeners.add(listener);
    if (this.last) listener.page({ ...this.last, events: [] }, true);
    else this.waiting.add(listener);
    if (!this.stop) {
      this.stop = startRunObservationPolling(
        undefined,
        this.load,
        (page, baseline, requestedAt) =>
          this.publish(page, baseline, requestedAt),
        () => this.fail()
      );
    }
    return () => {
      this.listeners.delete(listener);
      this.waiting.delete(listener);
      if (this.listeners.size || !this.stop) return;
      this.stop();
      this.stop = null;
      this.last = null;
      for (const listener of this.snapshotListeners) listener();
    };
  }

  private publish(
    page: RunObservationPage,
    baseline: boolean,
    requestedAt?: number
  ) {
    this.last = page;
    for (const listener of this.snapshotListeners) listener();
    this.waiting.clear();
    for (const listener of [...this.listeners]) {
      if (this.listeners.has(listener))
        listener.page(page, baseline, requestedAt);
    }
  }

  private fail() {
    // The next successful page re-establishes a baseline for every listener.
    this.last = null;
    for (const listener of this.snapshotListeners) listener();
    const waiting = [...this.waiting];
    this.waiting.clear();
    for (const listener of waiting) listener.error?.();
  }
}

const ISSUE_STATUS_TERMINALS = [
  'succeeded',
  'failed',
  'cancelled',
  'crashed',
  'audit_failed',
];

/**
 * The server writes card order alongside lifecycle events for starts, waits
 * and terminal transitions. Refresh at most once per page. A later baseline
 * may have skipped transitions.
 */
export function createIssueRefreshListener(
  refresh: () => void,
  { refreshOnFirstBaseline = false } = {}
): RunObservationListener {
  let connected = false;
  const statusByAttempt = new Map<string, string>();
  return {
    page(page, baseline) {
      if (baseline) {
        const recovered = connected || refreshOnFirstBaseline;
        connected = true;
        statusByAttempt.clear();
        if (recovered) refresh();
        return;
      }
      let changed = false;
      for (const { run_id, attempt, payload } of page.events) {
        if (payload.type !== 'lifecycle_changed') continue;
        const status = payload.data.status;
        if (typeof status !== 'string') continue;
        const key = `${run_id}:${attempt}`;
        if (ISSUE_STATUS_TERMINALS.includes(status)) {
          statusByAttempt.delete(key);
          changed = true;
          continue;
        }
        const previous = statusByAttempt.get(key);
        statusByAttempt.set(key, status);
        const starting =
          status === 'running' &&
          (previous === undefined ||
            previous === 'pending' ||
            previous === 'starting');
        const enteringWait =
          (status === 'awaiting_input' || status === 'awaiting_approval') &&
          status !== previous;
        changed ||= starting || enteringWait;
      }
      if (changed) refresh();
    },
  };
}
