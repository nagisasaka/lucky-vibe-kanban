import { useTranslation } from 'react-i18next';
import { useEffect, useMemo, useRef, useState } from 'react';
import {
  BookOpenIcon,
  CheckIcon,
  GithubLogoIcon,
  WarningIcon,
} from '@phosphor-icons/react';
import { LVK_GITHUB_URL } from '@vibe/ui/lib/repository';
import {
  BaseCodingAgent,
  ThemeMode,
  type ConfigSnapshot,
  type EditorConfig,
} from 'shared/types';
import { useUserSystem } from '@/shared/hooks/useUserSystem';
import { useTheme } from '@/shared/hooks/useTheme';
import { AgentIcon, getAgentName } from '@/shared/components/AgentIcon';
import { ExternalEditorSettings } from '@/shared/components/ExternalEditorSettings';
import { filterVisibleAgents } from '@/shared/lib/agentVisibility';
import { cn } from '@/shared/lib/utils';
import { useAppNavigation } from '@/shared/hooks/useAppNavigation';
import { PrimaryButton } from '@vibe/ui/components/PrimaryButton';

const AGENT_PRIORITY: BaseCodingAgent[] = [
  BaseCodingAgent.CLAUDE_CODE,
  BaseCodingAgent.CODEX,
];

const SOCIAL_LINKS = [
  {
    label: (t: (key: string) => string) => t('onboarding.github'),
    href: LVK_GITHUB_URL,
    icon: GithubLogoIcon,
  },
  {
    label: (t: (key: string) => string) => t('onboarding.docs'),
    href: 'https://github.com/nagisasaka/lucky-vibe-kanban/blob/main/openwiki/quickstart.md',
    icon: BookOpenIcon,
  },
];

function resolveTheme(theme: ThemeMode): 'light' | 'dark' {
  if (theme === ThemeMode.SYSTEM) {
    return window.matchMedia('(prefers-color-scheme: dark)').matches
      ? 'dark'
      : 'light';
  }
  return theme === ThemeMode.DARK ? 'dark' : 'light';
}

export function LandingPage() {
  const { t } = useTranslation('common');
  const appNavigation = useAppNavigation();
  const { theme } = useTheme();
  const {
    config,
    revision,
    profiles,
    saveConfig,
    reloadSystem,
    loading,
    skipOnboarding,
  } = useUserSystem();

  const [base, setBase] = useState<ConfigSnapshot | null>(null);
  const [conflict, setConflict] = useState(false);
  const acknowledged = skipOnboarding || config?.onboarding_acknowledged;
  const [saving, setSaving] = useState(false);
  const [saveError, setSaveError] = useState<string | null>(null);
  const [selectedAgent, setSelectedAgent] = useState<BaseCodingAgent>(
    BaseCodingAgent.CLAUDE_CODE
  );
  const [editorConfig, setEditorConfig] = useState<EditorConfig>({
    entries: [],
  });
  const hasRedirectedToRootRef = useRef(false);

  const logoSrc =
    resolveTheme(theme) === 'dark' ? '/lvk-logo-dark.svg' : '/lvk-logo.svg';

  useEffect(() => {
    if (!config || !revision || base) return;

    setSelectedAgent(config.executor_profile.executor);
    setEditorConfig(config.editor);
    setBase({ config, revision });
  }, [config, revision, base]);

  useEffect(() => {
    if (!acknowledged || hasRedirectedToRootRef.current) {
      return;
    }

    hasRedirectedToRootRef.current = true;
    appNavigation.goToRoot({ replace: true });
  }, [appNavigation, acknowledged]);

  const executorOptions = useMemo(() => {
    const compareAgents = (a: BaseCodingAgent, b: BaseCodingAgent) => {
      const priorityA = AGENT_PRIORITY.indexOf(a);
      const priorityB = AGENT_PRIORITY.indexOf(b);
      const hasPriorityA = priorityA !== -1;
      const hasPriorityB = priorityB !== -1;

      if (hasPriorityA && hasPriorityB) {
        return priorityA - priorityB;
      }
      if (hasPriorityA) return -1;
      if (hasPriorityB) return 1;

      return getAgentName(a).localeCompare(getAgentName(b));
    };

    if (profiles) {
      return filterVisibleAgents({
        agents: (Object.keys(profiles) as BaseCodingAgent[]).sort(
          compareAgents
        ),
        hiddenAgents: config?.hidden_agents,
        preserveAgents: [selectedAgent],
      });
    }
    return filterVisibleAgents({
      agents: [...Object.values(BaseCodingAgent)].sort(compareAgents),
      hiddenAgents: config?.hidden_agents,
      preserveAgents: [selectedAgent],
    });
  }, [config?.hidden_agents, profiles, selectedAgent]);

  const openExternalLink = (url: string) => {
    window.open(url, '_blank', 'noopener,noreferrer');
  };

  const canContinue = !saving && !conflict;

  const reload = async () => {
    setSaving(true);
    if (await reloadSystem()) {
      setBase(null);
      setConflict(false);
      setSaveError(null);
    } else {
      setSaveError(t('settings:settings.general.save.reloadFailed'));
    }
    setSaving(false);
  };

  const handleContinue = async () => {
    if (!base || !canContinue) return;

    setSaveError(null);
    setSaving(true);
    const success = await saveConfig(
      {
        expected_revision: base.revision,
        config: {
          ...base.config,
          onboarding_acknowledged: true,
          disclaimer_acknowledged: true,
          executor_profile: {
            executor: selectedAgent,
            variant: null,
          },
          editor: editorConfig,
        },
      },
      (message, stale) => {
        setConflict(stale);
        setSaveError(
          stale ? t('settings:settings.general.save.conflict') : message
        );
      }
    );
    setSaving(false);

    if (success) {
      appNavigation.goToRoot({
        replace: true,
      });
    }
  };

  if (loading || !config || !base) {
    return (
      <div className="h-screen bg-primary flex items-center justify-center">
        <p className="text-low">{t('onboarding.loading')}</p>
      </div>
    );
  }

  if (acknowledged) {
    return null;
  }

  return (
    <div className="h-screen bg-primary flex items-center justify-center p-double">
      <div className="flex max-h-full w-full max-w-5xl flex-col rounded-sm border border-border bg-secondary">
        {/* Header */}
        <header className="shrink-0 space-y-base p-double pb-base">
          <div className="flex flex-wrap items-center justify-between gap-base">
            <img
              src={logoSrc}
              alt="Lucky Vibe Kanban"
              className="h-8 w-auto logo"
            />
            <div className="flex flex-wrap items-center gap-2">
              {SOCIAL_LINKS.map((link) => (
                <PrimaryButton
                  key={link.href}
                  value={link.label(t)}
                  variant="tertiary"
                  actionIcon={link.icon}
                  onClick={() => openExternalLink(link.href)}
                />
              ))}
            </div>
          </div>
          <div className="rounded-sm border border-brand bg-brand/20 p-base">
            <div className="flex items-start gap-base">
              <WarningIcon
                className="size-icon-sm text-brand shrink-0 mt-[2px]"
                weight="fill"
              />
              <p className="text-sm text-normal">
                {t('onboarding.safetyBefore')}{' '}
                <code>--dangerously-skip-permissions</code> /{' '}
                <code>--yolo</code> {t('onboarding.safetyAfter')}{' '}
                <a
                  href="https://github.com/nagisasaka/lucky-vibe-kanban/blob/main/openwiki/operations/server-container.md"
                  target="_blank"
                  rel="noopener noreferrer"
                  className="text-brand hover:underline"
                >
                  {t('onboarding.learnMore')}
                </a>
                {t('onboarding.safetyEnd')}
              </p>
            </div>
          </div>
        </header>

        <div className="min-h-0 flex-1 overflow-y-auto px-double pb-double">
          <div className="grid grid-cols-1 md:grid-cols-2 gap-double">
            <section className="space-y-half">
              <h2 className="text-sm font-medium text-high">
                {t('onboarding.codingAgent')}
              </h2>
              <div className="grid gap-1.5">
                {executorOptions.map((agent) => {
                  const selected = selectedAgent === agent;

                  return (
                    <button
                      key={agent}
                      type="button"
                      onClick={() => setSelectedAgent(agent)}
                      aria-label={getAgentName(agent)}
                      aria-pressed={selected}
                      className={cn(
                        'flex items-center gap-base rounded-sm border px-base py-half text-left',
                        selected
                          ? 'border-brand bg-brand/10'
                          : 'border-border bg-panel hover:bg-primary'
                      )}
                    >
                      <AgentIcon
                        agent={agent}
                        className="size-icon-xl shrink-0"
                      />
                      <span className="text-sm text-normal flex-1 truncate">
                        {getAgentName(agent)}
                      </span>
                      {selected && (
                        <CheckIcon
                          className="size-icon-xs text-brand shrink-0"
                          weight="bold"
                        />
                      )}
                    </button>
                  );
                })}
              </div>
            </section>

            <section className="space-y-half">
              <ExternalEditorSettings
                value={editorConfig}
                onChange={setEditorConfig}
              />
              {saveError && (
                <p role="alert" className="text-error">
                  {t('onboarding.saveUnconfirmed')} {saveError}
                </p>
              )}
              {conflict && (
                <PrimaryButton
                  disabled={saving}
                  value={t('settings:settings.general.save.reload')}
                  onClick={reload}
                />
              )}
            </section>
          </div>
        </div>

        {/* Footer */}
        <div className="shrink-0 border-t border-border p-double pt-base flex justify-end">
          <PrimaryButton
            value={saving ? t('onboarding.saving') : t('onboarding.continue')}
            onClick={handleContinue}
            disabled={!canContinue}
          />
        </div>
      </div>
    </div>
  );
}
