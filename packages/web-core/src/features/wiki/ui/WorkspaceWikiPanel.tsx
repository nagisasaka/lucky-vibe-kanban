import { WikiQualityWarnings } from './WikiQualityWarnings';
import { useTranslation } from 'react-i18next';
import {
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type MouseEvent,
  type ReactNode,
} from 'react';
import type { WikiPage, WorkspaceWikiSnapshot } from 'shared/types';
import {
  ArrowClockwiseIcon,
  BookOpenIcon,
  CaretDownIcon,
  CaretRightIcon,
  FolderIcon,
} from '@phosphor-icons/react';
import { MarkdownPreview } from '@/shared/components/MarkdownPreview';
import { getResolvedTheme, useTheme } from '@/shared/hooks/useTheme';
import {
  WorkspaceWikiProvider,
  type WorkspaceWikiProviderProps,
  useWorkspaceWiki,
} from './WorkspaceWikiProvider';
import {
  allWikiPages,
  activateWikiLink,
  buildWikiTree,
  expandWikiLinks,
  pageTitle,
  resolveWikiHref,
  searchWikiPages,
  type WikiTreeNode,
} from '../model/wikiNavigation';

const useScrollLayoutEffect =
  typeof window === 'undefined' ? useEffect : useLayoutEffect;

export function WorkspaceWikiPanel({
  onClose,
  ...scope
}: Omit<WorkspaceWikiProviderProps, 'children'> & { onClose: () => void }) {
  return (
    <WorkspaceWikiProvider {...scope}>
      <WikiReader onClose={onClose} />
    </WorkspaceWikiProvider>
  );
}

function WikiReader({ onClose }: { onClose: () => void }) {
  const { t } = useTranslation('common');
  const { repoId, repositoryOptions } = useWorkspaceWiki();
  const [articleRepo, setArticleRepo] = useState<string | null>(null);
  const buttonClass =
    'rounded-sm border px-base py-half text-normal hover:bg-panel';
  const close = (
    <button type="button" className={buttonClass} onClick={onClose}>
      {t('buttons.close')}
    </button>
  );
  if (
    articleRepo === repoId &&
    repositoryOptions.some((repo) => repo.id === repoId)
  ) {
    return (
      <WorkspaceWikiArticle
        actions={
          <>
            <button
              type="button"
              className={buttonClass}
              onClick={() => setArticleRepo(null)}
            >
              {t('workspaceWiki.pages')}
            </button>
            {close}
          </>
        }
      />
    );
  }
  return (
    <WorkspaceWikiNavigation
      showReload
      actions={close}
      onSelectPage={() => setArticleRepo(repoId)}
    />
  );
}

export function WorkspaceWikiNavigation({
  onSelectPage,
  showReload = false,
  actions,
}: {
  onSelectPage?: () => void;
  showReload?: boolean;
  actions?: ReactNode;
}) {
  const { t } = useTranslation('common');
  const wiki = useWorkspaceWiki();
  const { repositoryOptions, repoId, snapshot, query, error, controller } =
    wiki;
  const pages = useMemo(
    () => (snapshot ? searchWikiPages(snapshot.wiki, query) : []),
    [snapshot, query]
  );
  const tree = useMemo(() => buildWikiTree(pages), [pages]);
  return (
    <div className="flex h-full min-h-0 w-full flex-1 flex-col bg-secondary text-base">
      <div className="shrink-0 space-y-half border-b p-base">
        <div className="flex items-center justify-between gap-half">
          <p className="text-sm text-low">{t('environment.mainWikiScope')}</p>
          {showReload && (
            <button
              type="button"
              aria-label={t('workspaceWiki.reload')}
              title={t('workspaceWiki.reload')}
              disabled={wiki.loading || !repoId}
              onClick={() => void controller.reload()}
              className="shrink-0 rounded p-half text-low hover:bg-panel hover:text-high disabled:opacity-50"
            >
              <ArrowClockwiseIcon className="size-icon-base" />
            </button>
          )}
          {actions}
        </div>
        <select
          aria-label={t('workspaceWiki.repository')}
          value={repoId}
          onChange={(event) => controller.selectRepository(event.target.value)}
          className="w-full rounded border bg-primary px-half py-half text-high"
        >
          {repositoryOptions.map((repo) => (
            <option key={repo.id} value={repo.id}>
              {repo.name}
            </option>
          ))}
        </select>
        {snapshot?.wiki.exists && (
          <>
            <input
              type="search"
              aria-label={t('workspaceWiki.search')}
              value={query}
              onChange={(event) => controller.setQuery(event.target.value)}
              placeholder={t('workspaceWiki.search')}
              className="w-full rounded border bg-primary px-half py-half text-high"
            />
          </>
        )}
        <WikiQualityWarnings warnings={snapshot?.wiki.quality_warnings} />
        {error && (
          <p role="status" className="text-sm text-error">
            {t('workspaceWiki.loadUnconfirmed')} {error}
          </p>
        )}
      </div>
      <nav
        className="min-h-0 flex-1 overflow-y-auto p-half"
        aria-label={t('workspaceWiki.pages')}
      >
        <WikiPageTree nodes={tree} onSelectPage={onSelectPage} />
        {snapshot?.wiki.exists && pages.length === 0 && (
          <p className="p-half text-sm text-low">
            {t('workspaceWiki.noMatches')}
          </p>
        )}
        {!snapshot && wiki.loading && (
          <p className="p-half text-sm text-low">
            {t('workspaceWiki.loading')}
          </p>
        )}
        {snapshot && !snapshot.wiki.exists && (
          <p className="p-half text-sm text-low">
            {t('workspaceWiki.noPages')}
          </p>
        )}
      </nav>
    </div>
  );
}

function WikiPageTree({
  nodes,
  onSelectPage,
}: {
  nodes: WikiTreeNode[];
  onSelectPage?: () => void;
}) {
  const { t } = useTranslation('common');
  const { selectedPath, collapsedDirectories, query, controller } =
    useWorkspaceWiki();
  return (
    <ul className="space-y-[2px]">
      {nodes.map((node) => {
        if (node.kind === 'page')
          return (
            <li key={node.path}>
              <button
                type="button"
                title={node.path}
                aria-current={selectedPath === node.path ? 'page' : undefined}
                onClick={() => {
                  controller.selectPage(node.path);
                  onSelectPage?.();
                }}
                className={`w-full rounded px-half py-half text-left text-base ${selectedPath === node.path ? 'bg-panel text-high' : 'text-normal hover:bg-panel/70'}`}
              >
                <span className="block break-words">
                  {pageTitle(node.page)}
                </span>
              </button>
            </li>
          );
        const expanded =
          Boolean(query.trim()) || !collapsedDirectories.includes(node.path);
        return (
          <li key={node.path}>
            <button
              type="button"
              title={node.path}
              aria-label={t('workspaceWiki.directory', { path: node.path })}
              aria-expanded={expanded}
              disabled={Boolean(query.trim())}
              onClick={() => controller.toggleDirectory(node.path)}
              className="flex w-full items-center gap-half rounded px-half py-half text-left text-base text-low hover:bg-panel/70"
            >
              {expanded ? (
                <CaretDownIcon className="size-icon-xs shrink-0" />
              ) : (
                <CaretRightIcon className="size-icon-xs shrink-0" />
              )}
              <FolderIcon className="size-icon-sm shrink-0" />
              <span className="min-w-0 break-words">{node.name}</span>
            </button>
            {expanded && (
              <div className="ml-base border-l pl-half">
                <WikiPageTree
                  nodes={node.children}
                  onSelectPage={onSelectPage}
                />
              </div>
            )}
          </li>
        );
      })}
    </ul>
  );
}

/** Full-height read-only body; layout/focus actions are supplied by the parent. */
export function WorkspaceWikiArticle({ actions }: { actions?: ReactNode }) {
  const { t } = useTranslation('common');
  const { theme } = useTheme();
  const {
    workspace,
    projectId,
    repositoryOptions,
    repoId,
    snapshot,
    selectedPath,
    loading,
    error,
    controller,
  } = useWorkspaceWiki();
  const pages = useMemo(
    () => (snapshot ? allWikiPages(snapshot.wiki) : []),
    [snapshot]
  );
  const selectedPage = pages.find((page) => page.path === selectedPath) ?? null;
  const scrollRef = useRef<HTMLDivElement>(null);
  const scrollKey = JSON.stringify([workspace?.id, repoId, selectedPath]);
  useScrollLayoutEffect(() => {
    const element = scrollRef.current;
    if (!element) return;
    element.scrollTop = controller.scrollPosition(scrollKey);
  }, [controller, scrollKey]);

  const handleMarkdownClick = (event: MouseEvent<HTMLDivElement>) => {
    const href = (event.target as HTMLElement)
      .closest('a')
      ?.getAttribute('href');
    if (!href || !selectedPage) return;
    activateWikiLink(
      resolveWikiHref(
        selectedPath,
        href,
        new Set(pages.map((page) => page.path))
      ),
      event,
      (path) => controller.selectPage(path)
    );
  };
  const missing =
    !workspace && !projectId
      ? t('workspaceWiki.selectWorkspace')
      : error
        ? t('workspaceWiki.unavailable')
        : !repoId
          ? t('workspaceWiki.noRepositories')
          : loading && !snapshot
            ? t('workspaceWiki.loading')
            : snapshot && !snapshot.wiki.exists
              ? t('workspaceWiki.notInitialized')
              : !selectedPage
                ? t('workspaceWiki.selectPage')
                : null;
  return (
    <section
      aria-label={t('workspaceWiki.article')}
      className="flex h-full min-h-0 min-w-0 flex-1 flex-col bg-primary"
    >
      <header className="flex shrink-0 flex-wrap items-start justify-between gap-base border-b bg-secondary p-base">
        <div className="min-w-0 flex-1 basis-[180px]">
          <p className="text-sm text-low">{t('environment.mainWikiScope')}</p>
          <p className="break-words text-base text-high">
            {snapshot?.repo_display_name ??
              repositoryOptions.find((repo) => repo.id === repoId)?.name ??
              'Wiki'}
          </p>
          {selectedPage && (
            <p className="break-all text-sm text-low">{selectedPage.path}</p>
          )}
        </div>
        <div className="flex max-w-full shrink-0 flex-wrap items-center gap-half">
          <button
            type="button"
            title={t('workspaceWiki.reload')}
            aria-label={t('workspaceWiki.reload')}
            disabled={loading || !repoId}
            onClick={() => void controller.reload()}
            className="rounded p-half text-low hover:bg-panel hover:text-high disabled:opacity-50"
          >
            <ArrowClockwiseIcon className="size-icon-base" />
          </button>
          {actions}
        </div>
      </header>
      <WikiQualityWarnings warnings={snapshot?.wiki.quality_warnings} />
      {error && (
        <p role="status" className="border-b p-base text-base text-error">
          {t('workspaceWiki.loadUnconfirmed')} {error}
        </p>
      )}
      <div
        ref={scrollRef}
        data-wiki-article-scroll="true"
        className="min-h-0 flex-1 overflow-auto px-double py-base"
        onScroll={(event) =>
          controller.rememberScroll(scrollKey, event.currentTarget.scrollTop)
        }
      >
        {missing ? (
          <EmptyState text={missing} />
        ) : (
          selectedPage && (
            <article className="mx-auto w-full max-w-[880px] min-w-0">
              {selectedPage.metadata && (
                <PageMetadata
                  page={selectedPage}
                  sourceLinks={snapshot?.source_links ?? []}
                />
              )}
              <div onClickCapture={handleMarkdownClick}>
                <MarkdownPreview
                  outline
                  contentKey={scrollKey}
                  content={expandWikiLinks(selectedPage.content)}
                  theme={getResolvedTheme(theme)}
                  className="min-w-0 break-words"
                />
              </div>
            </article>
          )
        )}
      </div>
    </section>
  );
}

function EmptyState({ text }: { text: string }) {
  return (
    <div className="flex min-h-[200px] flex-1 flex-col items-center justify-center gap-half p-base text-center text-low">
      <BookOpenIcon className="size-icon-lg" />
      <p className="max-w-md text-base">{text}</p>
    </div>
  );
}

function PageMetadata({
  page,
  sourceLinks,
}: {
  page: WikiPage;
  sourceLinks: WorkspaceWikiSnapshot['source_links'];
}) {
  const { t } = useTranslation('common');
  const metadata = page.metadata;
  if (!metadata) return null;
  const links = new Map(sourceLinks.map((link) => [link.source, link]));
  return (
    <div className="mb-double space-y-half rounded border bg-panel/50 p-base text-base text-low">
      <p className="font-medium text-high">{metadata.title}</p>
      <p>{metadata.summary}</p>
      {metadata.language && (
        <p>{t('workspaceWiki.language', { value: metadata.language })}</p>
      )}
      {metadata.tags.length > 0 && (
        <p>{t('workspaceWiki.tags', { value: metadata.tags.join(', ') })}</p>
      )}
      {metadata.sources.length > 0 && (
        <p>
          {t('workspaceWiki.sources')}{' '}
          {metadata.sources.map((source, index) => {
            const link = links.get(source);
            return (
              <span key={source}>
                {index > 0 && ', '}
                {link ? (
                  <a
                    className="text-brand hover:underline"
                    href={`/projects/${link.project_id}/issues/${link.issue_id}`}
                  >
                    {source}
                  </a>
                ) : (
                  source
                )}
              </span>
            );
          })}
        </p>
      )}
      {metadata.updated && (
        <p>{t('workspaceWiki.updated', { value: metadata.updated })}</p>
      )}
    </div>
  );
}
