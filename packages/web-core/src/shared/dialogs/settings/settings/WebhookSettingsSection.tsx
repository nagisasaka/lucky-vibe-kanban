import { useEffect, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { useQuery } from '@tanstack/react-query';
import type {
  SaveWebhook,
  WebhookAuth,
  WebhookDestination,
  WebhookSettings,
} from 'shared/types';
import { ConfirmDialog } from '@vibe/ui/components/ConfirmDialog';
import { PrimaryButton } from '@vibe/ui/components/PrimaryButton';
import { changeWebhook, webhookSettings } from '@/shared/lib/webhookApi';
import {
  SettingsCard,
  SettingsCheckbox,
  SettingsField,
  SettingsInput,
  SettingsSelect,
} from './SettingsComponents';
import { useSettingsDirty } from './SettingsDirtyContext';

function select(values: string[], item: string, checked: boolean) {
  return checked ? [...values, item] : values.filter((v) => v !== item);
}

function sameSelection(a: string[] | null, b: string[] | null) {
  if (!a || !b) return a === b;
  return a.length === b.length && a.every((value) => b.includes(value));
}

function WebhookEditor({
  settings,
  destination,
  saving,
  error,
  onSave,
  onCancel,
}: {
  settings: WebhookSettings;
  destination?: WebhookDestination;
  saving: boolean;
  error: string;
  onSave: (input: SaveWebhook) => void;
  onCancel: () => void;
}) {
  const { t } = useTranslation(['settings', 'common']);
  const [name, setName] = useState(destination?.name ?? '');
  const [enabled, setEnabled] = useState(destination?.enabled ?? true);
  const [url, setUrl] = useState('');
  const [auth, setAuth] = useState<WebhookAuth>(
    destination?.has_auth ? { mode: 'keep' } : { mode: 'remove' }
  );
  const [projects, setProjects] = useState<string[] | null>(
    destination ? destination.project_ids : []
  );
  const [events, setEvents] = useState(destination?.events ?? []);
  const { setDirty } = useSettingsDirty();
  const dirty =
    name !== (destination?.name ?? '') ||
    enabled !== (destination?.enabled ?? true) ||
    !!url ||
    auth.mode !== (destination?.has_auth ? 'keep' : 'remove') ||
    !sameSelection(events, destination?.events ?? []) ||
    !sameSelection(projects, destination ? destination.project_ids : []);
  useEffect(() => {
    setDirty('webhooks', dirty);
    return () => setDirty('webhooks', false);
  }, [dirty, setDirty]);

  const changeAuth = auth.mode === 'keep' && !!url;
  const valid =
    name.trim() &&
    (destination || url.trim()) &&
    !changeAuth &&
    (auth.mode !== 'replace' || (auth.name.trim() && auth.value.trim())) &&
    projects?.length !== 0 &&
    events.length > 0;
  const domains = [
    ...new Set(settings.events.map((event) => event.split('.')[0])),
  ];
  const secretClass =
    'min-h-10 w-full bg-secondary border border-border rounded-sm px-3 py-2 text-sm text-high focus:outline-none focus:ring-1 focus:ring-brand';

  return (
    <>
      <SettingsCard
        title={destination ? t('webhooks.edit') : t('webhooks.add')}
        description={destination && t('webhooks.stop')}
      >
        <fieldset disabled={saving} className="min-w-0 space-y-4">
          <SettingsField label={t('webhooks.name')} htmlFor="webhook-name">
            <SettingsInput id="webhook-name" value={name} onChange={setName} />
          </SettingsField>
          <SettingsCheckbox
            id="webhook-enabled"
            label={t('webhooks.enabled')}
            checked={enabled}
            onChange={setEnabled}
          />
          <SettingsField
            label={t('webhooks.url')}
            htmlFor="webhook-url"
            description={
              destination
                ? t('webhooks.preserve', { origin: destination.origin })
                : t('webhooks.scheme')
            }
          >
            <input
              id="webhook-url"
              type="password"
              autoComplete="new-password"
              value={url}
              onChange={(e) => setUrl(e.target.value)}
              className={secretClass}
            />
          </SettingsField>
          <SettingsField
            label={t('webhooks.auth')}
            htmlFor="webhook-auth"
            error={changeAuth ? t('webhooks.changeAuth') : null}
          >
            <SettingsSelect<WebhookAuth['mode']>
              id="webhook-auth"
              value={auth.mode}
              options={[
                ...(destination?.has_auth
                  ? [{ value: 'keep' as const, label: t('webhooks.keep') }]
                  : []),
                { value: 'remove', label: t('webhooks.none') },
                { value: 'replace', label: t('webhooks.replace') },
              ]}
              onChange={(mode) =>
                setAuth(
                  mode === 'replace'
                    ? { mode, name: 'Authorization', value: '' }
                    : { mode }
                )
              }
            />
          </SettingsField>
          {auth.mode === 'replace' && (
            <div className="grid gap-3 md:grid-cols-2">
              <SettingsField
                label={t('webhooks.header')}
                htmlFor="webhook-header"
              >
                <SettingsInput
                  id="webhook-header"
                  value={auth.name}
                  onChange={(name) => setAuth({ ...auth, name })}
                />
              </SettingsField>
              <SettingsField
                label={t('webhooks.value')}
                htmlFor="webhook-value"
              >
                <input
                  type="password"
                  autoComplete="new-password"
                  id="webhook-value"
                  value={auth.value}
                  onChange={(e) => setAuth({ ...auth, value: e.target.value })}
                  className={secretClass}
                />
              </SettingsField>
            </div>
          )}
          <fieldset className="min-w-0 space-y-3 border-t border-border pt-3 [overflow-wrap:anywhere]">
            <legend className="pr-3 text-sm font-medium text-high">
              {t('webhooks.projects')}
            </legend>
            <SettingsCheckbox
              id="webhook-all-projects"
              label={t('webhooks.allProjects')}
              checked={projects === null}
              onChange={(all) => setProjects(all ? null : [])}
            />
            {projects && (
              <div className="grid gap-2 md:grid-cols-2">
                {settings.projects.map(([id, label]) => (
                  <SettingsCheckbox
                    key={id}
                    id={`webhook-project-${id}`}
                    label={label}
                    checked={projects.includes(id)}
                    onChange={(on) => setProjects(select(projects, id, on))}
                  />
                ))}
                {projects
                  .filter(
                    (id) =>
                      !settings.projects.some(([available]) => available === id)
                  )
                  .map((id) => (
                    <SettingsCheckbox
                      key={id}
                      id={`webhook-project-${id}`}
                      label={id}
                      checked
                      onChange={() => setProjects(select(projects, id, false))}
                    />
                  ))}
              </div>
            )}
          </fieldset>
          <fieldset className="min-w-0 space-y-3 border-t border-border pt-3">
            <legend className="pr-3 text-sm font-medium text-high">
              {t('webhooks.events', { count: events.length })}
            </legend>
            <div className="flex flex-wrap gap-2">
              <PrimaryButton
                variant="tertiary"
                value={t('webhooks.selectAll')}
                onClick={() => setEvents(settings.events)}
              />
              <PrimaryButton
                variant="tertiary"
                value={t('webhooks.clear')}
                onClick={() => setEvents([])}
              />
            </div>
            <div className="grid gap-4 [overflow-wrap:anywhere] md:grid-cols-2">
              {domains.map((domain) => (
                <fieldset className="min-w-0 space-y-2" key={domain}>
                  <legend className="text-sm text-low">{domain}</legend>
                  {settings.events
                    .filter((event) => event.startsWith(`${domain}.`))
                    .map((event) => (
                      <SettingsCheckbox
                        key={event}
                        id={`webhook-${event}`}
                        label={event}
                        checked={events.includes(event)}
                        onChange={(on) => setEvents(select(events, event, on))}
                      />
                    ))}
                </fieldset>
              ))}
            </div>
          </fieldset>
        </fieldset>
      </SettingsCard>
      <div className="sticky bottom-0 space-y-2 border-t border-border bg-primary py-3">
        {error && (
          <p role="alert" className="text-sm text-error">
            {error}
          </p>
        )}
        <div className="flex flex-wrap justify-end gap-2">
          <PrimaryButton
            variant="tertiary"
            value={t('common:buttons.cancel')}
            disabled={saving}
            onClick={onCancel}
          />
          <PrimaryButton
            value={t('common:buttons.save')}
            disabled={!valid || saving}
            onClick={() =>
              onSave({
                name,
                enabled,
                url: url || null,
                auth,
                project_ids: projects,
                events,
                revision: destination?.revision ?? null,
              })
            }
          />
        </div>
      </div>
    </>
  );
}

export function WebhookSettingsSection() {
  const { t } = useTranslation(['settings', 'common']);
  const query = useQuery({
    queryKey: ['webhook-settings'],
    queryFn: webhookSettings,
    retry: false,
    gcTime: 0,
  });
  const [editing, setEditing] = useState<WebhookDestination | 'new' | null>(
    null
  );
  const [busy, setBusy] = useState(false);
  const [failure, setError] = useState<
    'webhooks.invalid' | 'webhooks.failed' | 'webhooks.conflict' | null
  >(null);
  const error = failure ? t(failure) : '';

  async function change(id: string | undefined, input: SaveWebhook | null) {
    setBusy(true);
    setError(null);
    try {
      const status = await changeWebhook(id, input);
      if (status >= 200 && status < 300) {
        setEditing(null);
        await query.refetch();
      } else if (status === 400) setError('webhooks.invalid');
      else if (status === 409) setError('webhooks.conflict');
      else setError('webhooks.failed');
    } catch {
      setError('webhooks.failed');
    } finally {
      setBusy(false);
    }
  }

  async function remove(destination: WebhookDestination) {
    if (
      (await ConfirmDialog.show({
        title: t('webhooks.delete', { name: destination.name }),
        message: t('webhooks.stop'),
        confirmText: t('common:buttons.delete'),
        cancelText: t('common:buttons.cancel'),
        variant: 'destructive',
      })) === 'confirmed'
    )
      await change(destination.id, null);
  }
  function open(item: WebhookDestination | 'new' | null) {
    setError(null);
    setEditing(item);
    if (item === null) void query.refetch();
  }

  const settings = query.data;
  if (!settings || (query.error && !editing)) {
    return query.error ? (
      <p role="alert" className="text-error">
        {t('webhooks.failed')}
      </p>
    ) : (
      <p role="status">{t('settings.general.loading')}</p>
    );
  }
  if (editing) {
    const destination = editing === 'new' ? undefined : editing;
    return (
      <WebhookEditor
        settings={settings}
        destination={destination}
        saving={busy}
        error={error}
        onSave={(input) => void change(destination?.id, input)}
        onCancel={() => open(null)}
      />
    );
  }
  const projects = new Map(settings.projects);
  return (
    <SettingsCard
      title={t('webhooks.title')}
      description={t('webhooks.description')}
    >
      {error && (
        <p role="alert" className="text-sm text-error">
          {error}
        </p>
      )}
      <PrimaryButton
        disabled={busy}
        value={t('webhooks.add')}
        onClick={() => open('new')}
      />
      {settings.destinations.map((destination) => (
        <div
          key={destination.id}
          className="flex flex-wrap items-center justify-between gap-3 border-t border-border pt-4 text-sm"
        >
          <div className="min-w-0 space-y-1 [overflow-wrap:anywhere]">
            <p className="font-medium text-high">{destination.name}</p>
            <p className="text-normal">{destination.origin}</p>
            <p className="text-low">
              {[
                destination.enabled
                  ? t('webhooks.enabled')
                  : t('webhooks.disabled'),
                destination.project_ids
                  ?.map((id) => projects.get(id) ?? id)
                  .join(', ') ?? t('webhooks.allProjects'),
                t('webhooks.events', { count: destination.events.length }),
              ].join(' · ')}
            </p>
          </div>
          <div className="flex flex-wrap gap-2">
            <PrimaryButton
              variant="tertiary"
              disabled={busy}
              value={t('common:buttons.edit')}
              onClick={() => open(destination)}
            />
            <PrimaryButton
              variant="tertiary"
              disabled={busy}
              value={t('common:buttons.delete')}
              onClick={() => void remove(destination)}
            />
          </div>
        </div>
      ))}
    </SettingsCard>
  );
}
