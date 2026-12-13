import { useEffect, useRef, useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { DownloadSimpleIcon, UploadSimpleIcon } from '@phosphor-icons/react';
import { useTranslation } from 'react-i18next';
import { PrimaryButton } from '@vibe/ui/components/PrimaryButton';
import type { InteractionEntry, InteractionSettingsView } from 'shared/types';
import {
  interactionSettings,
  InteractionSettingsError,
} from '@/shared/lib/interactionSettingsApi';
import {
  SettingsCard,
  SettingsField,
  SettingsSaveBar,
  SettingsSelect,
  SettingsTextarea,
} from './SettingsComponents';
import { useSettingsDirty } from './SettingsDirtyContext';
import {
  exportInteractionCsv,
  instructionMode,
  InteractionCsvError,
  previewInteractionCsv,
  type InteractionEdit,
} from './interactionCsv';

const queryKey = ['interaction-settings'];

type Draft = {
  base: InteractionSettingsView;
  edits: InteractionEdit[];
  imported: boolean;
};

function InstructionText({ label, text }: { label: string; text: string }) {
  const { t } = useTranslation('settings');
  return (
    <div className="min-w-0 space-y-2 text-sm">
      <p className="font-medium text-normal">{label}</p>
      <div
        className="max-h-44 overflow-y-auto whitespace-pre-wrap [overflow-wrap:anywhere] leading-relaxed text-normal"
        tabIndex={text ? 0 : undefined}
        aria-label={label}
        role="region"
      >
        {text || t('interaction.none')}
      </div>
    </div>
  );
}

function InstructionEditor({
  entry,
  content,
  disabled,
  onChange,
}: InteractionEdit & {
  disabled: boolean;
  onChange: (value: string | null) => void;
}) {
  const { t } = useTranslation('settings');
  return (
    <fieldset
      disabled={disabled}
      className="min-w-0 space-y-3 border-t border-border pt-4"
    >
      <legend className="sr-only">{t(`interaction.${entry.timing}`)}</legend>
      <div className="flex flex-wrap items-center gap-2">
        <h4 className="text-base font-medium text-high">
          {t(`interaction.${entry.timing}`)}
        </h4>
        <span className="text-sm text-brand">
          {t(`interaction.${instructionMode(content)}`)}
        </span>
        <div className="ml-auto flex flex-wrap gap-2">
          <PrimaryButton
            variant="tertiary"
            disabled={content === null || disabled}
            onClick={() => onChange(null)}
            value={t('interaction.reset')}
          />
          <PrimaryButton
            variant="tertiary"
            disabled={content === '' || disabled}
            onClick={() => onChange('')}
            value={t('interaction.disable')}
          />
        </div>
      </div>
      <div className="grid grid-cols-1 lg:grid-cols-2 gap-4">
        <InstructionText
          label={t('interaction.standard')}
          text={entry.standard}
        />
        <label className="min-w-0 space-y-2 text-sm">
          <span className="block font-medium text-normal">
            {content === entry.content
              ? t('interaction.effective')
              : t('interaction.proposed')}
          </span>
          <SettingsTextarea
            disabled={disabled}
            value={content ?? entry.standard}
            onChange={onChange}
            placeholder={t('interaction.none')}
            rows={content || entry.standard ? 6 : 3}
          />
        </label>
      </div>
    </fieldset>
  );
}

function ImportPreview({ edits }: { edits: InteractionEdit[] }) {
  const { t } = useTranslation('settings');
  return (
    <>
      <p role="status" className="text-sm text-normal">
        {t('interaction.preview', { count: edits.length })}
      </p>
      {edits.map(({ entry, content }) => (
        <div
          key={entry.function + entry.timing}
          className="space-y-3 border-t border-border pt-4"
        >
          <h4 className="flex flex-wrap gap-2 text-sm text-high font-medium">
            <code className="break-all">{entry.function}</code>
            {t(`interaction.${entry.timing}`)}
          </h4>
          <div className="grid grid-cols-1 lg:grid-cols-2 gap-4">
            <InstructionText
              label={t('interaction.currentMode', {
                mode: t(`interaction.${instructionMode(entry.content)}`),
              })}
              text={entry.content ?? entry.standard}
            />
            <InstructionText
              label={t('interaction.proposedMode', {
                mode: t(`interaction.${instructionMode(content)}`),
              })}
              text={content ?? entry.standard}
            />
          </div>
        </div>
      ))}
    </>
  );
}

function downloadCsv(entries: InteractionEntry[]) {
  const blob = new Blob([exportInteractionCsv(entries)], {
    type: 'text/csv;charset=utf-8',
  });
  const link = document.createElement('a');
  link.href = URL.createObjectURL(blob);
  link.download = 'lvk-interactions.csv';
  link.click();
  URL.revokeObjectURL(link.href);
}

export function InteractionSettingsSection() {
  const { t } = useTranslation('settings');
  const client = useQueryClient();
  const query = useQuery({
    queryKey,
    queryFn: () => interactionSettings(),
    retry: false,
    staleTime: Infinity,
    gcTime: 0,
  });
  const [draft, setDraft] = useState<Draft | null>(null);
  const [selection, setSelection] = useState('');
  const [pending, setPending] = useState(false);
  const busy = pending || query.isFetching;
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');
  const fileInput = useRef<HTMLInputElement>(null);
  const { setDirty } = useSettingsDirty();
  const dirty = !!draft;
  useEffect(() => {
    setDirty('interaction-editor', dirty);
    return () => setDirty('interaction-editor', false);
  }, [dirty, setDirty]);

  const current = draft?.base ?? query.data;
  if (query.error)
    return (
      <p role="alert" className="text-error">
        {t('interaction.unavailable')}
      </p>
    );
  if (!current) return <p role="status">{t('settings.general.loading')}</p>;

  const names = [
    ...new Set(current.entries.map((entry) => entry.function)),
  ].sort();
  const customized = new Set(
    current.entries
      .filter((entry) => entry.content !== null)
      .map((entry) => entry.function)
  );
  const selected =
    selection ||
    current.entries.find((entry) => entry.standard)?.function ||
    names[0];

  function edit(
    base: InteractionSettingsView,
    entry: InteractionEntry,
    content: string | null
  ) {
    const edits = draft?.edits.filter((item) => item.entry !== entry) ?? [];
    if (content !== entry.content) edits.push({ entry, content });
    setDraft(edits.length ? { base, edits, imported: false } : null);
    setNotice('');
    setError('');
  }

  async function preview(file: File, base: InteractionSettingsView) {
    setError('');
    setNotice('');
    setPending(true);
    try {
      const edits = previewInteractionCsv(
        await file.arrayBuffer(),
        base.entries
      );
      if (edits.length) setDraft({ base, edits, imported: true });
      else setNotice(t('interaction.noChanges'));
    } catch (e) {
      setError(
        e instanceof InteractionCsvError
          ? t(`interaction.csv.${e.reason}`, { row: e.row })
          : t('interaction.csv.unreadable')
      );
    } finally {
      setPending(false);
    }
  }

  async function save() {
    if (!draft) return;
    setPending(true);
    setError('');
    try {
      const saved = await interactionSettings({
        revision: draft.base.revision,
        changes: draft.edits.map(({ entry, content }) => ({
          function: entry.function,
          timing: entry.timing,
          content,
        })),
      });
      client.setQueryData(queryKey, saved);
      setDraft(null);
      setNotice(t('interaction.saved'));
    } catch (e) {
      const status = e instanceof InteractionSettingsError ? e.status : null;
      setError(
        status === 409
          ? t('interaction.conflict')
          : status === 413
            ? t('interaction.size')
            : t('interaction.saveFailed')
      );
    } finally {
      setPending(false);
    }
  }

  return (
    <>
      <SettingsCard
        title={t('interaction.title')}
        description={t('interaction.description')}
      >
        {draft?.imported ? (
          <ImportPreview edits={draft.edits} />
        ) : (
          <>
            <div className="flex items-end flex-wrap gap-3">
              <div className="min-w-0 flex-auto">
                <SettingsField
                  label={t('interaction.function')}
                  htmlFor="interaction-function"
                >
                  <SettingsSelect
                    id="interaction-function"
                    value={selected}
                    options={names.map((name) => ({
                      value: name,
                      label: draft?.edits.some(
                        ({ entry }) => entry.function === name
                      )
                        ? t('interaction.modified', { name })
                        : customized.has(name)
                          ? t('interaction.customized', { name })
                          : name,
                    }))}
                    disabled={busy}
                    onChange={setSelection}
                  />
                </SettingsField>
              </div>
              <div className="flex flex-wrap gap-2">
                <input
                  ref={fileInput}
                  type="file"
                  accept=".csv,text/csv"
                  hidden
                  onChange={(event) => {
                    const file = event.currentTarget.files?.[0];
                    event.currentTarget.value = '';
                    if (file) void preview(file, current);
                  }}
                />
                <PrimaryButton
                  variant="tertiary"
                  actionIcon={UploadSimpleIcon}
                  disabled={busy || dirty}
                  value={t('interaction.import')}
                  onClick={() => fileInput.current?.click()}
                />
                <PrimaryButton
                  variant="tertiary"
                  actionIcon={DownloadSimpleIcon}
                  disabled={busy || dirty}
                  value={t('interaction.export')}
                  onClick={() => downloadCsv(current.entries)}
                />
              </div>
            </div>
            {notice && (
              <p role="status" className="text-sm text-success">
                {notice}
              </p>
            )}
            {current.entries
              .filter((entry) => entry.function === selected)
              .map((entry) => {
                const edited = draft?.edits.find(
                  (item) => item.entry === entry
                );
                return (
                  <InstructionEditor
                    key={entry.function + entry.timing}
                    entry={entry}
                    content={edited ? edited.content : entry.content}
                    disabled={busy}
                    onChange={(value) => edit(current, entry, value)}
                  />
                );
              })}
            <p className="text-sm text-low leading-relaxed">
              {t('interaction.refresh')}
            </p>
          </>
        )}
      </SettingsCard>
      <div className="sticky bottom-0 z-20 bg-primary">
        {error && (
          <p role="alert" className="py-3 text-sm text-error">
            {error}
          </p>
        )}
        <SettingsSaveBar
          show={dirty}
          saving={busy}
          onSave={() => void save()}
          onDiscard={() => {
            setError('');
            setDraft(null);
            void query.refetch();
          }}
        />
      </div>
    </>
  );
}
