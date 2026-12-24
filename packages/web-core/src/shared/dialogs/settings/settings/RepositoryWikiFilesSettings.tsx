import { useEffect, useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { useTranslation } from 'react-i18next';
import type { Repo } from 'shared/types';
import type { MachineClient } from '@/shared/lib/machineClient';
import { PrimaryButton } from '@vibe/ui/components/PrimaryButton';
import { SettingsField, SettingsInput } from './SettingsComponents';

export function RepositoryWikiFilesSettings({
  repo,
  client,
  disabled,
  active,
  wikiExists,
  wikiSettings,
  branch,
  projectId,
  onLockBranch,
  refresh,
}: {
  repo: Repo;
  client: MachineClient;
  disabled: boolean;
  active: boolean;
  wikiExists: boolean;
  wikiSettings: boolean;
  branch: string;
  projectId?: string;
  onLockBranch: (branch: string | null) => void;
  refresh: () => Promise<unknown>;
}) {
  const { t } = useTranslation('settings');
  const queryClient = useQueryClient();
  const key = [
    ...client.queryScopeKey,
    'repository-wiki-files',
    repo.id,
    branch,
  ];
  const query = useQuery({
    queryKey: key,
    queryFn: () => client.getRepositoryWikiFiles(repo.id),
    staleTime: Infinity,
    refetchOnWindowFocus: false,
  });
  const [draft, setDraft] = useState<string | null>(null);
  const [editing, setEditing] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [confirmation, setConfirmation] = useState('');
  const data = query.data;
  const file = data?.files.find((entry) => entry.path === '.openwikiignore');
  const value = draft ?? file?.content ?? '';
  const dirty = draft !== null && draft !== file?.content;
  useEffect(() => {
    onLockBranch(dirty || busy ? branch : null);
  }, [dirty, busy, branch, onLockBranch]);
  const blocked =
    disabled ||
    busy ||
    active ||
    !data ||
    data.branch !== branch ||
    query.isError;
  const canRebuild = !blocked && !dirty && wikiSettings;
  const canDelete =
    !blocked && !dirty && confirmation === `${repo.name}/openwiki`;
  const perform = async (action: 'save' | 'delete' | 'rebuild') => {
    if (blocked || !data) return;
    if (action === 'delete' && !canDelete) return;
    if (action === 'rebuild' && !canRebuild) return;
    setBusy(true);
    setError(null);
    try {
      const target = { branch: data.branch, source: data.source, confirmation };
      if (action === 'save') {
        if (!file) return;
        const saved = await client.saveRepositoryWikiFile(repo.id, {
          branch: data.branch,
          source: data.source,
          path: file.path,
          content: value,
        });
        queryClient.setQueryData(key, saved);
        setDraft(null);
      } else if (action === 'delete') {
        await client.deleteRepositoryWiki(repo.id, target);
        setConfirmation('');
        await query.refetch();
      } else if (action === 'rebuild') {
        await client.rebuildRepositoryWiki(repo.id, {
          branch: data.branch,
          source: data.source,
          ...(projectId ? { project_id: projectId } : {}),
        });
      }
      await refresh();
    } catch (reason) {
      setError(reason instanceof Error ? reason.message : String(reason));
      await refresh();
    } finally {
      setBusy(false);
    }
  };
  return (
    <div className="space-y-double border-t border-border pt-double">
      <p className="text-sm text-normal">
        {t('repositoryDocumentation.files.target', {
          repository: repo.name,
          branch: data?.branch ?? '',
        })}
      </p>
      {(wikiSettings || dirty) && (
        <>
          <p className="text-sm text-low">
            {t('repositoryDocumentation.files.saveHint')}
          </p>
          {file && (
            <div className="space-y-base">
              <SettingsField
                label={file.path}
                htmlFor={`wiki-file-${file.path}`}
                description={
                  file.exists
                    ? t('repositoryDocumentation.files.existing')
                    : t('repositoryDocumentation.files.defaultValue')
                }
              >
                <textarea
                  id={`wiki-file-${file.path}`}
                  aria-label={file.path}
                  value={value}
                  readOnly={!editing || blocked}
                  onChange={(event) =>
                    setDraft(
                      event.target.value === file.content
                        ? null
                        : event.target.value
                    )
                  }
                  rows={5}
                  className="w-full rounded border border-border bg-primary p-base font-ibm-plex-mono text-sm text-normal focus:outline-none focus:ring-1 focus:ring-brand"
                />
              </SettingsField>
              <div className="flex flex-wrap gap-base">
                <PrimaryButton
                  value={t('repositoryDocumentation.files.edit')}
                  variant="tertiary"
                  disabled={blocked || editing}
                  onClick={() => setEditing(true)}
                />
                <PrimaryButton
                  value={t('repositoryDocumentation.files.reset')}
                  variant="tertiary"
                  disabled={blocked}
                  onClick={() => {
                    setEditing(true);
                    setDraft(
                      file.default_content === file.content
                        ? null
                        : file.default_content
                    );
                  }}
                />
                <PrimaryButton
                  value={t('repositoryDocumentation.save')}
                  disabled={blocked || (!dirty && file.exists)}
                  onClick={() => void perform('save')}
                />
                {dirty && (
                  <PrimaryButton
                    value={t('common:buttons.discard')}
                    variant="tertiary"
                    disabled={busy}
                    onClick={() => {
                      setDraft(null);
                      setEditing(false);
                    }}
                  />
                )}
              </div>
            </div>
          )}
          <p className="text-sm text-low">
            {t('repositoryDocumentation.files.ignoreHint')}
          </p>
        </>
      )}
      {(query.error || error) && (
        <p role="alert" className="whitespace-pre-wrap text-sm text-error">
          {t('repositoryDocumentation.operationUnconfirmed')}{' '}
          {error ?? query.error?.message}
        </p>
      )}
      {wikiExists && (
        <div className="space-y-double border-t border-error pt-double">
          <h4 className="text-base font-medium text-error">
            {t('repositoryDocumentation.files.danger')}
          </h4>
          {wikiSettings && (
            <div className="space-y-base">
              <p className="text-sm text-normal">
                {t('repositoryDocumentation.files.rebuildHint')}
              </p>
              <PrimaryButton
                value={t('repositoryDocumentation.files.rebuild')}
                disabled={!canRebuild}
                onClick={() => void perform('rebuild')}
              />
            </div>
          )}
          <div className="space-y-base">
            <p className="text-sm text-normal">
              {t('repositoryDocumentation.files.deleteHint', {
                repository: repo.name,
                branch: data?.branch ?? '',
              })}
            </p>
            <SettingsField
              label={t('repositoryDocumentation.files.confirm', {
                target: `${repo.name}/openwiki`,
              })}
              htmlFor={`wiki-delete-${repo.id}`}
            >
              <SettingsInput
                id={`wiki-delete-${repo.id}`}
                value={confirmation}
                onChange={setConfirmation}
                disabled={blocked}
              />
            </SettingsField>
            <PrimaryButton
              value={t('repositoryDocumentation.files.delete')}
              className={
                canDelete
                  ? 'bg-error text-on-error hover:bg-error/90'
                  : undefined
              }
              disabled={!canDelete}
              onClick={() => void perform('delete')}
            />
          </div>
        </div>
      )}
    </div>
  );
}
