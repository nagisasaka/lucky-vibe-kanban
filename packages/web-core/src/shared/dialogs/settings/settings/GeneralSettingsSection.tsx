import { ExternalEditorSettings } from '@/shared/components/ExternalEditorSettings';
import { WebPushSettings } from '@/shared/components/web-push/WebPushSettings';
import { useCallback, useEffect, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { isEqual } from 'lodash';
import { FolderSimpleIcon, SpinnerIcon } from '@phosphor-icons/react';
import { FolderPickerDialog } from '@/shared/dialogs/shared/FolderPickerDialog';
import {
  type BaseCodingAgent,
  type Config,
  type UpdateConfig,
  DarkColorTheme,
  DEFAULT_PR_DESCRIPTION_PROMPT,
  type ExecutorProfileId,
  LightColorTheme,
  ThemeMode,
} from 'shared/types';
import { getLanguageSelection } from '@/i18n/languages';
import { toPrettyCase } from '@/shared/lib/string';
import {
  getExecutorVariantKeys,
  getSortedExecutorVariantKeys,
} from '@/shared/lib/executor';
import { filterVisibleAgents } from '@/shared/lib/agentVisibility';
import { useTheme } from '@/shared/hooks/useTheme';
import { useUserSystem } from '@/shared/hooks/useUserSystem';
import { TagManager } from '@/shared/components/TagManager';
import { useIsMobile } from '@/shared/hooks/useIsMobile';
import {
  type MobileFontScale,
  useMobileFontScale,
} from '@/shared/stores/useUiPreferencesStore';
import { cn } from '@/shared/lib/utils';
import { PrimaryButton } from '@vibe/ui/components/PrimaryButton';
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
  DropdownMenuTriggerButton,
} from '@vibe/ui/components/Dropdown';
import {
  SettingsCard,
  SettingsCheckbox,
  SettingsField,
  SettingsInput,
  SettingsSaveBar,
  SettingsSelect,
  SettingsTextarea,
} from './SettingsComponents';
import { useSettingsDirty } from './SettingsDirtyContext';
import { ColorThemeSettings } from './ColorThemeSettings';

export function GeneralSettingsSection({
  category = 'general',
}: {
  category?: 'general' | 'execution' | 'notifications';
}) {
  const { t } = useTranslation(['settings', 'common']);
  const { setDirty: setContextDirty } = useSettingsDirty();

  const isMobile = useIsMobile();
  const [mobileFontScale, setMobileFontScale] = useMobileFontScale();
  const {
    config,
    revision,
    loading,
    saveConfig,
    updateAndSaveConfig,
    reloadSystem,
    profiles,
  } = useUserSystem();

  // Keep the original value and revision together across background refetches.
  const [edit, setEdit] = useState<(UpdateConfig & { base: Config }) | null>(
    null
  );
  const draft = edit?.config ?? config;
  const [conflict, setConflict] = useState(false);
  const languageSelection = getLanguageSelection(
    draft?.language,
    t('language.browserDefault', { ns: 'common' }),
    (locale, language) =>
      t('language.unavailable', { ns: 'common', locale, language })
  );
  const [saving, setSaving] = useState(false);
  const [saveError, setSaveError] = useState<string | null>(null);
  const [success, setSuccess] = useState(false);
  const [branchPrefixError, setBranchPrefixError] = useState<string | null>(
    null
  );
  const { setTheme, setColorThemes } = useTheme();

  // Executor options for the default coding agent dropdown
  const executorOptions = profiles
    ? filterVisibleAgents({
        agents: Object.keys(profiles).sort() as BaseCodingAgent[],
        hiddenAgents: config?.hidden_agents,
        preserveAgents: [draft?.executor_profile?.executor],
      }).map((key) => ({ value: key, label: toPrettyCase(key) }))
    : [];

  const selectedAgentProfile =
    profiles?.[draft?.executor_profile?.executor || ''];
  const variantOptions = selectedAgentProfile
    ? getSortedExecutorVariantKeys(selectedAgentProfile)
    : [];
  const hasVariants = variantOptions.length > 0;

  const validateBranchPrefix = useCallback(
    (prefix: string): string | null => {
      if (!prefix) return null;
      if (prefix.includes('/'))
        return t('settings.general.git.branchPrefix.errors.slash');
      if (prefix.startsWith('.'))
        return t('settings.general.git.branchPrefix.errors.startsWithDot');
      if (prefix.endsWith('.') || prefix.endsWith('.lock'))
        return t('settings.general.git.branchPrefix.errors.endsWithDot');
      if (prefix.includes('..') || prefix.includes('@{'))
        return t('settings.general.git.branchPrefix.errors.invalidSequence');
      if (/[ \t~^:?*[\\]/.test(prefix))
        return t('settings.general.git.branchPrefix.errors.invalidChars');
      for (let i = 0; i < prefix.length; i++) {
        const code = prefix.charCodeAt(i);
        if (code < 0x20 || code === 0x7f)
          return t('settings.general.git.branchPrefix.errors.controlChars');
      }
      return null;
    },
    [t]
  );

  const handleBrowseWorkspaceDir = async () => {
    const result = await FolderPickerDialog.show({
      value: draft?.workspace_dir ?? '',
      title: t('settings.general.git.workspaceDir.dialogTitle'),
      description: t('settings.general.git.workspaceDir.dialogDescription'),
    });
    if (result) {
      updateDraft({ workspace_dir: result });
    }
  };

  const hasUnsavedChanges = edit !== null;

  // Sync dirty state to context for unsaved changes confirmation
  useEffect(() => {
    setContextDirty('general', hasUnsavedChanges);
    return () => setContextDirty('general', false);
  }, [hasUnsavedChanges, setContextDirty]);

  const updateDraft = useCallback(
    (patch: Partial<Config>) => {
      if (!config || !revision || saving) return;
      setSuccess(false);
      setEdit((prev) => {
        const base = prev?.base ?? config;
        const next = { ...(prev?.config ?? base), ...patch };
        return isEqual(next, base)
          ? null
          : {
              base,
              config: next,
              expected_revision: prev?.expected_revision ?? revision,
            };
      });
    },
    [config, revision, saving]
  );

  useEffect(() => {
    const handler = (e: BeforeUnloadEvent) => {
      if (hasUnsavedChanges) {
        e.preventDefault();
      }
    };
    window.addEventListener('beforeunload', handler);
    return () => window.removeEventListener('beforeunload', handler);
  }, [hasUnsavedChanges]);

  const reportError = (message: string, stale: boolean) => {
    setConflict(stale);
    setSaveError(stale ? t('settings.general.save.conflict') : message);
  };

  const handleSave = async () => {
    if (!edit || !draft) return;
    setSaving(true);
    setSaveError(null);
    setSuccess(false);
    try {
      const ok = await saveConfig(
        {
          config: edit.config,
          expected_revision: edit.expected_revision,
        },
        reportError
      );
      if (!ok) return;
      setTheme(draft.theme);
      setColorThemes({
        light: draft.light_color_theme ?? LightColorTheme.STANDARD,
        dark: draft.dark_color_theme ?? DarkColorTheme.STANDARD,
      });
      setEdit(null);
      setSuccess(true);
    } finally {
      setSaving(false);
    }
  };

  const handleDiscard = () => {
    setEdit(null);
    setConflict(false);
    setSaveError(null);
    setBranchPrefixError(null);
    setSuccess(false);
  };

  const reload = async () => {
    setSaving(true);
    try {
      if (await reloadSystem()) handleDiscard();
      else setSaveError(t('settings.general.save.reloadFailed'));
    } finally {
      setSaving(false);
    }
  };

  const resetOnboarding = async () => {
    setSuccess(false);
    setSaveError(null);
    setSaving(true);
    try {
      await updateAndSaveConfig(
        { onboarding_acknowledged: false },
        (message, stale) =>
          setSaveError(
            stale ? t('settings.general.save.immediateConflict') : message
          )
      );
    } finally {
      setSaving(false);
    }
  };

  if (loading) {
    return (
      <div className="flex items-center justify-center py-8 gap-2">
        <SpinnerIcon
          className="size-icon-lg animate-spin text-brand"
          weight="bold"
        />
        <span className="text-normal">{t('settings.general.loading')}</span>
      </div>
    );
  }

  if (!config) {
    return (
      <div className="py-8">
        <div className="bg-error/10 border border-error/50 rounded-sm p-4 text-error">
          {t('settings.general.loadError')}
        </div>
      </div>
    );
  }

  return (
    <>
      {/* Status messages */}
      {saveError && (
        <div className="bg-error/10 border border-error/50 rounded-sm p-4 text-error">
          <span role="alert">
            {!conflict && t('settings.general.save.error')} {saveError}
          </span>
          {conflict && (
            <PrimaryButton
              disabled={saving}
              value={t('settings.general.save.reload')}
              onClick={reload}
            />
          )}
        </div>
      )}

      {success && !hasUnsavedChanges && (
        <div className="bg-success/10 border border-success/50 rounded-sm p-4 text-success font-medium">
          {t('settings.general.save.success')}
        </div>
      )}

      {/* Appearance */}
      {category === 'general' && (
        <SettingsCard
          title={t('settings.general.appearance.title')}
          description={t('settings.general.appearance.description')}
        >
          <p className="text-xs text-low">{t('settings.scope.appearance')}</p>
          <ColorThemeSettings
            theme={draft?.theme ?? ThemeMode.SYSTEM}
            lightColorTheme={
              draft?.light_color_theme ?? LightColorTheme.STANDARD
            }
            darkColorTheme={draft?.dark_color_theme ?? DarkColorTheme.STANDARD}
            onThemeChange={(theme) => updateDraft({ theme })}
            onLightColorThemeChange={(light_color_theme) =>
              updateDraft({ light_color_theme })
            }
            onDarkColorThemeChange={(dark_color_theme) =>
              updateDraft({ dark_color_theme })
            }
          />

          <SettingsField
            label={t('settings.general.appearance.language.label')}
            description={t('settings.general.appearance.language.helper')}
          >
            <SettingsSelect
              value={languageSelection.value}
              options={languageSelection.options}
              onChange={(value) => {
                if (value !== draft?.language) updateDraft({ language: value });
              }}
              placeholder={t(
                'settings.general.appearance.language.placeholder'
              )}
            />
          </SettingsField>

          {isMobile && (
            <SettingsField
              label={t('settings.general.appearance.mobileFont.label')}
              description={t('settings.general.appearance.mobileFont.helper')}
            >
              <SettingsSelect
                value={mobileFontScale}
                options={[
                  {
                    value: 'default' as MobileFontScale,
                    label: t('settings.general.appearance.mobileFont.default'),
                  },
                  {
                    value: 'small' as MobileFontScale,
                    label: t('settings.general.appearance.mobileFont.small'),
                  },
                  {
                    value: 'smaller' as MobileFontScale,
                    label: t('settings.general.appearance.mobileFont.smaller'),
                  },
                ]}
                onChange={(value: MobileFontScale) => setMobileFontScale(value)}
              />
            </SettingsField>
          )}
        </SettingsCard>
      )}

      {category === 'general' && (
        <SettingsCard title={t('externalEditors.title')}>
          <p className="text-xs text-low">{t('settings.scope.instance')}</p>
          {draft && (
            <ExternalEditorSettings
              value={draft.editor}
              onChange={(editor) => updateDraft({ editor })}
            />
          )}
        </SettingsCard>
      )}

      {/* Default Coding Agent */}
      {category === 'execution' && (
        <SettingsCard
          title={t('settings.general.taskExecution.title')}
          description={t('settings.general.taskExecution.description')}
        >
          <p className="text-xs text-low">{t('settings.scope.instance')}</p>
          <SettingsField
            label={t('settings.general.taskExecution.executor.label')}
            description={t('settings.general.taskExecution.executor.helper')}
          >
            <div className="grid grid-cols-2 gap-2">
              <DropdownMenu>
                <DropdownMenuTrigger asChild>
                  <DropdownMenuTriggerButton
                    label={
                      draft?.executor_profile?.executor
                        ? toPrettyCase(draft.executor_profile.executor)
                        : t('settings.agents.selectAgent')
                    }
                    className="w-full justify-between"
                    disabled={!profiles}
                  />
                </DropdownMenuTrigger>
                <DropdownMenuContent className="w-[var(--radix-dropdown-menu-trigger-width)]">
                  {executorOptions.map((option) => (
                    <DropdownMenuItem
                      key={option.value}
                      onClick={() => {
                        const variants = profiles?.[option.value];
                        const variantKeys = variants
                          ? getExecutorVariantKeys(variants)
                          : [];
                        const keepCurrentVariant =
                          variantKeys.length > 0 &&
                          draft?.executor_profile?.variant &&
                          variantKeys.includes(draft.executor_profile.variant);

                        const newProfile: ExecutorProfileId = {
                          executor: option.value as BaseCodingAgent,
                          variant: keepCurrentVariant
                            ? draft!.executor_profile!.variant
                            : null,
                        };
                        updateDraft({ executor_profile: newProfile });
                      }}
                    >
                      {option.label}
                    </DropdownMenuItem>
                  ))}
                </DropdownMenuContent>
              </DropdownMenu>

              {hasVariants ? (
                <DropdownMenu>
                  <DropdownMenuTrigger asChild>
                    <DropdownMenuTriggerButton
                      label={
                        draft?.executor_profile?.variant
                          ? toPrettyCase(draft.executor_profile.variant)
                          : t('settings.general.taskExecution.defaultLabel')
                      }
                      className="w-full justify-between"
                    />
                  </DropdownMenuTrigger>
                  <DropdownMenuContent className="w-[var(--radix-dropdown-menu-trigger-width)]">
                    {variantOptions.map((variantLabel) => (
                      <DropdownMenuItem
                        key={variantLabel}
                        onClick={() => {
                          const newProfile: ExecutorProfileId = {
                            executor: draft!.executor_profile!.executor,
                            variant: variantLabel,
                          };
                          updateDraft({ executor_profile: newProfile });
                        }}
                      >
                        {toPrettyCase(variantLabel)}
                      </DropdownMenuItem>
                    ))}
                  </DropdownMenuContent>
                </DropdownMenu>
              ) : selectedAgentProfile ? (
                <button
                  disabled
                  className={cn(
                    'flex items-center justify-between w-full px-base py-half rounded-sm border border-border bg-secondary',
                    'text-base text-low opacity-50 cursor-not-allowed'
                  )}
                >
                  <span className="truncate">
                    {t('settings.general.taskExecution.defaultLabel')}
                  </span>
                </button>
              ) : null}
            </div>
          </SettingsField>
        </SettingsCard>
      )}

      {/* Git */}
      {category === 'execution' && (
        <SettingsCard
          title={t('settings.general.git.title')}
          description={t('settings.general.git.description')}
        >
          <p className="text-xs text-low">{t('settings.scope.instance')}</p>
          <SettingsField
            label={t('settings.general.git.branchPrefix.label')}
            error={branchPrefixError}
            description={
              <>
                {t('settings.general.git.branchPrefix.helper')}{' '}
                {draft?.git_branch_prefix ? (
                  <>
                    {t('settings.general.git.branchPrefix.preview')}{' '}
                    <code className="text-xs bg-secondary px-1 py-0.5 rounded">
                      {t(
                        'settings.general.git.branchPrefix.previewWithPrefix',
                        {
                          prefix: draft.git_branch_prefix,
                        }
                      )}
                    </code>
                  </>
                ) : (
                  <>
                    {t('settings.general.git.branchPrefix.preview')}{' '}
                    <code className="text-xs bg-secondary px-1 py-0.5 rounded">
                      {t('settings.general.git.branchPrefix.previewNoPrefix')}
                    </code>
                  </>
                )}
              </>
            }
          >
            <SettingsInput
              value={draft?.git_branch_prefix ?? ''}
              onChange={(value) => {
                const trimmed = value.trim();
                updateDraft({ git_branch_prefix: trimmed });
                setBranchPrefixError(validateBranchPrefix(trimmed));
              }}
              placeholder={t('settings.general.git.branchPrefix.placeholder')}
              error={!!branchPrefixError}
            />
          </SettingsField>

          <SettingsField
            label={t('settings.general.git.workspaceDir.label')}
            description={t('settings.general.git.workspaceDir.helper')}
          >
            <div className="flex gap-2">
              <div className="flex-1">
                <SettingsInput
                  value={draft?.workspace_dir ?? ''}
                  onChange={(value) =>
                    updateDraft({ workspace_dir: value || null })
                  }
                  placeholder={t(
                    'settings.general.git.workspaceDir.placeholder'
                  )}
                />
              </div>
              <PrimaryButton
                variant="tertiary"
                onClick={handleBrowseWorkspaceDir}
              >
                <FolderSimpleIcon className="size-icon-sm" weight="bold" />
                {t('settings.general.git.workspaceDir.browse')}
              </PrimaryButton>
            </div>
          </SettingsField>
        </SettingsCard>
      )}

      {category === 'execution' && (
        <SettingsCard title={t('settings.general.commits.title')}>
          <p className="text-xs text-low">{t('settings.scope.instance')}</p>
          <SettingsCheckbox
            id="manifest-in-commit-body"
            label={t('settings.general.commits.manifestBody.label')}
            description={t('settings.general.commits.manifestBody.helper')}
            checked={draft?.manifest_in_commit_body ?? false}
            onChange={(checked) =>
              updateDraft({ manifest_in_commit_body: checked })
            }
          />
          <SettingsCheckbox
            id="issue-archive-enabled"
            label={t('settings.general.commits.issueArchive.label')}
            description={t('settings.general.commits.issueArchive.helper')}
            checked={draft?.issue_archive_enabled ?? false}
            onChange={(checked) =>
              updateDraft({ issue_archive_enabled: checked })
            }
          />
        </SettingsCard>
      )}

      {/* Pull Requests */}
      {category === 'execution' && (
        <SettingsCard
          title={t('settings.general.pullRequests.title')}
          description={t('settings.general.pullRequests.description')}
        >
          <p className="text-xs text-low">{t('settings.scope.instance')}</p>
          <SettingsCheckbox
            id="pr-auto-description"
            label={t('settings.general.pullRequests.autoDescription.label')}
            description={t(
              'settings.general.pullRequests.autoDescription.helper'
            )}
            checked={draft?.pr_auto_description_enabled ?? false}
            onChange={(checked) =>
              updateDraft({ pr_auto_description_enabled: checked })
            }
          />

          <SettingsCheckbox
            id="use-custom-prompt"
            label={t('settings.general.pullRequests.customPrompt.useCustom')}
            checked={draft?.pr_auto_description_prompt != null}
            onChange={(checked) => {
              if (checked) {
                updateDraft({
                  pr_auto_description_prompt: DEFAULT_PR_DESCRIPTION_PROMPT,
                });
              } else {
                updateDraft({ pr_auto_description_prompt: null });
              }
            }}
          />

          <SettingsField
            label=""
            description={t('settings.general.pullRequests.customPrompt.helper')}
          >
            <SettingsTextarea
              value={
                draft?.pr_auto_description_prompt ??
                DEFAULT_PR_DESCRIPTION_PROMPT
              }
              onChange={(value) =>
                updateDraft({ pr_auto_description_prompt: value })
              }
              disabled={draft?.pr_auto_description_prompt == null}
            />
          </SettingsField>
        </SettingsCard>
      )}

      {category === 'notifications' && (
        <SettingsCard title={t('settings.general.notifications.webPush')}>
          <p className="text-xs text-low">{t('settings.scope.push')}</p>
          <WebPushSettings />
        </SettingsCard>
      )}

      {/* Message Input */}
      {category === 'general' && (
        <SettingsCard title={t('settings.general.messageInput.title')}>
          <p className="text-xs text-low">{t('settings.scope.readOnly')}</p>
          <SettingsField
            label={t('settings.general.messageInput.shortcut.label')}
          >
            <p className="text-sm text-normal">
              {t('settings.general.messageInput.shortcut.enterLabel')}
            </p>
          </SettingsField>
        </SettingsCard>
      )}

      {/* Task Templates */}
      {category === 'execution' && (
        <SettingsCard
          title={t('settings.general.taskTemplates.title')}
          description={t('settings.general.taskTemplates.description')}
        >
          <p className="text-xs text-low">{t('settings.scope.templates')}</p>
          <TagManager />
        </SettingsCard>
      )}

      {/* Safety */}
      {category === 'general' && (
        <SettingsCard
          title={t('settings.general.safety.title')}
          description={t('settings.general.safety.description')}
        >
          <p className="text-xs text-low">{t('settings.scope.onboarding')}</p>
          <div className="flex items-center justify-between">
            <div>
              <p className="text-sm font-medium text-normal">
                {t('settings.general.safety.onboarding.title')}
              </p>
              <p className="text-sm text-low">
                {t('settings.general.safety.onboarding.description')}
              </p>
            </div>
            <PrimaryButton
              variant="tertiary"
              value={t('settings.general.safety.onboarding.button')}
              disabled={saving || hasUnsavedChanges || conflict}
              onClick={resetOnboarding}
            />
          </div>
        </SettingsCard>
      )}

      <SettingsSaveBar
        show={hasUnsavedChanges}
        saving={saving}
        saveDisabled={!!branchPrefixError || conflict}
        onSave={handleSave}
        onDiscard={handleDiscard}
      />
    </>
  );
}

// Alias for backwards compatibility
export { GeneralSettingsSection as GeneralSettingsSectionContent };
