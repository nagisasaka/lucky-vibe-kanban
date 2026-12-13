import { WikiQualityWarnings } from '@/features/wiki/ui/WikiQualityWarnings';
import { useTranslation } from 'react-i18next';
import { useEffect, useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import type {
  DocumentationMode,
  Repo,
  RepositoryWikiStatus,
} from 'shared/types';
import type { MachineClient } from '@/shared/lib/machineClient';
import { RepositoryWikiFilesSettings } from './RepositoryWikiFilesSettings';
import { PrimaryButton } from '@vibe/ui/components/PrimaryButton';
import {
  SettingsCard,
  SettingsField,
  SettingsInput,
  SettingsSelect,
} from './SettingsComponents';

export function RepositoryMemorySettings({
  repo,
  client,
  projectId,
}: {
  repo: Repo;
  projectId?: string;
  client: MachineClient;
}) {
  const { t } = useTranslation('settings');
  const queryClient = useQueryClient();
  const statuses: Record<RepositoryWikiStatus, string> = {
    disabled: t('repositoryMemory.status.disabled'),
    uninitialized: t('repositoryMemory.status.uninitialized'),
    initializing: t('repositoryMemory.status.initializing'),
    available: t('repositoryMemory.status.available'),
    unconfirmed: t('repositoryMemory.status.unconfirmed'),
    reconciling: t('repositoryMemory.status.reconciling'),
    error: t('repositoryMemory.status.error'),
  };
  const checkpointMessage = (message: string) => {
    const identities =
      /^Workspace ([0-9a-f-]{36}) \/ run ([0-9a-f-]{36}):/i.exec(message);
    return identities
      ? t('repositoryMemory.checkpointIdentified', {
          workspace: identities[1],
          run: identities[2],
        })
      : t('repositoryMemory.checkpoint');
  };
  const query = useQuery({
    queryKey: [...client.queryScopeKey, 'repository-memory', repo.id],
    queryFn: () => client.getRepositoryMemory(repo.id),
    refetchInterval: 15000,
  });
  const [mode, setMode] = useState<DocumentationMode>(
    query.data?.documentation_mode ?? 'disabled'
  );
  const openwiki = mode === 'openwiki';
  const [branch, setBranch] = useState(
    query.data?.target_branch ?? repo.default_target_branch ?? 'main'
  );
  const [language, setLanguage] = useState(query.data?.output_language ?? 'en');
  const [busy, setBusy] = useState(false);
  // Keep a pending edit on its original branch across settings refetches.
  const [lockedBranch, setLockedBranch] = useState<string | null>(null);
  const filesDirty = lockedBranch !== null;
  const [error, setError] = useState<string | null>(null);
  const [scope, setScope] = useState<'current' | 'since'>('current');
  const [fromCommit, setFromCommit] = useState('');
  const state = query.data;
  const savedMode = state?.documentation_mode;
  const savedBranch = state?.target_branch;
  const savedLanguage = state?.output_language;
  const fileBranch = lockedBranch ?? savedBranch;
  const wikiSettings = openwiki && savedMode === 'openwiki';
  useEffect(() => {
    if (savedMode !== undefined && savedLanguage !== undefined) {
      setMode(savedMode);
      setBranch(savedBranch ?? repo.default_target_branch ?? 'main');
      setLanguage(savedLanguage);
    }
  }, [
    savedMode,
    savedBranch,
    savedLanguage,
    repo.id,
    repo.default_target_branch,
  ]);

  const active =
    state?.status !== 'unconfirmed' &&
    (state?.active_run_id != null ||
      state?.active_source_commit != null ||
      state?.file_operation != null);
  const unsaved =
    state != null &&
    (mode !== state.documentation_mode ||
      (openwiki &&
        (branch !==
          (state.target_branch ?? repo.default_target_branch ?? 'main') ||
          language !== state.output_language)));
  const needsCommit = state?.wiki_exists && scope === 'since';
  const invalidCommit =
    needsCommit && !/^[a-fA-F0-9]{4,40}$/.test(fromCommit.trim());
  const cannotStart =
    busy ||
    active ||
    state?.documentation_mode !== 'openwiki' ||
    unsaved ||
    filesDirty ||
    query.isError ||
    invalidCommit;
  const perform = async (sync: boolean) => {
    // Sync uses the server's saved branch, not the draft displayed in this form.
    if (sync && cannotStart) return;
    setBusy(true);
    setError(null);
    try {
      if (sync)
        await client.syncRepositoryMemory(repo.id, {
          ...(projectId ? { project_id: projectId } : {}),
          from_commit: needsCommit ? fromCommit.trim() : null,
          ...(!state?.wiki_exists ? { initialize: true } : {}),
        });
      else {
        await client.configureRepositoryMemory(repo.id, {
          documentation_mode: mode,
          ...(openwiki
            ? { target_branch: branch, output_language: language }
            : {}),
        });
        void queryClient.invalidateQueries({
          queryKey: ['repository-wiki-enabled', repo.id],
        });
        void queryClient.invalidateQueries({
          queryKey: ['project-main-utilities'],
        });
      }
      await query.refetch();
    } catch (error) {
      setError(error instanceof Error ? error.message : String(error));
      await query.refetch();
    } finally {
      setBusy(false);
    }
  };
  return (
    <SettingsCard
      title={t('repositoryMemory.title')}
      description={t('repositoryMemory.description')}
    >
      <SettingsField
        label={t('repositoryMemory.mode')}
        htmlFor={`documentation-mode-${repo.id}`}
        description={t(`repositoryMemory.modes.${mode}.description`)}
      >
        <SettingsSelect<DocumentationMode>
          id={`documentation-mode-${repo.id}`}
          value={mode}
          onChange={setMode}
          disabled={busy || active || filesDirty || !state}
          options={[
            {
              value: 'disabled',
              label: t('repositoryMemory.modes.disabled.label'),
            },
            {
              value: 'openwiki',
              label: t('repositoryMemory.modes.openwiki.label'),
            },
            {
              value: 'general',
              label: t('repositoryMemory.modes.general.label'),
            },
          ]}
        />
      </SettingsField>
      {openwiki && (
        <>
          <p className="text-sm text-normal" role="status">
            {t('repositoryMemory.state', {
              status: state
                ? statuses[state.status]
                : t('repositoryMemory.loading'),
            })}
          </p>
          <SettingsField
            label={t('repositoryMemory.targetBranch')}
            htmlFor={`openwiki-branch-${repo.id}`}
          >
            <SettingsInput
              id={`openwiki-branch-${repo.id}`}
              value={branch}
              onChange={setBranch}
              disabled={busy || active || filesDirty}
            />
          </SettingsField>
          <SettingsField
            label={t('repositoryMemory.outputLanguage')}
            htmlFor={`openwiki-language-${repo.id}`}
          >
            <SettingsInput
              id={`openwiki-language-${repo.id}`}
              value={language}
              onChange={setLanguage}
              placeholder="en, ja, fr, zh-Hans"
              disabled={busy || active || filesDirty}
            />
          </SettingsField>
          {state?.wiki_exists && (
            <>
              <p className="text-sm text-low">
                {t('repositoryMemory.existingWiki', {
                  branch: state.target_branch,
                })}
              </p>
              <SettingsField
                label={t('repositoryMemory.scope')}
                htmlFor={`openwiki-scope-${repo.id}`}
              >
                <SettingsSelect
                  id={`openwiki-scope-${repo.id}`}
                  value={scope}
                  onChange={setScope}
                  disabled={busy || active || filesDirty}
                  options={[
                    {
                      value: 'current',
                      label: t('repositoryMemory.compareCurrent', {
                        branch:
                          state.target_branch ?? t('repositoryMemory.branch'),
                      }),
                    },
                    {
                      value: 'since',
                      label: t('repositoryMemory.sinceCommit'),
                    },
                  ]}
                />
              </SettingsField>
              {needsCommit && (
                <SettingsField
                  label={t('repositoryMemory.startingCommit')}
                  htmlFor={`openwiki-commit-${repo.id}`}
                  description={t('repositoryMemory.startingCommitHint')}
                  error={
                    invalidCommit ? t('repositoryMemory.invalidCommit') : null
                  }
                >
                  <SettingsInput
                    id={`openwiki-commit-${repo.id}`}
                    error={Boolean(invalidCommit)}
                    value={fromCommit}
                    onChange={setFromCommit}
                    placeholder={t('repositoryMemory.commitPlaceholder')}
                    disabled={busy || active || filesDirty}
                  />
                </SettingsField>
              )}
            </>
          )}
        </>
      )}
      <div className="flex flex-wrap gap-base">
        <PrimaryButton
          value={t('repositoryMemory.save')}
          disabled={busy || active || filesDirty || !state}
          onClick={() => void perform(false)}
        />
        {openwiki && (
          <PrimaryButton
            value={
              state?.wiki_exists
                ? t('repositoryMemory.sync')
                : t('repositoryMemory.initialize')
            }
            disabled={cannotStart}
            onClick={() => void perform(true)}
          />
        )}
      </div>
      {fileBranch && (wikiSettings || filesDirty || state?.wiki_exists) && (
        <RepositoryWikiFilesSettings
          key={`${repo.id}/${fileBranch}`}
          repo={repo}
          client={client}
          disabled={busy || unsaved || !state || fileBranch !== savedBranch}
          active={active}
          wikiExists={state?.wiki_exists ?? false}
          wikiSettings={wikiSettings}
          branch={fileBranch}
          projectId={projectId}
          onLockBranch={setLockedBranch}
          refresh={() => query.refetch()}
        />
      )}
      {unsaved && openwiki && (
        <p className="text-sm text-low" role="status">
          {t('repositoryMemory.unsaved')}
        </p>
      )}
      <WikiQualityWarnings warnings={state?.quality_warnings} />
      {state?.unverified_before && (
        <p className="break-all text-sm text-low" role="status">
          {t('repositoryMemory.unverifiedBefore', {
            commit: state.unverified_before,
          })}
        </p>
      )}
      {state?.maintenance_workspace_id && (
        <a
          className="block break-all text-sm text-brand underline"
          href={`${client.target.apiHostId ? `/hosts/${client.target.apiHostId}` : ''}/workspaces/${state.maintenance_workspace_id}${state.maintenance_session_id ? `?session_id=${encodeURIComponent(state.maintenance_session_id)}` : ''}`}
        >
          {t('repositoryMemory.workspace', {
            id: state.maintenance_workspace_id,
          })}
        </a>
      )}
      {(error || query.error || state?.error) && (
        <p className="whitespace-pre-wrap text-sm text-error" role="alert">
          {error
            ? t('repositoryMemory.operationUnconfirmed')
            : query.error
              ? t('repositoryMemory.loadFailed')
              : t('repositoryMemory.maintenanceError')}{' '}
          {error ?? query.error?.message ?? state?.error}
        </p>
      )}
      {state?.coding_errors?.map((message) => (
        <p
          key={message}
          className="whitespace-pre-wrap text-sm text-error"
          role="alert"
        >
          {checkpointMessage(message)} {message}
        </p>
      ))}
      {state?.status === 'error' && (
        <p className="text-sm text-low">{t('repositoryMemory.errorHint')}</p>
      )}
    </SettingsCard>
  );
}
