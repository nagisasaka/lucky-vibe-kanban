import { usePetApproval } from '@/features/pets/usePetApproval';
import { CaretDownIcon, FolderSimpleIcon } from '@phosphor-icons/react';
import { useTranslation } from 'react-i18next';
import { CollapsibleSectionHeader } from '@vibe/ui/components/CollapsibleSectionHeader';
import { TerminalSection } from '@/shared/components/TerminalSection';
import { UtilitySidebar } from '@/shared/components/UtilitySidebar';
import { mainTerminalRepo } from '@/shared/lib/mainTerminalRepo';
import {
  WorkspaceFileBrowserPanel,
  type WorkspaceFilePreviewTarget,
} from '@/features/workspace-files';
import type { MainRepo } from '@/shared/lib/projectUtilitiesApi';

export function ProjectUtilities({
  projectId,
  repos,
  error,
  selectedFile,
  onFile,
}: {
  projectId: string;
  repos: MainRepo[];
  error: boolean;
  selectedFile: WorkspaceFilePreviewTarget | null;
  onFile: (target: WorkspaceFilePreviewTarget) => void;
  onClose: () => void;
}) {
  const hasPendingApproval = usePetApproval({ projectId });
  const { t } = useTranslation('common');
  const repo = mainTerminalRepo(repos, error);
  return (
    <UtilitySidebar
      projectId={projectId}
      hasPendingApproval={hasPendingApproval}
    >
      {error && (
        <p role="status" className="p-base text-error">
          {t('environment.unavailable')}
        </p>
      )}
      {repos.length > 0 && (
        <details
          className="group border-b px-base py-base text-xs text-normal"
          data-testid="main-repository-details"
        >
          <summary className="flex cursor-pointer list-none items-center gap-half rounded-sm focus-visible:ring-2 focus-visible:ring-brand [&::-webkit-details-marker]:hidden">
            <FolderSimpleIcon className="size-icon-xs shrink-0 text-low" />
            <span className="flex-1 font-medium">
              {t('utilityPanel.mainRepositories', { count: repos.length })}
            </span>
            <CaretDownIcon className="size-icon-2xs text-low group-open:rotate-180" />
          </summary>
          <dl className="mt-base space-y-base border-l pl-base">
            {repos.map((repository) => (
              <div key={repository.id} className="space-y-half">
                <dt className="font-medium text-high">{repository.name}</dt>
                <dd className="break-all font-ibm-plex-mono text-low">
                  {repository.path}
                </dd>
              </div>
            ))}
          </dl>
        </details>
      )}
      <CollapsibleSectionHeader
        className="utility-fill-section !h-auto"
        title={t('environment.files')}
        persistKey="kanban-main-files"
      >
        <div className="flex min-h-0 flex-1 flex-col">
          <WorkspaceFileBrowserPanel
            workspaceId={projectId}
            source="file-tree"
            selectedTarget={selectedFile}
            onSelectFile={onFile}
          />
        </div>
      </CollapsibleSectionHeader>
      {repo && (
        <TerminalSection
          scope={`main:${projectId}`}
          cwd={repo.path}
          projectId={projectId}
          repoId={repo.id}
        />
      )}
      {!repo && (
        <button
          type="button"
          disabled
          aria-expanded={false}
          className="flex w-full items-center justify-between px-base py-half text-low disabled:cursor-not-allowed"
        >
          <span className="font-medium">{t('sections.terminal')}</span>
        </button>
      )}
    </UtilitySidebar>
  );
}
