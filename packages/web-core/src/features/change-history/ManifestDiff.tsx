import { useState } from 'react';
import { useQuery } from '@tanstack/react-query';
import { useTranslation } from 'react-i18next';
import { DiffViewBody } from '@vibe/ui/components/PierreConversationDiff';
import { useTheme } from '@/shared/hooks/useTheme';
import {
  useDiffViewMode,
  useWrapTextDiff,
} from '@/shared/stores/useDiffViewStore';
import { post, type Detail } from './history';

type DiffPage = {
  items: {
    path: string;
    patch?: string | null;
    old_git_mode?: number;
    new_git_mode?: number;
    text_equal?: boolean;
  }[];
  next_cursor: string | null;
  complete: boolean;
  exclusions_total: number;
};

async function readDiff(
  project: string,
  record: Detail,
  signal: AbortSignal,
  path?: string
) {
  const items: DiffPage['items'] = [];
  let cursor: string | null = null;
  do {
    const page: DiffPage = await post<DiffPage>(
      '/api/repository/read',
      {
        project_id: project,
        repository_id: record.repository_id,
        target: { mode: 'commit', ref: record.source_commit },
        operation: {
          kind: 'diff',
          comparison: 'direct',
          base: record.base_commit,
          path,
        },
        cursor,
        limit: 50,
      },
      signal
    );
    if (page.exclusions_total || (!page.complete && !page.next_cursor))
      throw new Error('Incomplete comparison');
    items.push(...page.items);
    cursor = page.next_cursor;
  } while (cursor);
  return items;
}

export function ManifestDiff({
  project,
  record,
}: {
  project: string;
  record: Detail;
}) {
  const { t } = useTranslation('common');
  const { resolvedTheme } = useTheme();
  const diffMode = useDiffViewMode();
  const wrapText = useWrapTextDiff();
  const [selected, setSelected] = useState<string>();
  const key = [
    'manifest-diff',
    project,
    record.repository_id,
    record.base_commit,
    record.source_commit,
  ];
  const files = useQuery({
    queryKey: key,
    queryFn: ({ signal }) => readDiff(project, record, signal),
    retry: false,
    gcTime: 0,
  });
  const path = selected ?? files.data?.[0]?.path;
  const patch = useQuery({
    queryKey: [...key, path],
    enabled: !!path,
    queryFn: ({ signal }) => readDiff(project, record, signal, path),
    retry: false,
    gcTime: 0,
  });
  const first = patch.data?.[0];
  const text = patch.data?.map((item) => item.patch).join('');
  if (files.isError) return <p role="alert">{t('changeHistory.noDiff')}</p>;
  if (files.isPending) return <p>{t('states.loading')}</p>;
  // Git deliberately omits private paths before pagination. Compare the
  // completed list with the Manifest, never request a patch for an omitted path.
  const visible = new Set(files.data.map((file) => file.path));
  const incomplete = record.changed_paths.some((path) => !visible.has(path));
  if (!files.data.length)
    return (
      <p role="status">
        {t(incomplete ? 'changeHistory.hiddenDiff' : 'changeHistory.emptyDiff')}
      </p>
    );
  return (
    <div className="min-w-0 space-y-base">
      {incomplete && (
        <p
          role="status"
          className="border-l-2 border-brand bg-secondary px-base py-half text-normal"
        >
          {t('changeHistory.partialDiff')}
        </p>
      )}
      <div className="max-h-48 overflow-auto rounded-sm border border-border">
        {files.data.map((file) => (
          <button
            type="button"
            key={file.path}
            aria-pressed={path === file.path}
            onClick={() => setSelected(file.path)}
            className="block w-full px-base py-half text-left font-ibm-plex-mono text-sm text-normal [overflow-wrap:anywhere] hover:bg-secondary aria-pressed:bg-panel aria-pressed:text-high focus-visible:ring-inset focus-visible:ring-1 focus-visible:ring-brand"
          >
            {file.path}
          </button>
        ))}
      </div>
      {patch.isError ? (
        <p role="alert">{t('changeHistory.noDiff')}</p>
      ) : patch.isPending ? (
        <p>{t('states.loading')}</p>
      ) : first?.text_equal && first.old_git_mode !== first.new_git_mode ? (
        <p>{t('changeHistory.modeOnly')}</p>
      ) : text ? (
        <DiffViewBody
          key={path}
          unifiedDiff={text}
          fileDiffMetadata={null}
          isValid
          hideLineNumbers={false}
          theme={resolvedTheme}
          diffMode={diffMode}
          wrapText={wrapText}
        />
      ) : (
        <p>{t('changeHistory.nonText')}</p>
      )}
    </div>
  );
}
