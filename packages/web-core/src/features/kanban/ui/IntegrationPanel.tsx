import { IntegrationCandidateCommits } from '@/shared/components/IntegrationCandidateCommits';
import { readUtility } from '@/shared/lib/projectUtilitiesApi';
import { formatUtcDateTime } from '@/shared/lib/date';
import { useTranslation } from 'react-i18next';
import { useProjectViewStore } from '@/features/kanban/model/projectViewStore';
import { useEffect, useRef, useState } from 'react';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { Button } from '@vibe/ui/components/Button';
import {
  Dialog,
  DialogContent,
  DialogHeader,
  DialogTitle,
  DialogDescription,
} from '@vibe/ui/components/KeyboardDialog';
import { useProjectContext } from '@/shared/hooks/useProjectContext';
import { useAppNavigation } from '@/shared/hooks/useAppNavigation';
import { repoApi } from '@/shared/lib/api';
import { useUserSystem } from '@/shared/hooks/useUserSystem';
import { useExecutorConfig } from '@/shared/hooks/useExecutorConfig';
import { useAgentProviderOptions } from '@/shared/hooks/useAgentProviderPolicy';
import { ModelSelectorContainer } from '@/shared/components/ModelSelectorContainer';
import { SettingsDialog } from '@/shared/dialogs/settings/SettingsDialog';
import {
  AgentProviderCapability,
  BaseCodingAgent,
  ExecutionMode,
  PermissionPolicy,
} from 'shared/types';
import {
  integrationApi,
  integrationCanCancel,
  integrationCanRecover,
  integrationDoneLabel,
  integrationStatusLabel,
  integrationWikiLabel,
  integrationSelectionCommit,
  integrationSelectionIsCurrent,
} from '@/shared/lib/integrationApi';
import type {
  CreateIntegrationRequest,
  RepositoryMemoryState,
  IntegrationSelection,
  IntegrationValidationMode,
} from 'shared/types';

/** Local Board only. Selection is deliberate, including the adopted Workspace;
 * network retries retain their request ID and cannot substitute another set. */
export function IntegrationPanel({
  focusedRunId,
  onClearFocus,
}: {
  focusedRunId: string | null;
  onClearFocus: () => void;
}) {
  const { t, i18n } = useTranslation('common');
  const { projectId, issues } = useProjectContext();
  const navigation = useAppNavigation();
  const client = useQueryClient();
  const [panelOpen, setOpen] = useState(false);
  const requestedProject = useProjectViewStore((s) => s.integrationProject);
  const setRequestedProject = useProjectViewStore(
    (s) => s.setIntegrationProject
  );
  const open =
    panelOpen || focusedRunId !== null || requestedProject === projectId;
  const [repositoryId, setRepositoryId] = useState('');
  const [target, setTarget] = useState('');
  const [instructions, setInstructions] = useState('');
  const [selected, setSelected] = useState<
    Record<string, IntegrationSelection>
  >({});
  const [error, setError] = useState<'preference' | 'operation' | null>(null);
  const [errorDetail, setErrorDetail] = useState<string | null>(null);
  const pendingRequest = useRef<CreateIntegrationRequest | null>(null);
  const { profiles, config, updateAndSaveConfig } = useUserSystem();
  const validationMode = config?.integration_validation_mode;
  const preference = useMutation({
    mutationFn: async (value: IntegrationValidationMode) => {
      if (
        !(await updateAndSaveConfig({ integration_validation_mode: value }))
      ) {
        throw new Error(t('integrationPanel.saveError'));
      }
    },
    onError: (error) => {
      setErrorDetail(error instanceof Error ? error.message : String(error));
      setError('preference');
    },
  });
  const agent = useExecutorConfig({
    profiles,
    lastUsedConfig: null,
    configExecutorProfile: { executor: BaseCodingAgent.CODEX, variant: null },
    hiddenAgents: config?.hidden_agents,
    onPersist: () => {
      pendingRequest.current = null;
    },
  });
  const { options: providerOptions } = useAgentProviderOptions({
    executors: agent.executorOptions.filter(
      (executor) => executor === BaseCodingAgent.CODEX
    ),
    preserveExecutors: [agent.effectiveExecutor],
    requiredCapabilities: [AgentProviderCapability.INITIAL_RUN],
  });
  const agentReady =
    !!agent.executorConfig &&
    providerOptions.some(
      (p) => p.executor === agent.effectiveExecutor && p.enabled
    ) &&
    (!agent.executorConfig.execution_mode ||
      agent.executorConfig.execution_mode === ExecutionMode.code) &&
    agent.executorConfig.permission_policy !== PermissionPolicy.PLAN;
  const queryKey = ['integrations', projectId];
  const repos = useQuery({
    queryKey: ['integration-repos', projectId],
    queryFn: () => integrationApi.repositories(projectId),
    enabled: open,
  });
  const wiki = useQuery({
    queryKey: ['repository-wiki-enabled', repositoryId],
    queryFn: () =>
      readUtility<RepositoryMemoryState>(`/api/repos/${repositoryId}/memory`),
    enabled: open && !!repositoryId,
    staleTime: 30000,
  });
  const branches = useQuery({
    queryKey: ['integration-branches', repositoryId],
    queryFn: () => repoApi.getBranches(repositoryId),
    enabled: open && !!repositoryId,
  });
  const activities = useQuery({
    queryKey: ['integration-activities', repositoryId],
    queryFn: () => integrationApi.activities(repositoryId),
    enabled: open && !!repositoryId,
    refetchInterval: open ? 10000 : false,
  });
  const workspaceSelection = useProjectViewStore((s) => s.integrationSelection);
  const clearWorkspaceSelection = useProjectViewStore(
    (s) => s.clearIntegrationSelection
  );
  useEffect(() => {
    if (workspaceSelection?.projectId !== projectId) return;
    setRepositoryId(workspaceSelection.repositoryId);
    if (!activities.data || repositoryId !== workspaceSelection.repositoryId)
      return;
    const activity = activities.data.find(
      (a) => a.workspace_id === workspaceSelection.workspaceId
    );
    if (activity?.current_issue_id && activity.target_branch) {
      pendingRequest.current = null;
      setError(null);
      setErrorDetail(null);
      setTarget(activity.target_branch);
      // A Workspace shortcut does not confirm reuse of a pre-Wiki candidate.
      const head =
        activity.integration_code_commit === undefined
          ? activity.observed_head_oid
          : null;
      setSelected({
        [activity.current_issue_id]: {
          card_id: activity.current_issue_id,
          workspace_id: head ? activity.workspace_id : '',
          expected_commit: head ?? '',
        },
      });
      clearWorkspaceSelection();
    }
  }, [
    workspaceSelection,
    projectId,
    repositoryId,
    activities.data,
    clearWorkspaceSelection,
  ]);
  const runs = useQuery({
    queryKey,
    queryFn: () => integrationApi.list(projectId),
    enabled: open,
    refetchInterval: open ? 5000 : false,
  });
  const refresh = () => client.invalidateQueries({ queryKey });
  const create = useMutation({
    mutationFn: integrationApi.create,
    onSuccess: () => {
      pendingRequest.current = null;
      setSelected({});
      setError(null);
      setErrorDetail(null);
      void refresh();
    },
    onError: (error) => {
      setErrorDetail(error instanceof Error ? error.message : String(error));
      setError('operation');
    },
  });
  const action = useMutation({
    mutationFn: ({ id, recover }: { id: string; recover: boolean }) =>
      recover ? integrationApi.recover(id) : integrationApi.cancel(id),
    onSuccess: () => {
      setError(null);
      setErrorDetail(null);
      void refresh();
    },
    onError: (error) => {
      setErrorDetail(error instanceof Error ? error.message : String(error));
      setError('operation');
    },
  });
  const resetRequest = () => {
    pendingRequest.current = null;
    setError(null);
    setErrorDetail(null);
  };
  const start = () => {
    const request = pendingRequest.current ?? {
      request_id: crypto.randomUUID(),
      project_id: projectId,
      repository_id: repositoryId,
      target_branch: target,
      selections: Object.values(selected),
      executor_config: agent.executorConfig,
      validation_mode: validationMode,
      instructions,
    };
    pendingRequest.current = request;
    create.mutate(request);
  };
  const validSelection = integrationSelectionIsCurrent(
    Object.values(selected),
    activities.data ?? [],
    target
  );
  const dataError =
    error === 'preference'
      ? t('integrationPanel.saveError')
      : error === 'operation'
        ? t('integrationPanel.operationUnconfirmed')
        : repos.error || branches.error || activities.error || runs.error
          ? t('integrationPanel.loadError')
          : null;

  return (
    <>
      <Dialog
        open={open}
        onOpenChange={(value) => {
          setOpen(value);
          if (!value) {
            onClearFocus();
            setRequestedProject(null);
            clearWorkspaceSelection();
          }
        }}
      >
        <DialogContent className="max-w-4xl max-h-[90vh] flex flex-col overflow-hidden bg-primary text-normal">
          <DialogHeader>
            <DialogTitle>{t('integrationPanel.title')}</DialogTitle>
            <DialogDescription>
              {t('integrationPanel.description')}{' '}
              {t('integrationPanel.combinedCandidate')}
            </DialogDescription>
          </DialogHeader>
          <div className="overflow-y-auto space-y-base min-h-0">
            {dataError && (
              <p role="alert" className="text-error whitespace-pre-wrap">
                {dataError}{' '}
                {error
                  ? errorDetail
                  : (
                      repos.error ??
                      branches.error ??
                      activities.error ??
                      runs.error
                    )?.message}
              </p>
            )}
            <p className="text-low">{t('integrationPanel.help')}</p>
            <div className="flex flex-col gap-base sm:flex-row">
              <label className="min-w-0 sm:flex-1">
                {t('integrationPanel.repository')}
                <select
                  aria-label={t('integrationPanel.repositoryLabel')}
                  className="block w-full bg-secondary border p-half"
                  value={repositoryId}
                  disabled={create.isPending}
                  onChange={(e) => {
                    setRepositoryId(e.target.value);
                    setTarget('');
                    setSelected({});
                    resetRequest();
                  }}
                >
                  <option value="">
                    {t('integrationPanel.selectRepository')}
                  </option>
                  {repos.data?.map((repo) => (
                    <option key={repo.id} value={repo.id}>
                      {repo.display_name}
                    </option>
                  ))}
                </select>
              </label>
              <label className="min-w-0 sm:flex-1">
                {t('integrationPanel.branch')}
                <select
                  aria-label={t('integrationPanel.branchLabel')}
                  className="block w-full bg-secondary border p-half"
                  value={target}
                  disabled={create.isPending}
                  onChange={(e) => {
                    setTarget(e.target.value);
                    setSelected({});
                    resetRequest();
                  }}
                >
                  <option value="">{t('integrationPanel.selectBranch')}</option>
                  {branches.data
                    ?.filter((b) => !b.is_remote)
                    .map((branch) => (
                      <option key={branch.name} value={branch.name}>
                        {branch.name}
                      </option>
                    ))}
                </select>
              </label>
            </div>
            <fieldset
              disabled={create.isPending}
              className="flex gap-base items-center"
            >
              <label>
                {t('integrationPanel.agent')}
                <select
                  aria-label={t('integrationPanel.agent')}
                  className="block bg-secondary border p-half"
                  value={agent.effectiveExecutor ?? ''}
                  onChange={(e) => {
                    const option = providerOptions.find(
                      (p) => p.executor === e.target.value
                    );
                    if (option?.enabled) agent.setExecutor(option.executor);
                    resetRequest();
                  }}
                >
                  <option value="">{t('integrationPanel.selectAgent')}</option>
                  {providerOptions.map((option) => (
                    <option
                      key={option.executor}
                      value={option.executor}
                      disabled={!option.enabled}
                    >
                      {option.executor}
                    </option>
                  ))}
                </select>
              </label>
              <ModelSelectorContainer
                agent={agent.effectiveExecutor}
                workspaceId={undefined}
                onAdvancedSettings={() =>
                  SettingsDialog.show({ initialSection: 'agents' })
                }
                presets={agent.variantOptions}
                selectedPreset={agent.selectedVariant}
                onPresetSelect={(value) => {
                  agent.setVariant(value);
                  resetRequest();
                }}
                onOverrideChange={(value) => {
                  agent.setOverrides(value);
                  resetRequest();
                }}
                executorConfig={agent.executorConfig}
                presetOptions={agent.presetOptions}
              />
              {!agentReady && (
                <span className="text-low">
                  {t('integrationPanel.agentHelp')}
                </span>
              )}
            </fieldset>
            <fieldset disabled={create.isPending} className="space-y-half">
              <legend>{t('integrationPanel.cards')}</legend>
              {issues.map((issue) => {
                const candidates =
                  activities.data?.filter(
                    (a) =>
                      a.current_issue_id === issue.id &&
                      a.target_branch === target
                  ) ?? [];
                if (!candidates.length) return null;
                const selection = selected[issue.id];
                const changed =
                  !!selection?.expected_commit &&
                  !integrationSelectionIsCurrent([selection], candidates);
                const selectedSource = candidates.find(
                  (a) => a.workspace_id === selection?.workspace_id
                );
                return (
                  <div
                    key={issue.id}
                    className="border p-half flex flex-col gap-base sm:flex-row sm:flex-wrap sm:items-center"
                  >
                    <label className="sm:flex-1">
                      <input
                        type="checkbox"
                        checked={issue.id in selected}
                        onChange={(e) => {
                          setSelected((old) => {
                            const next = { ...old };
                            if (e.target.checked)
                              next[issue.id] = {
                                card_id: issue.id,
                                workspace_id: '',
                                expected_commit: '',
                              };
                            else delete next[issue.id];
                            return next;
                          });
                          resetRequest();
                        }}
                      />{' '}
                      {issue.simple_id}: {issue.title}
                    </label>
                    <select
                      aria-label={t('integrationPanel.adopted', {
                        title: issue.title,
                      })}
                      className="w-full bg-secondary border p-half sm:w-auto sm:max-w-[55%]"
                      disabled={!(issue.id in selected)}
                      value={changed ? '' : (selection?.workspace_id ?? '')}
                      onChange={(e) => {
                        const source = candidates.find(
                          (a) => a.workspace_id === e.target.value
                        );
                        setSelected((old) => ({
                          ...old,
                          [issue.id]: {
                            card_id: issue.id,
                            workspace_id: source?.workspace_id ?? '',
                            expected_commit: source
                              ? (integrationSelectionCommit(source) ?? '')
                              : '',
                          },
                        }));
                        resetRequest();
                      }}
                    >
                      <option value="">
                        {t('integrationPanel.selectWorkspace')}
                      </option>
                      {candidates.map((ws) => (
                        <option
                          key={ws.workspace_id}
                          value={ws.workspace_id}
                          disabled={!integrationSelectionCommit(ws)}
                        >
                          {ws.name ?? ws.branch} ·{' '}
                          {ws.integration_code_commit === undefined
                            ? (ws.observed_head_oid?.slice(0, 10) ??
                              t('integrationPanel.unknownHead'))
                            : ws.integration_code_commit
                              ? t('integrationPanel.preWikiCode', {
                                  commit: ws.integration_code_commit.slice(
                                    0,
                                    10
                                  ),
                                })
                              : t('integrationPanel.preWikiUnavailable')}
                          {Number(ws.active_agent_runs) ||
                          Number(ws.active_scripts)
                            ? t('integrationPanel.busy')
                            : ''}
                        </option>
                      ))}
                    </select>
                    {changed ? (
                      <span className="sm:basis-full text-error">
                        {t('integrationPanel.selectionChanged')}
                      </span>
                    ) : selectedSource?.integration_code_commit ? (
                      <p className="sm:basis-full break-all">
                        {t('integrationPanel.preWikiCode', {
                          commit: selection.expected_commit,
                        })}
                      </p>
                    ) : null}
                  </div>
                );
              })}
            </fieldset>
            <label className="flex flex-col gap-half">
              {t('integrationFacts.instructions')}
              <textarea
                value={instructions}
                onChange={(event) => {
                  setInstructions(event.target.value);
                  resetRequest();
                }}
                className="rounded border border-border bg-primary p-base"
              />
            </label>
            <ol
              className="space-y-half"
              aria-label={t('integrationPanel.order')}
            >
              {Object.values(selected).map((selection, index, ordered) => (
                <li
                  key={selection.card_id}
                  className="flex items-center gap-half"
                >
                  <span>
                    {index + 1}.{' '}
                    {
                      issues.find((issue) => issue.id === selection.card_id)
                        ?.title
                    }
                  </span>
                  {[
                    [-1, '↑'],
                    [1, '↓'],
                  ].map(([offset, label]) => (
                    <Button
                      key={label}
                      size="sm"
                      variant="outline"
                      aria-label={t(
                        Number(offset) < 0
                          ? 'integrationPanel.moveUp'
                          : 'integrationPanel.moveDown',
                        { card: selection.card_id }
                      )}
                      disabled={
                        create.isPending ||
                        index + Number(offset) < 0 ||
                        index + Number(offset) >= ordered.length
                      }
                      onClick={() => {
                        const next = [...ordered];
                        const to = index + Number(offset);
                        [next[index], next[to]] = [next[to], next[index]];
                        setSelected(
                          Object.fromEntries(
                            next.map((item) => [item.card_id, item])
                          )
                        );
                        resetRequest();
                      }}
                    >
                      {label}
                    </Button>
                  ))}
                </li>
              ))}
            </ol>
            <label>
              {t('integrationPanel.validationPolicy')}
              <select
                className="block w-full bg-secondary border p-half"
                value={validationMode ?? 'auto'}
                disabled={create.isPending || preference.isPending || !config}
                onChange={(e) => {
                  preference.mutate(
                    e.target.value as IntegrationValidationMode
                  );
                  resetRequest();
                }}
              >
                <option value="auto">{t('integrationPanel.auto')}</option>
                <option value="skip">{t('integrationPanel.skip')}</option>
                <option value="full">{t('integrationPanel.full')}</option>
              </select>
            </label>
            <p className="text-low">{t('integrationPanel.validationHelp')}</p>
            <p>
              {t('settings:repositoryMemory.mode')}:{' '}
              {wiki.data && !wiki.isError
                ? t(
                    `settings:repositoryMemory.modes.${wiki.data.documentation_mode}.label`
                  )
                : t('integrationPanel.wikiUnknown')}
            </p>
            <Button
              onClick={start}
              disabled={
                !repositoryId ||
                !target ||
                !validSelection ||
                !agentReady ||
                preference.isPending ||
                preference.isError ||
                create.isPending
              }
            >
              {create.isPending
                ? t('integrationPanel.reserving')
                : t('integrationPanel.start')}
            </Button>
            <h3 className="text-lg">{t('integrationPanel.runs')}</h3>
            {[...(runs.data ?? [])]
              .sort(
                (a, b) =>
                  Number(b.id === focusedRunId) - Number(a.id === focusedRunId)
              )
              .map((run) => (
                <section
                  key={run.id}
                  className="border bg-panel p-base space-y-half"
                  aria-label={`${t('integrationPanel.title')} ${run.id}`}
                >
                  <div className="flex flex-wrap items-center gap-base">
                    <strong>{integrationStatusLabel(run.status, t)}</strong>
                    <code>{run.target_ref}</code>
                    <span className="text-low" title={run.created_at}>
                      {formatUtcDateTime(
                        run.created_at,
                        i18n.resolvedLanguage || i18n.language
                      )}
                    </span>
                  </div>
                  <p className="text-low break-all">
                    {t('integrationPanel.runIdentity', { id: run.id })}
                  </p>
                  {run.error && (
                    <p role="alert" className="text-error whitespace-pre-wrap">
                      {t('integrationPanel.runError')}
                    </p>
                  )}
                  {run.payload.stop && (
                    <p>
                      {run.payload.stop.category === 'target_changed'
                        ? t('integrationPanel.stopTargetChanged')
                        : run.payload.stop.category === 'unpublished'
                          ? t('integrationPanel.stopReview')
                          : t('integrationPanel.stopUnknown')}
                    </p>
                  )}
                  <IntegrationDiagnostics id={run.id} />
                  <details>
                    <summary>{t('integrationPanel.candidateDetails')}</summary>
                    <p className="break-all">
                      {t('integrationPanel.baseCommit')}:{' '}
                      {run.payload.base_commit ?? t('integrationPanel.waiting')}
                    </p>
                    <IntegrationCandidateCommits payload={run.payload} />
                    {!run.payload.published && (
                      <p className="break-all">
                        {t('integrationPanel.resultCommit')}:{' '}
                        {run.payload.result_commit ??
                          t('integrationPanel.notPrepared')}
                      </p>
                    )}
                  </details>
                  <p>
                    Git:{' '}
                    {run.payload.published
                      ? t('integrationPanel.published')
                      : run.payload.publication_intent
                        ? t('integrationPanel.reconciling')
                        : t('integrationPanel.notPublished')}{' '}
                    · Wiki: {integrationWikiLabel(run.payload, t)}
                  </p>
                  {run.payload.published && (
                    <p className="break-all">
                      {t('integrationFacts.published')}:{' '}
                      <code>{run.payload.result_commit}</code>
                    </p>
                  )}
                  {run.payload.stop && (
                    <div role="status" className="space-y-base">
                      <p>{run.error}</p>
                      <p>{run.payload.stop.next_action}</p>
                    </div>
                  )}
                  {(run.error || run.payload.stop) && (
                    <details>
                      <summary>{t('integrationPanel.originalDetails')}</summary>
                      <p>
                        <code>{run.status}</code>
                      </p>
                      {run.error && (
                        <pre className="whitespace-pre-wrap break-all">
                          {run.error}
                        </pre>
                      )}
                      {run.payload.stop && (
                        <pre className="whitespace-pre-wrap break-all">
                          {run.payload.stop.stage}
                          {'\n'}
                          {run.payload.stop.category}
                          {'\n'}
                          {run.payload.stop.next_action}
                        </pre>
                      )}
                    </details>
                  )}
                  <ul>
                    {run.payload.sources.map((source) => (
                      <li key={source.selection.card_id}>
                        {source.title}: {source.commit.slice(0, 10)} ·{' '}
                        {integrationDoneLabel(
                          run.status,
                          run.payload.published,
                          source.done_result,
                          t
                        )}
                      </li>
                    ))}
                  </ul>
                  <div className="flex gap-base">
                    {run.workspace_id && (
                      <Button
                        size="sm"
                        variant="outline"
                        onClick={() => {
                          setOpen(false);
                          navigation.goToWorkspace(run.workspace_id!);
                        }}
                      >
                        {t('integrationPanel.openWorkspace')}
                      </Button>
                    )}
                    {integrationCanCancel(
                      run.status,
                      run.payload.publication_intent
                    ) && (
                      <Button
                        size="sm"
                        variant="outline"
                        disabled={action.isPending || run.cancel_requested}
                        onClick={() =>
                          action.mutate({ id: run.id, recover: false })
                        }
                      >
                        {run.cancel_requested
                          ? t('integrationPanel.stopping')
                          : t('integrationPanel.cancel')}
                      </Button>
                    )}
                    {integrationCanRecover(run.status) && (
                      <Button
                        size="sm"
                        variant="outline"
                        disabled={action.isPending}
                        onClick={() =>
                          action.mutate({ id: run.id, recover: true })
                        }
                      >
                        {t('integrationPanel.reconcile')}
                      </Button>
                    )}
                  </div>
                </section>
              ))}
            {!runs.data?.length && (
              <p className="text-low">{t('integrationPanel.noRuns')}</p>
            )}
          </div>
        </DialogContent>
      </Dialog>
    </>
  );
}

function IntegrationDiagnostics({ id }: { id: string }) {
  const { t } = useTranslation('common');
  const [open, setOpen] = useState(false);
  const query = useQuery({
    queryKey: ['integration-inspect', id],
    queryFn: () => integrationApi.inspect(id),
    enabled: open,
    refetchInterval: open ? 5000 : false,
  });
  return (
    <details onToggle={(event) => setOpen(event.currentTarget.open)}>
      <summary>{t('integrationPanel.diagnostics')}</summary>
      {query.error ? (
        <p role="alert">{String(query.error)}</p>
      ) : (
        <pre className="whitespace-pre-wrap break-all">
          {JSON.stringify(query.data, null, 2)}
        </pre>
      )}
    </details>
  );
}
