import { useState } from 'react';
import { useTranslation } from 'react-i18next';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { Button } from '@vibe/ui/components/Button';
import type { GitIdentity } from 'shared/types';
import type { MachineClient } from '@/shared/lib/machineClient';
import { SettingsCard, SettingsInput } from './SettingsComponents';

export function GitIdentitySettings({
  repoId,
  client,
}: {
  repoId: string;
  client: Pick<
    MachineClient,
    'queryScopeKey' | 'getGitIdentity' | 'saveGitIdentity'
  >;
}) {
  const { t } = useTranslation('settings');
  const queryClient = useQueryClient();
  const queryKey = [...client.queryScopeKey, 'git-identity', repoId];
  const query = useQuery({
    queryKey,
    queryFn: () => client.getGitIdentity(repoId),
  });
  const [draft, setDraft] = useState<GitIdentity | null>(null);
  const save = useMutation({
    mutationFn: (identity: GitIdentity) =>
      client.saveGitIdentity(repoId, identity),
    onSuccess: (saved) => {
      queryClient.setQueryData(queryKey, saved);
      setDraft(null);
    },
  });
  const value = draft ?? query.data;
  return (
    <SettingsCard
      title={t('gitIdentity.title')}
      description={t('gitIdentity.description')}
    >
      {query.isPending && <p>{t('common:states.loading')}</p>}
      {value && (
        <>
          {(['name', 'email'] as const).map((field) => (
            <label key={field} className="block text-sm text-normal">
              {field === 'name'
                ? t('gitIdentity.name')
                : t('gitIdentity.email')}
              <SettingsInput
                value={value[field]}
                disabled={save.isPending}
                onChange={(text) => {
                  save.reset();
                  setDraft({ ...value, [field]: text });
                }}
              />
            </label>
          ))}
          {(!value.name.trim() || !value.email.trim()) && (
            <p className="text-sm text-low">{t('gitIdentity.missing')}</p>
          )}
          <Button
            disabled={
              save.isPending || !!value.name.trim() !== !!value.email.trim()
            }
            onClick={() => save.mutate(value)}
          >
            {t('common:buttons.save')}
          </Button>
        </>
      )}
      {save.isSuccess && <p role="status">{t('gitIdentity.saved')}</p>}
      {(query.isError || save.isError) && (
        <p role="alert" className="text-sm text-error">
          {t('gitIdentity.error')}
        </p>
      )}
    </SettingsCard>
  );
}
