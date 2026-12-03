import { PrimaryButton } from '@vibe/ui/components/PrimaryButton';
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
  type VersionDetail,
  type VersionDraft,
  type VersionMetadata,
} from './issue-version-drafts';

interface VersionState {
  created_version_id?: string;
  versions: VersionMetadata[];
  current_version_id: string;
  current_revision: number;
}

interface VersionError {
  versionId: string | null;
  message: string;
}

export function IssueVersionEditor({
  issueId,
  projectId,
  editorProps,
  onCurrentDescription,
  observedIssueRevision,
}: {
  issueId: string;
  projectId: string;
  observedIssueRevision: string | undefined;
  onCurrentDescription: (description: string | null | undefined) => void;
  editorProps: ComponentProps<typeof WYSIWYGEditor>;
}) {
  const { t } = useTranslation('common');
  const [state, setState] = useState<VersionState | null>(null);
  const [selected, setSelected] = useState<string | null>(null);
  const [drafts, setDrafts] = useState<Record<string, VersionDraft>>({});
  const [name, setName] = useState('');
  const [busy, setBusy] = useState(false);
  const [busyVersion, setBusyVersion] = useState<string | null>(null);
  const lock = useRef(false);
  const observedState = useRef<VersionState | null>(null);
  const requestSequence = useRef(0);
  const retrySelectedDetail = useRef(false);
  const retryCurrentDetail = useRef(false);
  const [detailRetry, setDetailRetry] = useState(0);
  const [currentDetailRetry, setCurrentDetailRetry] = useState(0);
  const [readError, setReadError] = useState<VersionError | null>(null);
  const [mutationError, setMutationError] = useState<VersionError | null>(null);
  const error = [mutationError, readError].find(
    (failure) =>
      failure && (failure.versionId === null || failure.versionId === selected)
  );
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
        throw new Error(
          detail?.message ||
            t('issueVersions.saveFailed', { status: response.status })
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
      const before = previous?.versions.find(
        (item) => item.id === previous.current_version_id
      );
      const after = next.versions.find(
        (item) => item.id === next.current_version_id
      );
      if (before?.id !== after?.id || before?.revision !== after?.revision)
        onCurrentDescription(undefined);
      observedState.current = next;
      setState(next);
      setSelected((previous) => previous ?? next.current_version_id);
    },
    [onCurrentDescription]
  );
  const listVersions = useCallback(
    () => request<VersionState>('?metadata_only=true'),
    [request]
  );
  useEffect(() => {
    let active = true;
    async function refresh() {
      if (lock.current) return;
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
    if (!selected) return;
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
        setDrafts((previous) => ({
          ...previous,
          [selected]: receiveVersionDetail(detail, previous[selected]),
        }));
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

  async function mutate(
    action: () => Promise<void>,
    source: 'read' | 'mutation' = 'mutation'
  ) {
    if (lock.current) return;
    lock.current = true;
    requestSequence.current += 1;
    setBusy(true);
    setBusyVersion(selected);
    setMutationError(null);
    try {
      await action();
      await refreshShapeFallback(PROJECT_ISSUES_SHAPE, {
        project_id: projectId,
      });
    } catch (cause) {
      const failure = { versionId: selected, message: String(cause) };
      if (source === 'read') {
        retrySelectedDetail.current = true;
        setReadError(failure);
      } else {
        setMutationError(failure);
      }
    } finally {
      // A sync notification may arrive while the mutation is locked. Refresh
      // after it settles so newer external changes are not lost.
      try {
        accept(await listVersions());
      } catch (cause) {
        retrySelectedDetail.current = true;
        setReadError(
          (previous) =>
            previous ?? { versionId: selected, message: String(cause) }
        );
      }
      lock.current = false;
      setBusy(false);
      setBusyVersion(null);
    }
  }
  function edit(patch: Partial<VersionDraft['values']>) {
    if (!selected) return;
    setDrafts((previous) => {
      const existing = previous[selected];
      if (!existing) return previous;
      return {
        ...previous,
        [selected]: {
          ...existing,
          values: { ...existing.values, ...patch },
        },
      };
    });
  }
  if (!state)
    return (
      <div className="p-base text-low" role="status">
        {error?.message || t('issueVersions.loading')}
      </div>
    );

  const hasChanges = draft ? changedVersionFields(draft).length > 0 : false;
  async function reloadVersion(id: string) {
    const detail = await request<VersionDetail>(`/${id}`);
    setDrafts((previous) => ({
      ...previous,
      [id]: receiveVersionDetail(detail, previous[id], true),
    }));
    if (observedState.current?.current_version_id === id)
      onCurrentDescription(detail.description);
    setReadError((previous) => (previous?.versionId === id ? null : previous));
  }

  return (
    <div className="space-y-base">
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
            className={`rounded-sm border px-base py-half focus-visible:ring-2 ${selected === item.id ? 'bg-secondary text-high' : 'text-low'}`}
            onClick={() => setSelected(item.id)}
          >
            {drafts[item.id]?.values.name ?? item.name}
            {item.id === state.current_version_id
              ? ` · ${t('issueVersions.current')}`
              : ''}
            {drafts[item.id] && changedVersionFields(drafts[item.id]).length > 0
              ? ' *'
              : ''}
          </PrimaryButton>
        ))}
      </div>
      {selected && draft && version && (
        <div className="flex flex-wrap items-center gap-half px-base">
          <input
            aria-label={t('issueVersions.name')}
            className="rounded-sm border bg-primary px-half text-normal"
            value={draft.values.name}
            onChange={(event) => edit({ name: event.target.value })}
          />
          <PrimaryButton
            variant="tertiary"
            type="button"
            disabled={busy || !hasChanges || !draft.values.name.trim()}
            onClick={() =>
              void mutate(async () => {
                const captured = draft;
                const next = await request<VersionState>(
                  `/${selected}`,
                  versionPatch(captured),
                  'PATCH'
                );
                const saved = next.versions.find(
                  (item) => item.id === selected
                )!;
                setDrafts((previous) => ({
                  ...previous,
                  [selected]: acknowledgeVersionSave(
                    previous[selected],
                    captured,
                    saved
                  ),
                }));
                accept(next);
              })
            }
          >
            {t('issueVersions.save')}
          </PrimaryButton>
          <span className="text-low" role="status">
            {busy && busyVersion === selected
              ? t('issueVersions.busy')
              : hasChanges
                ? t('issueVersions.unsaved')
                : t('issueVersions.saved')}
          </span>
          {selected !== state.current_version_id && (
            <PrimaryButton
              variant="tertiary"
              type="button"
              disabled={busy}
              onClick={() =>
                void mutate(async () => {
                  accept(
                    await request<VersionState>(
                      '/current',
                      {
                        version_id: selected,
                        expected_current_revision: state.current_revision,
                        expected_version_revision: version.revision,
                      },
                      'POST'
                    )
                  );
                })
              }
            >
              {t('issueVersions.makeCurrent')}
            </PrimaryButton>
          )}
        </div>
      )}
      <div className="flex flex-wrap gap-half px-base">
        <input
          aria-label={t('issueVersions.newName')}
          placeholder={t('issueVersions.newName')}
          className="rounded-sm border bg-primary px-half text-normal"
          value={name}
          onChange={(event) => setName(event.target.value)}
        />
        {(['copy', 'empty'] as const).map((kind) => (
          <PrimaryButton
            variant="tertiary"
            type="button"
            key={kind}
            disabled={busy || !name.trim() || (kind === 'copy' && !selected)}
            onClick={() =>
              void mutate(async () => {
                const next = await request<VersionState>(
                  '',
                  {
                    name,
                    ...(kind === 'copy' ? { source_version_id: selected } : {}),
                  },
                  'POST'
                );
                accept(next);
                setSelected(next.created_version_id ?? selected);
                setName('');
              })
            }
          >
            {kind === 'copy'
              ? t('issueVersions.copy')
              : t('issueVersions.empty')}
          </PrimaryButton>
        ))}
      </div>
      {error && (
        <div className="px-base text-error" role="alert">
          {error.message}
          <PrimaryButton
            variant="tertiary"
            type="button"
            disabled={busy}
            onClick={() => {
              if (selected) void mutate(() => reloadVersion(selected), 'read');
            }}
          >
            {t('issueVersions.reload')}
          </PrimaryButton>
        </div>
      )}
      {selected && draft ? (
        <>
          <ProjectIssueEditor
            projectId={projectId}
            {...editorProps}
            renderMermaid
            key={selected}
            contentKey={selected}
            value={draft.values.description}
            onChange={(description) => edit({ description })}
            saveStatus={hasChanges ? 'idle' : 'saved'}
          />
          {(['acceptance_criteria', 'acceptance_result'] as const).map(
            (field) => {
              const label =
                field === 'acceptance_criteria'
                  ? t('issueVersions.acceptanceCriteria')
                  : t('issueVersions.acceptanceResult');
              return (
                <section
                  key={field}
                  aria-label={label}
                  className="border-t px-base pt-base"
                >
                  <h3 className="text-sm font-medium text-high">{label}</h3>
                  <ProjectIssueEditor
                    projectId={projectId}
                    key={selected}
                    contentKey={`${selected}:${field}`}
                    value={draft.values[field]}
                    onChange={(value) => edit({ [field]: value })}
                    disabled={editorProps.disabled}
                    plainText={editorProps.plainText}
                    onRequestEdit={editorProps.onRequestEdit}
                    showStaticToolbar={
                      editorProps.disabled && !!editorProps.onRequestEdit
                    }
                    placeholder={t('issueVersions.optionalMarkdown')}
                    className="min-h-[2rem]"
                    readingStyle="compact"
                    renderMermaid
                    hideActions={editorProps.hideActions}
                  />
                </section>
              );
            }
          )}
        </>
      ) : (
        <div className="p-base text-low" role="status">
          {t('issueVersions.loading')}
        </div>
      )}
    </div>
  );
}
