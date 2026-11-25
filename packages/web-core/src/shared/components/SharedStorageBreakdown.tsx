import { useQuery } from '@tanstack/react-query';
import { useTranslation } from 'react-i18next';
import { readUtility } from '@/shared/lib/projectUtilitiesApi';
import type { SharedStorageUsage } from 'shared/types';

export const sharedStorageKey = (projectId: string) => [
  'shared-storage',
  projectId,
];
export function storageBytes(bytes: number | null | undefined): string {
  if (bytes == null) return '—';
  if (bytes < 1024) return `${bytes} B`;
  const power = Math.min(Math.floor(Math.log(bytes) / Math.log(1024)), 4);
  return `${(bytes / 1024 ** power).toFixed(1)} ${['B', 'KiB', 'MiB', 'GiB', 'TiB'][power]}`;
}
function ProjectSize({ projectId }: { projectId: string }) {
  const { t } = useTranslation('common');
  const usage = useQuery({
    queryKey: sharedStorageKey(projectId),
    queryFn: () =>
      readUtility<SharedStorageUsage>(
        `/api/projects/${projectId}/shared-storage`
      ),
    staleTime: 60000,
    retry: false,
    refetchOnWindowFocus: false,
  });
  return (
    <div className="mt-base border-t pt-base">
      <p className="font-medium">{t('sharedStorage.title')}</p>
      {(['cache'] as const).map((kind) => (
        <div key={kind} className="flex justify-between gap-base">
          <span className="text-low">{t('sharedStorage.kind', { kind })}</span>
          <span>
            {usage.isError || usage.data?.[kind].error
              ? t('sharedStorage.failed')
              : usage.isPending
                ? t('sharedStorage.measuring')
                : storageBytes(usage.data?.[kind].bytes)}
          </span>
        </div>
      ))}
    </div>
  );
}
export function SharedStorageBreakdown({ projectId }: { projectId?: string }) {
  return projectId ? <ProjectSize projectId={projectId} /> : null;
}
