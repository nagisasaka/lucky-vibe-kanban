import { useTranslation } from 'react-i18next';
import { PrimaryButton } from '@vibe/ui/components/PrimaryButton';
import { useAuth } from '@/shared/hooks/auth/useAuth';
import { useKanbanGraph } from '../model/useKanbanGraph';

export function KanbanGraphRecovery({ projectId }: { projectId: string }) {
  const { t } = useTranslation('common');
  const { userId } = useAuth();
  const { snapshot, checking, loading, failed, regenerate, regenerateStatus } =
    useKanbanGraph(projectId, userId);
  const historyState = snapshot?.code_history?.state;
  const refreshPending = regenerateStatus === 'pending';
  const showError =
    failed || regenerateStatus === 'error' || historyState === 'failed';

  return (
    <div className="space-y-half">
      <p className="text-sm text-low">{t('kanbanGraph.recoveryDescription')}</p>
      <PrimaryButton
        variant="tertiary"
        disabled={checking || loading || refreshPending}
        onClick={() => regenerate()}
        value={t(showError ? 'kanbanGraph.retry' : 'kanbanGraph.regenerate')}
      />
      <div aria-live="polite" className="space-y-half text-sm text-low">
        {refreshPending ? (
          <p>{t('kanbanGraph.recoveryPending')}</p>
        ) : showError ? (
          <p className="text-error">
            {t(snapshot ? 'kanbanGraph.updateFailed' : 'kanbanGraph.failed')}
          </p>
        ) : regenerateStatus === 'success' ? (
          <p>{t('kanbanGraph.recoveryRequested')}</p>
        ) : null}
        {checking && <p>{t('kanbanGraph.checking')}</p>}
        {loading && <p>{t('kanbanGraph.loading')}</p>}
        {snapshot?.code_history && (
          <p>
            {t(`kanbanGraph.codeState.${snapshot.code_history.state}`, {
              count: snapshot.code_history.edges.length,
            })}
          </p>
        )}
      </div>
    </div>
  );
}
