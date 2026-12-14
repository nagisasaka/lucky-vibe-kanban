import { lazy } from 'react';
import {
  ChatTextIcon,
  GearIcon,
  SpeakerHighIcon,
  GitBranchIcon,
  BuildingsIcon,
  KanbanIcon,
  MagnifyingGlassIcon,
  CpuIcon,
  PlugIcon,
  WebhooksLogoIcon,
  WrenchIcon,
} from '@phosphor-icons/react';
import type { Icon } from '@phosphor-icons/react';

const SpeechSynthesisSettingsSection = lazy(() =>
  import('./SpeechSynthesisSettingsSection').then((module) => ({
    default: module.SpeechSynthesisSettingsSection,
  }))
);

const VectorSearchSettingsSection = lazy(() =>
  import('./VectorSearchSettingsSection').then((module) => ({
    default: module.VectorSearchSettingsSection,
  }))
);

const HostPetSettingsSection = lazy(() =>
  import('./HostPetSettingsSection').then((module) => ({
    default: module.HostPetSettingsSection,
  }))
);
const GeneralSettingsSection = lazy(() =>
  import('./GeneralSettingsSection').then((module) => ({
    default: module.GeneralSettingsSection,
  }))
);
const ReposSettingsSection = lazy(() =>
  import('./ReposSettingsSection').then((module) => ({
    default: module.ReposSettingsSection,
  }))
);
const RemoteProjectsSettingsSection = lazy(() =>
  import('./RemoteProjectsSettingsSection').then((module) => ({
    default: module.RemoteProjectsSettingsSection,
  }))
);
const AgentsSettingsSection = lazy(() =>
  import('./AgentsSettingsSection').then((module) => ({
    default: module.AgentsSettingsSection,
  }))
);
const McpSettingsSection = lazy(() =>
  import('./McpSettingsSection').then((module) => ({
    default: module.McpSettingsSection,
  }))
);
const AgentToolsSettingsSection = lazy(() =>
  import('./AgentToolsSettingsSection').then((module) => ({
    default: module.AgentToolsSettingsSection,
  }))
);
const InteractionSettingsSection = lazy(() =>
  import('./InteractionSettingsSection').then((module) => ({
    default: module.InteractionSettingsSection,
  }))
);
const WebhookSettingsSection = lazy(() =>
  import('./WebhookSettingsSection').then((module) => ({
    default: module.WebhookSettingsSection,
  }))
);
const RuntimeAccessSettingsSection = lazy(() =>
  import('./RuntimeAccessSettingsSection').then((module) => ({
    default: module.RuntimeAccessSettingsSection,
  }))
);

export type SettingsSectionType =
  | 'host-pet'
  | 'speech-synthesis'
  | 'general'
  | 'execution'
  | 'vector-search'
  | 'notifications'
  | 'access'
  | 'webhooks'
  | 'account'
  | 'repos'
  | 'remote-projects'
  | 'agents'
  | 'interaction-editor'
  | 'mcp-integration'
  | 'mcp'
  | 'agent-tools';

export type SettingsSectionGroup = 'host' | 'universal';

export type SettingsSectionInitialState = {
  'host-pet': undefined;
  'speech-synthesis': undefined;
  general: undefined;
  execution: undefined;
  'vector-search': undefined;
  notifications: undefined;
  access: undefined;
  webhooks: undefined;
  account: undefined;
  repos: { repoId?: string } | undefined;
  'remote-projects': { projectId?: string } | undefined;
  agents: { executor?: string; variant?: string } | undefined;
  mcp: undefined;
  'interaction-editor': undefined;
  'mcp-integration': undefined;
  'agent-tools': undefined;
};

export interface SettingsSectionDefinition {
  id: SettingsSectionType;
  icon: Icon;
  group: SettingsSectionGroup;
  showInNavigation?: boolean;
}

export const SETTINGS_SECTION_DEFINITIONS: SettingsSectionDefinition[] = [
  { id: 'host-pet', icon: BuildingsIcon, group: 'host' },
  { id: 'general', icon: GearIcon, group: 'host' },
  { id: 'speech-synthesis', icon: SpeakerHighIcon, group: 'universal' },
  { id: 'notifications', icon: GearIcon, group: 'host' },
  { id: 'execution', icon: CpuIcon, group: 'host' },
  { id: 'vector-search', icon: MagnifyingGlassIcon, group: 'host' },
  {
    id: 'repos',
    icon: GitBranchIcon,
    group: 'host',
  },
  { id: 'agents', icon: CpuIcon, group: 'host' },
  {
    id: 'mcp',
    icon: PlugIcon,
    group: 'host',
  },
  { id: 'interaction-editor', icon: ChatTextIcon, group: 'universal' },
  { id: 'mcp-integration', icon: PlugIcon, group: 'host' },
  { id: 'agent-tools', icon: WrenchIcon, group: 'host' },
  { id: 'webhooks', icon: WebhooksLogoIcon, group: 'host' },
  { id: 'access', icon: GearIcon, group: 'universal' },
  { id: 'account', icon: GearIcon, group: 'universal' },
  { id: 'remote-projects', icon: KanbanIcon, group: 'universal' },
];

export function isHostSpecificSettingsSection(
  type: SettingsSectionType
): boolean {
  return (
    SETTINGS_SECTION_DEFINITIONS.find((section) => section.id === type)
      ?.group === 'host'
  );
}

export function renderSettingsSection(
  type: SettingsSectionType,
  initialState?: SettingsSectionInitialState[SettingsSectionType]
) {
  switch (type) {
    case 'speech-synthesis':
      return <SpeechSynthesisSettingsSection />;
    case 'execution':
    case 'notifications':
      return <GeneralSettingsSection key={type} category={type} />;
    case 'host-pet':
      return <HostPetSettingsSection />;
    case 'general':
      return <GeneralSettingsSection />;
    case 'vector-search':
      return <VectorSearchSettingsSection />;
    case 'repos':
      return (
        <ReposSettingsSection
          initialState={initialState as SettingsSectionInitialState['repos']}
        />
      );
    case 'remote-projects':
      return (
        <RemoteProjectsSettingsSection
          initialState={
            initialState as SettingsSectionInitialState['remote-projects']
          }
        />
      );
    case 'agents':
      return <AgentsSettingsSection />;
    case 'interaction-editor':
      return <InteractionSettingsSection />;
    case 'webhooks':
      return <WebhookSettingsSection />;
    case 'mcp-integration':
      return <RuntimeAccessSettingsSection />;
    case 'mcp':
      return <McpSettingsSection />;
    case 'agent-tools':
      return <AgentToolsSettingsSection />;
    default:
      return <GeneralSettingsSection />;
  }
}
