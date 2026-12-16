import { PrimaryButton } from '@vibe/ui/components/PrimaryButton';
import { useBlocker } from '@tanstack/react-router';
import { useTranslation } from 'react-i18next';
import {
  useEffect,
  useRef,
  useState,
  useCallback,
  type ComponentProps,
} from 'react';
import type WYSIWYGEditor from '@/shared/components/WYSIWYGEditor';
import { ProjectIssueEditor } from '@/shared/components/ProjectIssueEditor';
import { PROJECT_ISSUES_SHAPE } from 'shared/remote-types';
import {
  FALLBACK_REFRESH_INTERVAL_MS,
  refreshShapeFallback,
} from '@/shared/lib/electric/collections';
import { makeRequest } from '@/shared/lib/remoteApi';
import {
  acknowledgeVersionSave,
  changedVersionFields,
  receiveVersionDetail,
  versionPatch,
  versionFields,
  type VersionField,
  type VersionDetail,
  type VersionDraft,
  type VersionMetadata,
} from './issue-version-drafts';

interface VersionState {
  created_version_id?: string;
  versions: VersionMetadata[];
  current_version_id: string;
}

interface VersionError {
  versionId: string | null;
  message: string;
}

type PendingFields = Partial<VersionDraft['values']>;

interface QueuedSave {
  values: PendingFields;
  reapply?: { draft: VersionDraft; fields: VersionField[] };
}

interface SaveFailure {
  message: string;
  fields: VersionField[];
  reviewed?: VersionDetail;
}

class VersionRequestError extends Error {
  constructor(
    message: string,
    readonly status: number,
    readonly cloneNotCreated: boolean
  ) {
    super(message);
  }
}

function NavigationGuard({
  dirty,
  hasPending,
  flush,
}: {
  dirty: boolean;
  hasPending: () => boolean;
  flush: () => Promise<boolean>;
}) {
  useBlocker({
    shouldBlockFn: async () => hasPending() && !(await flush()),
    enableBeforeUnload: dirty,
  });
  return null;
}

export function IssueVersionEditor({
  issueId,
  projectId,
  userId,
  editorProps,
  onCurrentDescription,
  observedIssueRevision,
  guardNavigation = false,
}: {
  issueId: string;
  projectId: string;
  userId: string;
  observedIssueRevision: string | undefined;
  onCurrentDescription: (description: string | null | undefined) => void;
  guardNavigation?: boolean;
  editorProps: ComponentProps<typeof WYSIWYGEditor>;
}) {
  const { t } = useTranslation('common');
  const [state, setState] = useState<VersionState | null>(null);
  const [selected, setSelected] = useState<string | null>(null);
  const conversionErrors = useRef(new Set<VersionField>());
  const [conversionFailed, setConversionFailed] = useState(false);
  const [drafts, setDrafts] = useState<Record<string, VersionDraft>>({});
  const draftsRef = useRef(drafts);
  const [saveErrors, setSaveErrors] = useState<Record<string, SaveFailure>>({});
  const failures = useRef(saveErrors);
  const queued = useRef(new Map<string, QueuedSave>());
  const saving = useRef<Promise<void> | null>(null);
  const activeSave = useRef<{
    id: string;
    values: PendingFields;
  } | null>(null);
  const cloneStorageKey = `lvk:issue-version-copy:${userId}:${projectId}:${issueId}`;
  const [pendingClone, setPendingClone] = useState(() => {
    try {
      const value = sessionStorage.getItem(cloneStorageKey);
      if (!value) return null;
      const [source, id] = value.split(':');
      return source && id ? { source, id } : null;
    } catch {
      return null;
    }
  });
  const cloneRequest = useRef(pendingClone);
  const cloneRecoverable = useRef(!!pendingClone);
  const cloneInFlight = useRef(false);
  const [cloning, setCloning] = useState(false);
  const [cloneError, setCloneError] = useState<VersionError | null>(null);
  const [navigationBlocked, setNavigationBlocked] = useState(false);
  const [busyVersion, setBusyVersion] = useState<string | null>(null);
  const observedState = useRef<VersionState | null>(null);
  const requestSequence = useRef(0);
  const retrySelectedDetail = useRef(false);
  const retryCurrentDetail = useRef(false);
  const [detailRetry, setDetailRetry] = useState(0);
  const [currentDetailRetry, setCurrentDetailRetry] = useState(0);
  const [readError, setReadError] = useState<VersionError | null>(null);
  const error = [cloneError, readError].find(
    (failure) =>
      failure && (failure.versionId === null || failure.versionId === selected)
  );
  const putDraft = useCallback((id: string, draft: VersionDraft) => {
    draftsRef.current = { ...draftsRef.current, [id]: draft };
    setDrafts(draftsRef.current);
  }, []);
  const saveError = useCallback((id: string, failure?: SaveFailure) => {
    const next = { ...failures.current };
    if (failure) next[id] = failure;
    else delete next[id];
    failures.current = next;
    setSaveErrors(next);
  }, []);
  const base = `/v1/issues/${issueId}/versions`;
  const request = useCallback(
    async function request<T>(
      path: string,
      body?: unknown,
      method = 'GET'
    ): Promise<T> {
      const response = await makeRequest(base + path, {
        method,
        ...(body === undefined ? {} : { body: JSON.stringify(body) }),
      });
      if (!response.ok) {
        const detail = await response.json().catch(() => null);
        throw new VersionRequestError(
          detail?.message ||
            t('issueVersions.saveFailed', { status: response.status }),
          response.status,
          detail?.clone_not_created === true
        );
      }
      return response.json();
    },
    [base, t]
  );
  const accept = useCallback(
    (next: VersionState) => {
      requestSequence.current += 1;
      const previous = observedState.current;
      const received = new Map(next.versions.map((item) => [item.id, item]));
      if (
        previous &&
        previous.versions.some((item) => {
          const incoming = received.get(item.id);
          return (
            !incoming ||
            incoming.revision < item.revision ||
            (incoming.acceptance_result_updated_at ?? '') <
              (item.acceptance_result_updated_at ?? '')
          );
        })
      )
        return;
      const before = previous?.versions.find(
        (item) => item.id === previous.current_version_id
      );
      const after = next.versions.find(
        (item) => item.id === next.current_version_id
      );
      if (before?.id !== after?.id || before?.revision !== after?.revision)
        onCurrentDescription(undefined);
      if (before && before.id !== next.current_version_id) {
        const id = before.id;
        queued.current.delete(id);
        const local = draftsRef.current[id];
        const failure = failures.current[id];
        const fields = local
          ? changedVersionFields(local, failure?.fields)
          : [];
        if (
          local &&
          (failure || fields.length || conversionErrors.current.size)
        ) {
          saveError(id, {
            message: t('issueVersions.frozenDraft', {
              number: before.version_number,
            }),
            fields,
          });
        }
      }
      observedState.current = next;
      setState(next);
      setSelected((previous) => previous ?? next.current_version_id);
    },
    [onCurrentDescription, saveError, t]
  );
  const listVersions = useCallback(
    () => request<VersionState>('?metadata_only=true'),
    [request]
  );
  useEffect(() => {
    let active = true;
    async function refresh() {
      if (saving.current || cloneInFlight.current) return;
      const sequence = ++requestSequence.current;
      try {
        const next = await listVersions();
        if (active && sequence === requestSequence.current) {
          accept(next);
          // List metadata can already be current when its detail read failed.
          if (retrySelectedDetail.current) setDetailRetry((count) => count + 1);
          if (retryCurrentDetail.current)
            setCurrentDetailRetry((count) => count + 1);
        }
      } catch (cause) {
        if (
          active &&
          sequence === requestSequence.current &&
          !observedState.current
        )
          setReadError({ versionId: null, message: String(cause) });
      }
    }

    void refresh();
    const interval = window.setInterval(refresh, FALLBACK_REFRESH_INTERVAL_MS);
    return () => {
      active = false;
      window.clearInterval(interval);
    };
  }, [observedIssueRevision, accept, listVersions]);

  const draft = selected ? drafts[selected] : undefined;
  const version = state?.versions.find((item) => item.id === selected);
  const selectedRevision = version?.revision;
  const selectedResultTime = version?.acceptance_result_updated_at;
  const currentId = state?.current_version_id;
  const currentRevision = state?.versions.find(
    (item) => item.id === currentId
  )?.revision;
  const selectedIsCurrent = selected === currentId;

  useEffect(() => {
    if (!selected || failures.current[selected]) return;
    retrySelectedDetail.current = false;
    let active = true;
    void request<VersionDetail>(`/${selected}`)
      .then((detail) => {
        if (!active) return;
        const observed = observedState.current?.versions.find(
          (item) => item.id === selected
        );
        if (
          observed &&
          (detail.revision < observed.revision ||
            (detail.acceptance_result_updated_at ?? '') <
              (observed.acceptance_result_updated_at ?? ''))
        ) {
          retrySelectedDetail.current = true;
          return;
        }
        if (
          activeSave.current?.id === selected ||
          queued.current.get(selected)?.reapply
        ) {
          retrySelectedDetail.current = true;
          return;
        }
        const draft = draftsRef.current[selected];
        if (
          draft &&
          (detail.revision < draft.revision ||
            (detail.acceptance_result_updated_at ?? '') <
              (draft.resultUpdatedAt ?? ''))
        )
          return;
        if (!failures.current[selected]) {
          const refreshed = receiveVersionDetail(detail, draft);
          const pending = queued.current.get(selected)?.values;
          // A later observation must not revive a save already satisfied here.
          if (pending) {
            for (const field of versionFields) {
              if (pending[field] === refreshed.base[field])
                delete pending[field];
            }
          }
          putDraft(selected, refreshed);
        }
        if (observedState.current?.current_version_id === selected)
          onCurrentDescription(detail.description);
        setReadError((previous) =>
          previous?.versionId === null || previous?.versionId === selected
            ? null
            : previous
        );
      })
      .catch((cause) => {
        if (!active) return;
        retrySelectedDetail.current = true;
        setReadError({ versionId: selected, message: String(cause) });
      });
    return () => {
      active = false;
    };
  }, [
    selected,
    selectedRevision,
    selectedResultTime,
    selectedIsCurrent,
    detailRetry,
    putDraft,
    onCurrentDescription,
    request,
  ]);

  // The panel also uses the official body while the editor is showing a draft
  // version. In that case, only its specification revision needs observation.
  useEffect(() => {
    retryCurrentDetail.current = false;
    if (!currentId || selectedIsCurrent) return;
    let active = true;
    void request<VersionDetail>(`/${currentId}`)
      .then((detail) => {
        if (!active || observedState.current?.current_version_id !== currentId)
          return;
        const observed = observedState.current.versions.find(
          (item) => item.id === currentId
        );
        if (observed && detail.revision < observed.revision) {
          retryCurrentDetail.current = true;
          return;
        }
        onCurrentDescription(detail.description);
      })
      .catch(() => {
        // The panel can use ordinary Issue detail until the next metadata poll.
        if (active) retryCurrentDetail.current = true;
      });
    return () => {
      active = false;
    };
  }, [
    currentId,
    currentRevision,
    selectedIsCurrent,
    currentDetailRetry,
    onCurrentDescription,
    request,
  ]);

  function edit(id: string, field: VersionField, value: string) {
    if (observedState.current?.current_version_id !== id) return;
    const draft = draftsRef.current[id];
    if (draft && draft.values[field] !== value) {
      setNavigationBlocked(false);
      putDraft(id, { ...draft, values: { ...draft.values, [field]: value } });
    }
  }

  function enqueue(id: string, fields: readonly VersionField[]) {
    const draft = draftsRef.current[id];
    if (
      !draft ||
      failures.current[id] ||
      observedState.current?.current_version_id !== id
    )
      return;
    const entry = queued.current.get(id);
    const values = { ...entry?.values };
    const reapply = entry?.reapply;
    const active =
      activeSave.current?.id === id ? activeSave.current.values : {};
    for (const field of fields) {
      const baseline = reapply?.fields.includes(field)
        ? reapply.draft.values[field]
        : (active[field] ?? draft.base[field]);
      if (draft.values[field] === baseline) delete values[field];
      else values[field] = draft.values[field];
    }
    if (reapply || Object.keys(values).length)
      queued.current.set(id, { values, reapply });
    else queued.current.delete(id);
  }

  async function saveQueued(background = false) {
    if (saving.current) return saving.current;
    if (!queued.current.size) return;
    const pending = async () => {
      while (queued.current.size) {
        const entry = queued.current.entries().next().value;
        if (!entry) break;
        const [id, { values, reapply }] = entry;
        if (reapply && Object.keys(values).length)
          queued.current.set(id, { values });
        else queued.current.delete(id);
        const draft = draftsRef.current[id];
        if (!draft || failures.current[id]) continue;
        const captured = reapply?.draft ?? {
          ...draft,
          values: { ...draft.base, ...values },
        };
        // Only an explicit reapply sends equal text with the reviewed CAS.
        const submitted = reapply?.fields ?? changedVersionFields(captured);
        if (!submitted.length) continue;
        requestSequence.current += 1;
        setBusyVersion(id);
        activeSave.current = {
          id,
          values: Object.fromEntries(
            submitted.map((field) => [field, captured.values[field]])
          ),
        };
        try {
          // The UUID stays fixed even if a different version has become current.
          const next = await request<VersionState>(
            `/${id}`,
            versionPatch(captured, submitted),
            'PATCH'
          );
          const saved = next.versions.find((item) => item.id === id);
          if (!saved) throw new Error(t('issueVersions.unknownSave'));
          putDraft(
            id,
            acknowledgeVersionSave(
              draftsRef.current[id],
              captured,
              saved,
              submitted
            )
          );
          accept(next);
        } catch (error) {
          saveError(id, {
            message:
              error instanceof VersionRequestError && error.status < 500
                ? error.message
                : t('issueVersions.unknownSave'),
            fields: submitted,
          });
          if (error instanceof VersionRequestError && error.status === 409) {
            // A peer may have cloned while the PATCH was in flight.
            await listVersions()
              .then(accept)
              .catch(() => {
                // Review will retry the read. Never retry the write automatically.
              });
          }
        } finally {
          activeSave.current = null;
        }
      }
    };
    saving.current = pending().finally(() => {
      saving.current = null;
      setBusyVersion(null);
      if (retrySelectedDetail.current) setDetailRetry((count) => count + 1);
      if (!background || document.visibilityState === 'visible')
        void refreshShapeFallback(PROJECT_ISSUES_SHAPE, {
          project_id: projectId,
        }).catch(() => {});
    });
    return saving.current;
  }

  function hasPending() {
    return (
      cloneInFlight.current ||
      (!!cloneRequest.current && !cloneRecoverable.current) ||
      hasPendingEdits()
    );
  }

  function hasPendingEdits() {
    return (
      conversionErrors.current.size > 0 ||
      !!saving.current ||
      Object.keys(failures.current).length > 0 ||
      Object.values(draftsRef.current).some(
        (draft) => changedVersionFields(draft).length > 0
      )
    );
  }

  function flush(background = false) {
    const id = observedState.current?.current_version_id;
    if (id) enqueue(id, versionFields);
    return saveQueued(background);
  }

  const flushOnHide = useRef(flush);
  flushOnHide.current = flush;
  useEffect(() => {
    // Ordinary fetch avoids the browser's shared 64 KiB keepalive quota.
    // A request started here is still best-effort if the page is destroyed.
    const pageHide = () => void flushOnHide.current(true);
    const visibilityChanged = () => {
      if (document.visibilityState === 'hidden') pageHide();
    };
    document.addEventListener('visibilitychange', visibilityChanged);
    window.addEventListener('pagehide', pageHide);
    return () => {
      document.removeEventListener('visibilitychange', visibilityChanged);
      window.removeEventListener('pagehide', pageHide);
    };
  }, []);

  async function reviewSaved(id: string, failure: SaveFailure) {
    try {
      const reviewed = await request<VersionDetail>(`/${id}`);
      // A detail read alone cannot tell whether reapplying is still allowed.
      accept(await listVersions());
      if (failures.current[id] === failure)
        saveError(id, { ...failure, reviewed });
    } catch (error) {
      if (failures.current[id] === failure)
        saveError(id, { ...failure, message: String(error) });
    }
  }

  function discardFrozenDraft(id: string) {
    // Only this explicit action may drop text that never reached the server.
    const next = { ...draftsRef.current };
    delete next[id];
    draftsRef.current = next;
    setDrafts(next);
    saveError(id);
    conversionErrors.current.clear();
    setConversionFailed(false);
    editorProps.onConversionErrorChange?.(false);
    setNavigationBlocked(false);
    setDetailRetry((count) => count + 1);
  }

  function resolveDraft(
    id: string,
    reviewed: VersionDetail,
    fields: VersionField[]
  ) {
    if (fields.length && observedState.current?.current_version_id !== id)
      return;
    const local = draftsRef.current[id];
    // Let a just-edited field appear in the review before applying it.
    if (
      fields.length &&
      changedVersionFields(local, failures.current[id]?.fields).some(
        (field) => !fields.includes(field)
      )
    )
      return;
    const draft = receiveVersionDetail(reviewed);
    for (const field of fields) draft.values[field] = local.values[field];
    putDraft(id, draft);
    saveError(id);
    if (fields.length) {
      queued.current.set(id, { values: {}, reapply: { draft, fields } });
      void saveQueued();
    } else {
      queued.current.delete(id);
      setDetailRetry((count) => count + 1);
    }
  }

  function rememberClone(value: typeof pendingClone) {
    cloneRequest.current = value;
    setPendingClone(value);
    try {
      if (value)
        sessionStorage.setItem(cloneStorageKey, `${value.source}:${value.id}`);
      else sessionStorage.removeItem(cloneStorageKey);
      cloneRecoverable.current = true;
    } catch {
      cloneRecoverable.current = false;
    }
  }

  async function duplicate(id: string) {
    if (cloneInFlight.current || conversionErrors.current.size) return;
    cloneInFlight.current = true;
    setCloning(true);
    setCloneError(null);
    try {
      // A copy freezes the current version even when the source is historical.
      // Wait for all three fields, including edits queued during another save.
      await flush();
      if (hasPendingEdits()) {
        setNavigationBlocked(true);
        return;
      }
      if (!cloneRequest.current)
        rememberClone({ id: crypto.randomUUID(), source: id });
      const operation = cloneRequest.current;
      if (!operation) return;
      requestSequence.current += 1;
      const next = await request<VersionState>(
        '',
        {
          source_version_id: id,
          request_id: operation.id,
        },
        'POST'
      );
      rememberClone(null);
      accept(next);
      if (!conversionErrors.current.size)
        setSelected(next.created_version_id ?? id);
      void refreshShapeFallback(PROJECT_ISSUES_SHAPE, {
        project_id: projectId,
      }).catch(() => {});
    } catch (error) {
      if (error instanceof VersionRequestError && error.cloneNotCreated)
        rememberClone(null);
      setCloneError({ versionId: id, message: String(error) });
    } finally {
      cloneInFlight.current = false;
      setCloning(false);
    }
  }

  if (!state)
    return (
      <div className="p-base text-low" role="status">
        {error?.message || t('issueVersions.loading')}
      </div>
    );

  const hasChanges = draft ? changedVersionFields(draft).length > 0 : false;
  const failure = selected ? saveErrors[selected] : undefined;
  const savedForReview = selectedIsCurrent ? failure?.reviewed : undefined;
  const reviewFields =
    draft && failure ? changedVersionFields(draft, failure.fields) : [];
  const blockedVersion = state.versions.find((item) => saveErrors[item.id]);
  const readOnly = !selectedIsCurrent || cloning;

  return (
    <div className="space-y-base">
      {guardNavigation && (
        <NavigationGuard
          dirty={hasPending()}
          hasPending={hasPending}
          flush={async () => {
            await flush();
            const blocked = hasPending();
            setNavigationBlocked(blocked);
            return !blocked;
          }}
        />
      )}
      {((navigationBlocked && hasPending()) ||
        (blockedVersion && blockedVersion.id !== selected)) && (
        <div
          className="flex items-center gap-half px-base text-error"
          role="alert"
        >
          {blockedVersion
            ? navigationBlocked
              ? t('issueVersions.navigationSaveFailed', {
                  number: blockedVersion.version_number,
                })
              : saveErrors[blockedVersion.id].message
            : t('issueVersions.navigationPending')}
          {blockedVersion && blockedVersion.id !== selected && (
            <PrimaryButton
              variant="tertiary"
              type="button"
              disabled={conversionFailed}
              onClick={() => {
                if (!conversionErrors.current.size)
                  setSelected(blockedVersion.id);
              }}
            >
              {t('issueVersions.openVersion', {
                number: blockedVersion.version_number,
              })}
            </PrimaryButton>
          )}
        </div>
      )}
      {version && !selectedIsCurrent && (
        <p className="px-base text-low" role="status">
          {t('issueVersions.pastVersion', { number: version.version_number })}
        </p>
      )}
      <div
        className="flex flex-wrap gap-half px-base"
        role="tablist"
        aria-label={t('issueVersions.tabs')}
      >
        {state.versions.map((item) => (
          <PrimaryButton
            variant="tertiary"
            key={item.id}
            type="button"
            role="tab"
            aria-selected={selected === item.id}
            disabled={(conversionFailed || cloning) && selected !== item.id}
            className={`rounded-sm border px-base py-half focus-visible:ring-2 ${selected === item.id ? 'bg-secondary text-high' : 'text-low'}`}
            onClick={() => {
              if (selected === item.id || conversionErrors.current.size) return;
              if (selected) {
                enqueue(selected, versionFields);
                void saveQueued();
              }
              setSelected(item.id);
            }}
          >
            {t('issueVersions.number', { number: item.version_number })}
            {item.id === state.current_version_id
              ? ` · ${t('issueVersions.current')}`
              : ''}
            {saveErrors[item.id] ||
            (drafts[item.id] &&
              changedVersionFields(drafts[item.id]).length > 0)
              ? ' *'
              : ''}
          </PrimaryButton>
        ))}
      </div>
      {selected && draft && (
        <div className="flex flex-wrap items-center gap-half px-base">
          <PrimaryButton
            variant="tertiary"
            type="button"
            disabled={cloning || conversionFailed || !!blockedVersion}
            onClick={() => void duplicate(pendingClone?.source ?? selected)}
          >
            {t(
              cloning
                ? 'issueVersions.busy'
                : pendingClone
                  ? 'issueVersions.retryDuplicate'
                  : 'issueVersions.copy'
            )}
          </PrimaryButton>
          <span className="text-low" role="status">
            {busyVersion === selected
              ? t('issueVersions.busy')
              : failure || conversionFailed
                ? t('issueVersions.notSaved')
                : hasChanges
                  ? t('issueVersions.unsaved')
                  : t('issueVersions.saved')}
          </span>
        </div>
      )}
      {(failure || error) && (
        <div className="px-base text-error" role="alert">
          {failure?.message || error?.message}
          {(failure ? !savedForReview : error !== cloneError) && (
            <PrimaryButton
              variant="tertiary"
              type="button"
              disabled={
                busyVersion === selected ||
                (selectedIsCurrent && conversionFailed)
              }
              onClick={() => {
                if (!selected) return;
                if (!failure) setDetailRetry((count) => count + 1);
                else if (selectedIsCurrent) void reviewSaved(selected, failure);
                else discardFrozenDraft(selected);
              }}
            >
              {t(
                failure
                  ? selectedIsCurrent
                    ? 'issueVersions.reviewSaved'
                    : 'issueVersions.useSaved'
                  : 'issueVersions.reload'
              )}
            </PrimaryButton>
          )}
        </div>
      )}
      {selected && savedForReview && (
        <section
          className="space-y-half px-base"
          aria-label={t('issueVersions.reviewSaved')}
        >
          {reviewFields.map((field) => (
            <div key={field}>
              <div>
                {t(
                  `issueVersions.${
                    field === 'description'
                      ? 'description'
                      : field === 'acceptance_criteria'
                        ? 'acceptanceCriteria'
                        : 'acceptanceResult'
                  }`
                )}
              </div>
              <pre className="whitespace-pre-wrap break-words">
                {savedForReview[field]}
              </pre>
            </div>
          ))}
          <PrimaryButton
            variant="tertiary"
            type="button"
            disabled={busyVersion === selected || conversionFailed}
            onClick={() => resolveDraft(selected, savedForReview, reviewFields)}
          >
            {t('issueVersions.retryDraft')}
          </PrimaryButton>
          <PrimaryButton
            variant="tertiary"
            type="button"
            disabled={busyVersion === selected || conversionFailed}
            onClick={() => resolveDraft(selected, savedForReview, [])}
          >
            {t('issueVersions.useSaved')}
          </PrimaryButton>
        </section>
      )}
      {selected && draft ? (
        versionFields.map((field) => {
          const id = selected;
          const isBody = field === 'description';
          const label =
            field === 'acceptance_criteria'
              ? t('issueVersions.acceptanceCriteria')
              : t('issueVersions.acceptanceResult');
          return (
            <section
              key={`${id}:${field}`}
              aria-label={isBody ? undefined : label}
              className={isBody ? undefined : 'border-t px-base pt-base'}
              onBlur={(event) => {
                if (event.currentTarget.contains(event.relatedTarget)) return;
                const toolbar = event.relatedTarget?.closest(
                  '[data-floating-toolbar]'
                );
                if (
                  toolbar?.getAttribute('data-editor-content-key') ===
                  `${id}:${field}`
                )
                  return;
                enqueue(id, [field]);
                void saveQueued();
              }}
            >
              {!isBody && (
                <h3 className="text-sm font-medium text-high">{label}</h3>
              )}
              {!selectedIsCurrent &&
              reviewFields.includes(field) &&
              !conversionErrors.current.has(field) ? (
                <textarea
                  readOnly
                  aria-label={isBody ? t('issueVersions.description') : label}
                  className="block w-full resize-y rounded-sm border bg-primary p-base text-normal"
                  rows={5}
                  value={draft.values[field]}
                />
              ) : (
                <ProjectIssueEditor
                  projectId={projectId}
                  {...(isBody
                    ? editorProps
                    : {
                        disabled: editorProps.disabled,
                        plainText: editorProps.plainText,
                        onRequestEdit: editorProps.onRequestEdit,
                        showStaticToolbar:
                          editorProps.disabled && !!editorProps.onRequestEdit,
                        placeholder: t('issueVersions.optionalMarkdown'),
                        className: 'min-h-[2rem]',
                        readingStyle: 'compact' as const,
                        hideActions: editorProps.hideActions,
                      })}
                  {...(readOnly && {
                    disabled: true,
                    inputLocked: conversionErrors.current.has(field),
                    onRequestEdit: undefined,
                    showStaticToolbar: false,
                    staticToolbarActions: undefined,
                    placeholder: '',
                  })}
                  renderMermaid
                  contentKey={`${id}:${field}`}
                  value={draft.values[field]}
                  onChange={(value) => edit(id, field, value)}
                  onConversionErrorChange={(failed) => {
                    if (failed) conversionErrors.current.add(field);
                    else conversionErrors.current.delete(field);
                    const hasErrors = conversionErrors.current.size > 0;
                    setConversionFailed(hasErrors);
                    editorProps.onConversionErrorChange?.(hasErrors);
                  }}
                  saveStatus={
                    busyVersion === id || hasChanges || failure
                      ? 'idle'
                      : 'saved'
                  }
                />
              )}
            </section>
          );
        })
      ) : (
        <div className="p-base text-low" role="status">
          {t('issueVersions.loading')}
        </div>
      )}
    </div>
  );
}
