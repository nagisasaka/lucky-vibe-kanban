import { Fragment, useLayoutEffect, useRef, useState } from 'react';
import { useInfiniteQuery, useQuery } from '@tanstack/react-query';
import { useLocation } from '@tanstack/react-router';
import { useTranslation } from 'react-i18next';
import { ArrowLeftIcon, ArrowUpRightIcon } from '@phosphor-icons/react';
import { useAppNavigation } from '@/shared/hooks/useAppNavigation';
import { useIsMobile } from '@/shared/hooks/useIsMobile';
import { cn } from '@/shared/lib/utils';
import { integrationApi } from '@/shared/lib/integrationApi';

import { HistoryFilters, button } from './HistoryFilters';
import { ManifestContent } from './ManifestContent';
import { ManifestDiff } from './ManifestDiff';
import {
  fetchHistory,
  parseHistory,
  historySearch,
  identity,
  tabs,
} from './history';

type Props = { projectId: string; userId?: string | null };

export default function ChangeHistory(props: Props) {
  const { t } = useTranslation('common');
  const nav = useAppNavigation();
  const state = parseHistory(useLocation().search);
  if (!state)
    return (
      <div className="p-double" role="alert">
        {t('changeHistory.invalid')}{' '}
        <button
          className={button}
          onClick={() => nav.setHistorySearch(props.projectId, {})}
        >
          {t('changeHistory.reset')}
        </button>
      </div>
    );
  return <History key={JSON.stringify(state.filters)} {...props} {...state} />;
}

function History({
  projectId,
  userId,
  filters,
  selected,
  tab,
}: Props & NonNullable<ReturnType<typeof parseHistory>>) {
  const { t, i18n } = useTranslation('common');
  const nav = useAppNavigation();
  const mobile = useIsMobile();
  const [back, setBack] = useState(false);
  const location = useLocation();
  const row = useRef<HTMLButtonElement>(null);
  const resume = useRef(
    (location.state as { historyPages?: number }).historyPages
  );
  const key = ['change-history', projectId, userId, filters];
  const options = { gcTime: 0, retry: false } as const;
  const repositories = useQuery({
    queryKey: ['history-repos', projectId, userId],
    queryFn: () => integrationApi.repositories(projectId),
    ...options,
  });
  const repos = new Map(
    repositories.data?.map((repo) => [repo.id, repo.display_name || repo.name])
  );
  const list = useInfiniteQuery({
    queryKey: key,
    initialPageParam: undefined as string | undefined,
    queryFn: ({ pageParam, signal }) =>
      fetchHistory(projectId, { ...filters, cursor: pageParam }, signal),
    getNextPageParam: (page) => page.next_cursor ?? undefined,
    ...options,
  });
  const items = list.data?.pages.flatMap((page) => page.items) ?? [];
  const direct = filters.manifests?.length === 1 && !back;
  const active =
    selected ??
    (direct ? filters.manifests?.[0] : !mobile ? items[0] : undefined);
  const current = active && identity(active);
  const detail = useQuery({
    queryKey: [...key, 'detail', current],
    enabled: !!active,
    queryFn: ({ signal }) =>
      fetchHistory(
        projectId,
        {
          ...filters,
          manifests: active && [
            { repository_id: active.repository_id, event_id: active.event_id },
          ],
          include_details: true,
        },
        signal
      ),
    ...options,
  });
  const matches = useQuery({
    queryKey: [...key, 'graph'],
    enabled: false,
    queryFn: ({ signal }) =>
      fetchHistory(projectId, { ...filters, issues_only: true }, signal),
    ...options,
  });
  const graph = async () => {
    const result = await matches.refetch({ throwOnError: false });
    const ids = result.data?.issue_ids;
    if (result.isSuccess && ids?.length)
      nav.goToProjectView(projectId, 'graph', userId, {
        issues: ids.join(','),
      });
  };
  const record = detail.data?.items[0];
  const pages = list.data?.pages.length ?? 0;
  // Remember the effective selection, including the desktop default. Keep only
  // identifiers and depth. Re-read through the normal permission checks on return.
  useLayoutEffect(() => {
    if (userId)
      nav.rememberHistory(
        projectId,
        userId,
        { ...location.search, selected: current },
        pages
      );
  }, [nav, projectId, userId, location.search, current, pages]);

  // Only a normal view switch requests restoration. Explicit links and graph
  // transfers start fresh. New records may have pushed the selection farther down.
  useLayoutEffect(() => {
    if (!resume.current || list.isFetching || list.isError) return;
    if (
      list.hasNextPage &&
      (pages < resume.current ||
        (record && !items.some((item) => identity(item) === current)))
    ) {
      void list.fetchNextPage();
      return;
    }
    if (selected && detail.isPending && !row.current) return;
    row.current?.scrollIntoView({ block: 'center' });
    resume.current = undefined;
  });
  const day = (date: string) =>
    new Date(date).toLocaleDateString(i18n.language, {
      year: 'numeric',
      month: 'short',
      day: 'numeric',
    });
  const time = (date: string) =>
    new Date(date).toLocaleTimeString(i18n.language, {
      hour: '2-digit',
      minute: '2-digit',
    });
  const repoName = (id: string) => repos.get(id) ?? id.slice(0, 8);
  const split = tab === 'split';
  return (
    <div className="flex min-h-0 flex-1 flex-col bg-primary text-sm text-normal">
      {(!mobile || !active) && (
        <HistoryFilters
          filters={filters}
          apply={(f) => nav.setHistorySearch(projectId, historySearch(f))}
          graph={graph}
          busy={matches.isFetching}
          canGraph={items.length > 0}
          repos={repos}
        />
      )}
      {matches.isError && (
        <p role="alert" className="p-base text-error">
          {t('changeHistory.error')}
        </p>
      )}
      <div className="flex min-h-0 flex-1">
        {(!mobile || !active) && (
          <div
            aria-label={t('changeHistory.title')}
            role="region"
            className="min-w-0 flex-1 overflow-y-auto border-r border-border md:w-[35%] md:max-w-[29rem] md:flex-none"
          >
            {list.isPending ? (
              <p className="p-double">{t('states.loading')}</p>
            ) : list.isError ? (
              <p role="alert" className="p-double">
                {t('changeHistory.error')}
              </p>
            ) : !items.length ? (
              <p className="p-double">{t('changeHistory.empty')}</p>
            ) : (
              items.map((item, i) => {
                const id = identity(item);
                return (
                  <Fragment key={id}>
                    {(!i ||
                      day(items[i - 1].created_at) !==
                        day(item.created_at)) && (
                      <h3 className="sticky top-0 z-10 border-y border-border bg-secondary px-double py-half text-xs font-medium">
                        {day(item.created_at)}
                      </h3>
                    )}
                    <button
                      type="button"
                      ref={id === current ? row : undefined}
                      aria-current={id === current}
                      className="group relative block w-full py-base pl-8 pr-double text-left hover:bg-secondary focus-visible:ring-inset focus-visible:ring-1 focus-visible:ring-brand aria-[current=true]:bg-panel"
                      onClick={() =>
                        nav.setHistorySearch(
                          projectId,
                          historySearch(filters, item, tab)
                        )
                      }
                    >
                      <span className="absolute inset-y-0 left-4 w-px bg-border">
                        <span className="absolute left-1/2 top-4 size-2 -translate-x-1/2 rounded-full border border-low bg-primary group-aria-[current=true]:border-brand group-aria-[current=true]:bg-brand" />
                      </span>
                      <span className="flex items-baseline gap-base text-xs text-low">
                        <span className="shrink-0 font-ibm-plex-mono text-normal">
                          {item.simple_id}
                        </span>
                        <span className="truncate">
                          {repoName(item.repository_id)}
                        </span>
                        <time className="ml-auto tabular-nums">
                          {time(item.created_at)}
                        </time>
                      </span>
                      <span className="mt-half line-clamp-3 text-high [overflow-wrap:anywhere]">
                        {item.summary}
                      </span>
                    </button>
                  </Fragment>
                );
              })
            )}
            {list.hasNextPage && (
              <button
                className={button + ' w-full'}
                disabled={list.isFetching}
                onClick={() => void list.fetchNextPage()}
              >
                {t('changeHistory.more')}
              </button>
            )}
          </div>
        )}
        {active && (
          <article
            key={current}
            className={cn(
              'min-w-0 flex-1 overflow-auto px-double [overflow-wrap:anywhere]',
              split && 'flex flex-col'
            )}
          >
            {mobile && (
              <button
                className={cn(button, 'shrink-0 self-start')}
                onClick={() => {
                  setBack(true);
                  nav.setHistorySearch(
                    projectId,
                    historySearch(filters, undefined, tab)
                  );
                }}
              >
                <ArrowLeftIcon />
                {t('changeHistory.back')}
              </button>
            )}
            {detail.isPending ? (
              <p className="py-double">{t('states.loading')}</p>
            ) : detail.isError ? (
              <p role="alert" className="py-double">
                {t('changeHistory.error')}
              </p>
            ) : !record || !('goal' in record) ? (
              <p className="py-double">{t('changeHistory.empty')}</p>
            ) : (
              <>
                <header className="shrink-0 space-y-base py-double">
                  <div className="flex flex-wrap items-center gap-base text-xs text-low">
                    <button
                      className="font-ibm-plex-mono text-high underline underline-offset-2"
                      onClick={() =>
                        nav.goToProjectView(projectId, 'board', userId, {
                          issue: record.issue_id,
                        })
                      }
                    >
                      {record.simple_id}
                    </button>
                    <span title={record.repository_id}>
                      {repoName(record.repository_id)}
                    </span>
                    <time>
                      {day(record.created_at)} {time(record.created_at)}
                    </time>
                    {detail.data?.run_session_id && (
                      <a
                        className="inline-flex items-center underline"
                        href={`/workspaces/${record.workspace_id}?session_id=${detail.data.run_session_id}&agent_run_id=${record.event_id}`}
                      >
                        {t('changeHistory.run')} <ArrowUpRightIcon />
                      </a>
                    )}
                  </div>
                  <h2 className="text-lg font-medium leading-snug text-high">
                    {record.summary}
                  </h2>
                  <div className="select-text font-ibm-plex-mono text-xs text-low">
                    {record.base_commit} → {record.source_commit}
                  </div>
                </header>
                <div className="sticky top-0 z-10 flex shrink-0 flex-wrap gap-x-double border-b border-border bg-primary">
                  {tabs.map((name) => (
                    <button
                      key={name}
                      aria-pressed={name === tab}
                      className="border-b-2 border-transparent py-base text-low hover:text-high focus-visible:ring-1 focus-visible:ring-brand aria-pressed:border-brand aria-pressed:text-high"
                      onClick={() =>
                        nav.setHistorySearch(
                          projectId,
                          historySearch(filters, record, name)
                        )
                      }
                    >
                      {t(`changeHistory.${name}`)}
                    </button>
                  ))}
                </div>
                <div
                  className={split ? 'flex min-h-[12rem] flex-1' : undefined}
                >
                  {tab !== 'diff' && (
                    <div
                      className={cn(
                        'py-double',
                        split &&
                          'w-1/2 min-w-0 max-w-[76ch] overflow-auto overscroll-contain pr-double'
                      )}
                      role={split ? 'region' : undefined}
                      aria-label={
                        split ? t('changeHistory.content') : undefined
                      }
                    >
                      <ManifestContent record={record} />
                    </div>
                  )}
                  {tab !== 'content' && (
                    <div
                      className={cn(
                        'py-double',
                        split &&
                          'min-w-0 flex-1 overflow-auto overscroll-contain border-l border-border pl-double'
                      )}
                      role={split ? 'region' : undefined}
                      aria-label={split ? t('changeHistory.diff') : undefined}
                    >
                      <ManifestDiff project={projectId} record={record} />
                    </div>
                  )}
                </div>
              </>
            )}
          </article>
        )}
      </div>
    </div>
  );
}
