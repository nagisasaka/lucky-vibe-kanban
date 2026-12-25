import { useState, type FormEvent } from 'react';
import { useTranslation } from 'react-i18next';
import {
  MagnifyingGlassIcon,
  SlidersHorizontalIcon,
  GraphIcon,
  XIcon,
} from '@phosphor-icons/react';
import { useProjectContext } from '@/shared/hooks/useProjectContext';
import type { Filters } from './history';

const input =
  'w-full min-w-0 rounded-sm bg-primary border border-border px-base py-half text-sm text-normal focus-visible:ring-1 focus-visible:ring-brand';
export const button =
  'inline-flex items-center justify-center gap-half rounded-sm px-base py-half text-sm text-normal hover:bg-panel focus-visible:ring-1 focus-visible:ring-brand disabled:opacity-50';

function localTime(value?: string) {
  if (!value) return '';
  const d = new Date(value);
  return new Date(d.getTime() - d.getTimezoneOffset() * 60000)
    .toISOString()
    .slice(0, 19);
}

export function HistoryFilters({
  filters,
  apply,
  graph,
  busy,
  canGraph,
  repos,
}: {
  filters: Filters;
  apply: (filters: Filters) => void;
  graph: () => void;
  busy: boolean;
  canGraph: boolean;
  repos: Map<string, string>;
}) {
  const { t } = useTranslation('common');
  const [open, setOpen] = useState(false);
  const [error, setError] = useState(false);
  const { issues, issuesById } = useProjectContext();
  const keywordText =
    filters.keywords
      ?.map((s) => (/\s/.test(s) ? JSON.stringify(s) : s))
      .join(' ') ?? '';
  const issueText =
    filters.issue_ids
      ?.map((id) => issuesById.get(id)?.simple_id ?? id)
      .join(', ') ?? '';
  const submit = (e: FormEvent<HTMLFormElement>) => {
    e.preventDefault();
    const form = new FormData(e.currentTarget);
    const read = (name: string) =>
      String(form.get(name) ?? '').trim() || undefined;
    const time = (name: 'since' | 'until') => {
      const value = read(name);
      if (!value) return undefined;
      const d = new Date(value);
      return d.getTime() === Date.parse(localTime(filters[name]))
        ? filters[name]
        : d.toISOString();
    };
    const query = read('keywords');
    const keywords =
      query === keywordText
        ? filters.keywords
        : query?.match(/"[^"]+"|\S+/g)?.map((s) => s.replace(/^"(.+)"$/, '$1'));
    const since = time('since'),
      until = time('until');
    if (
      keywords?.some((s) => [...s.normalize('NFC').toLowerCase()].length < 2) ||
      (since && until && Date.parse(since) >= Date.parse(until))
    ) {
      setError(true);
      return;
    }
    const ids = read('issues');
    apply({
      manifests: filters.manifests,
      keywords,
      operator: keywords ? (read('operator') as 'and' | 'or') : undefined,
      issue_ids:
        ids === issueText
          ? filters.issue_ids
          : ids?.split(/[,\s]+/).filter(Boolean),
      repository_id: read('repository_id'),
      workspace_id: read('workspace_id'),
      since,
      until,
      changed_path: String(form.get('changed_path') ?? '') || undefined,
      commit_sha: read('commit_sha'),
    });
    setError(false);
    setOpen(false);
  };
  const chips = [
    [
      'manifests',
      filters.manifests &&
        t('changeHistory.fixed', { count: filters.manifests.length }),
    ],
    [
      'issue_ids',
      filters.issue_ids &&
        (filters.issue_ids.length <= 2
          ? issueText
          : t('changeHistory.issuesCount', {
              count: filters.issue_ids.length,
            })),
    ],
    [
      'repository_id',
      filters.repository_id &&
        (repos.get(filters.repository_id) ?? filters.repository_id),
    ],
    [
      'workspace_id',
      filters.workspace_id &&
        t('changeHistory.workspace') + ' ' + filters.workspace_id.slice(0, 8),
    ],
    ['changed_path', filters.changed_path],
    ['commit_sha', filters.commit_sha],
    [
      'since',
      filters.since &&
        t('changeHistory.since') +
          ' ' +
          localTime(filters.since).replace('T', ' '),
    ],
    [
      'until',
      filters.until &&
        t('changeHistory.until') +
          ' ' +
          localTime(filters.until).replace('T', ' '),
    ],
  ] as const;
  return (
    <form
      onSubmit={submit}
      className="max-h-[50%] shrink-0 space-y-base overflow-auto border-b border-border bg-secondary px-base py-base sm:px-double"
    >
      <div className="flex flex-wrap items-center gap-base">
        <div className="flex min-w-0 max-w-[48rem] flex-1 basis-60 items-center rounded-sm border border-border bg-primary px-base focus-within:ring-1 focus-within:ring-brand">
          <MagnifyingGlassIcon className="size-icon-sm shrink-0 text-low" />
          <input
            autoComplete="off"
            name="keywords"
            type="search"
            defaultValue={keywordText}
            className="min-w-0 flex-1 bg-transparent px-base py-half text-sm text-high outline-none"
            aria-label={t('changeHistory.search')}
            placeholder={t('changeHistory.placeholder')}
          />
          <select
            name="operator"
            defaultValue={filters.operator ?? 'and'}
            className="bg-primary text-xs text-normal"
            aria-label={t('changeHistory.operator')}
          >
            <option value="and">{t('changeHistory.and')}</option>
            <option value="or">{t('changeHistory.or')}</option>
          </select>
        </div>
        <button
          type="button"
          className={button}
          aria-expanded={open}
          onClick={() => setOpen(!open)}
        >
          <SlidersHorizontalIcon className="size-icon-sm" />
          {t('changeHistory.filters')}
        </button>
        <button
          type="submit"
          className={button + ' border border-border bg-primary'}
        >
          {t('changeHistory.search')}
        </button>
        <button
          type="button"
          className={button}
          disabled={!canGraph || busy}
          onClick={graph}
        >
          <GraphIcon className="size-icon-sm" />
          {t('changeHistory.toGraph')}
        </button>
      </div>
      <div hidden={!open}>
        <div className="grid gap-base sm:grid-cols-2 lg:grid-cols-3">
          <label className="text-xs text-low">
            {t('changeHistory.issues')}
            <input
              className={input}
              name="issues"
              list="history-issues"
              defaultValue={issueText}
            />
          </label>
          <datalist id="history-issues">
            {issues.map((issue) => (
              <option key={issue.id} value={issue.simple_id}>
                {issue.title}
              </option>
            ))}
          </datalist>
          <label className="text-xs text-low">
            {t('changeHistory.repository')}
            <input
              className={input}
              list="history-repositories"
              name="repository_id"
              defaultValue={filters.repository_id}
            />
          </label>
          <datalist id="history-repositories">
            {[...repos].map(([id, name]) => (
              <option key={id} value={id}>
                {name}
              </option>
            ))}
          </datalist>
          <label className="text-xs text-low">
            {t('changeHistory.workspace')}
            <input
              className={input}
              name="workspace_id"
              defaultValue={filters.workspace_id}
            />
          </label>
          <label className="text-xs text-low">
            {t('changeHistory.since')}
            <input
              className={input}
              name="since"
              type="datetime-local"
              step="1"
              defaultValue={localTime(filters.since)}
            />
          </label>
          <label className="text-xs text-low">
            {t('changeHistory.until')}
            <input
              className={input}
              name="until"
              type="datetime-local"
              step="1"
              defaultValue={localTime(filters.until)}
            />
          </label>
          <label className="text-xs text-low">
            {t('changeHistory.path')}
            <input
              className={input}
              name="changed_path"
              defaultValue={filters.changed_path}
            />
          </label>
          <label className="text-xs text-low">
            {t('changeHistory.sha')}
            <input
              className={input}
              name="commit_sha"
              pattern="[A-Fa-f0-9]+"
              defaultValue={filters.commit_sha}
            />
          </label>
        </div>
      </div>
      {error && (
        <p role="alert" className="text-sm text-error">
          {t('changeHistory.invalid')}
        </p>
      )}
      {chips.some(([, value]) => value) && (
        <div className="flex flex-wrap gap-half">
          {chips.map(
            ([field, value]) =>
              value && (
                <button
                  type="button"
                  key={field}
                  className={button + ' min-w-0 max-w-full bg-panel'}
                  onClick={() => apply({ ...filters, [field]: undefined })}
                  aria-label={t('changeHistory.remove', { value })}
                >
                  <span className="truncate">{value}</span>
                  <XIcon className="size-icon-xs shrink-0" />
                </button>
              )
          )}
        </div>
      )}
    </form>
  );
}
