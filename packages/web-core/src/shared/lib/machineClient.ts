import type { SharedStorageUsage, SharedStorageKind } from 'shared/types';
import type {
  IntegrationValidationSettings,
  SaveIntegrationValidationSettings,
} from './integrationValidationSettings';
import type {
  AgentSettingOperationError,
  AgentSettingsDiscoveryQuery,
  AgentSettingsInventoryView as AgentSettingsInventory,
  AgentSettingsProfilesQuery,
  ConfirmProfileApplyRequest as ApplyConfigProfileRequest,
  ApplyNativeFileRequest,
  ApplySettingsRequest,
  AgentToolInventoryView as AgentToolInventory,
  AgentToolLocator,
  AgentToolOperationError,
  AgentToolRevealResponse,
  AgentToolView as AgentTool,
  AgentToolDefinition,
  ReadAgentToolDefinitionRequest,
  CopyAgentToolRequest,
  CopyAgentToolView as CopyAgentToolResponse,
  CopyProfileWriteRequest as CopyProfilePreviewRequest,
  ConfigProfileView as ConfigProfile,
  CreateAgentToolWriteRequest as CreateAgentToolRequest,
  ConfigSnapshot,
  UpdateConfig,
  EmbeddingStatus,
  GetMcpServerResponse,
  GitBranch,
  GitIdentity,
  GitRemote,
  RepositoryPushPreview,
  RepositoryPushReceipt,
  RepositoryPushVerification,
  GithubCredentialStatus,
  SaveGithubCredential,
  GithubCredentialTarget,
  McpServerQuery,
  NativeSettingsEditRequest,
  ReadNativeSettingsRequest,
  NativeConfigFile,
  ProfileApplyRequest as ProfileApplyPreviewRequest,
  ProfileCopyPreviewView as ProfileCopyPreview,
  Repo,
  RepositoryDocumentation,
  RepositoryWikiFiles,
  SaveRepositoryWikiFile,
  DeleteRepositoryWiki,
  RebuildRepositoryWiki,
  ConfigureDocumentation,
  SyncRepositoryWiki,
  WriteConfigProfileRequest as SaveConfigProfileRequest,
  SettingsDiff,
  SettingsPatch,
  SettingsSnapshotView as SettingsSnapshot,
  UpdateMcpServersBody,
  UpdateAgentToolWriteRequest as UpdateAgentToolRequest,
  RemoveAgentToolRequest,
  ToggleAgentToolRequest,
  UpdateRepo,
  UserSystemInfo,
  ProfilesContent,
  ReplaceProfilesRequest,
} from 'shared/types';
import type { AppRuntime } from '@/shared/hooks/useAppRuntime';
import { handleApiResponse } from './api';
import {
  makeLocalApiRequest,
  type LocalApiRequestOptions,
} from './localApiTransport';

export type MachineTarget =
  | {
      kind: 'local';
      id: 'local';
      apiHostId: null;
      label: string;
    }
  | {
      kind: 'remote';
      id: string;
      apiHostId: string;
      label: string;
    };

export interface HostEnvironment {
  hostname: string | null;
  host_display_name?: string | null;
  container: boolean;
  uptime_seconds: number | null;
  running_sessions: number | null;
  observed_at: string;
}
export interface HostDisplayName {
  host_display_name: string | null;
}
export interface MachineClient {
  getHostEnvironment: () => Promise<HostEnvironment>;
  getHostDisplayName: () => Promise<HostDisplayName>;
  saveHostDisplayName: (name: string | null) => Promise<HostDisplayName>;
  target: MachineTarget;
  queryScopeKey: readonly ['machine', string];
  getConfig: () => Promise<UserSystemInfo>;
  saveConfig: (config: UpdateConfig) => Promise<ConfigSnapshot>;
  getVectorSearchStatus: () => Promise<EmbeddingStatus>;
  regenerateVectorSearch: () => Promise<void>;
  listRepos: () => Promise<Repo[]>;
  listRepoRemotes: (repoId: string) => Promise<GitRemote[]>;
  previewRepositoryPush: (
    repoId: string,
    data: { project_id: string; remote: string; branch: string }
  ) => Promise<RepositoryPushPreview>;
  pushRepository: (
    repoId: string,
    data: { request_id: string; preview: RepositoryPushPreview }
  ) => Promise<RepositoryPushReceipt>;
  verifyRepositoryPush: (
    repoId: string,
    requestId: string
  ) => Promise<RepositoryPushVerification>;
  getSharedStorage: (projectId: string) => Promise<SharedStorageUsage>;
  clearSharedStorage: (
    projectId: string,
    kind: SharedStorageKind
  ) => Promise<SharedStorageUsage>;
  getGitIdentity: (repoId: string) => Promise<GitIdentity>;
  saveGitIdentity: (repoId: string, data: GitIdentity) => Promise<GitIdentity>;
  getGithubCredentials: (repoId: string) => Promise<GithubCredentialStatus[]>;
  saveGithubCredential: (
    repoId: string,
    data: SaveGithubCredential
  ) => Promise<void>;
  removeGithubCredential: (
    repoId: string,
    data: GithubCredentialTarget
  ) => Promise<void>;
  checkGithubCredential: (
    repoId: string,
    data: GithubCredentialTarget
  ) => Promise<void>;
  getIntegrationValidation: (
    repoId: string
  ) => Promise<IntegrationValidationSettings>;
  saveIntegrationValidation: (
    repoId: string,
    data: SaveIntegrationValidationSettings
  ) => Promise<IntegrationValidationSettings>;
  getRepositoryDocumentation: (
    repoId: string
  ) => Promise<RepositoryDocumentation>;
  getRepositoryWikiFiles: (repoId: string) => Promise<RepositoryWikiFiles>;
  saveRepositoryWikiFile: (
    repoId: string,
    data: SaveRepositoryWikiFile
  ) => Promise<RepositoryWikiFiles>;
  deleteRepositoryWiki: (
    repoId: string,
    data: DeleteRepositoryWiki
  ) => Promise<RepositoryDocumentation>;
  rebuildRepositoryWiki: (
    repoId: string,
    data: RebuildRepositoryWiki
  ) => Promise<RepositoryDocumentation>;

  configureRepositoryDocumentation: (
    repoId: string,
    data: ConfigureDocumentation
  ) => Promise<RepositoryDocumentation>;
  syncRepositoryWiki: (
    repoId: string,
    data?: SyncRepositoryWiki
  ) => Promise<RepositoryDocumentation>;
  updateRepo: (repoId: string, data: UpdateRepo) => Promise<Repo>;
  deleteRepo: (repoId: string) => Promise<void>;
  registerRepo: (data: {
    path: string;
    display_name?: string;
  }) => Promise<Repo>;
  getRepoBranches: (repoId: string) => Promise<GitBranch[]>;
  loadProfiles: (confirmedSensitiveRead?: boolean) => Promise<ProfilesContent>;
  saveProfiles: (request: ReplaceProfilesRequest) => Promise<ProfilesContent>;
  loadMcpServers: (query: McpServerQuery) => Promise<GetMcpServerResponse>;
  saveMcpServers: (
    query: McpServerQuery,
    data: UpdateMcpServersBody
  ) => Promise<void>;
  listAgentTools: (projectPath?: string) => Promise<AgentToolInventory>;
  createAgentTool: (data: CreateAgentToolRequest) => Promise<AgentTool>;
  updateAgentTool: (data: UpdateAgentToolRequest) => Promise<AgentTool>;
  removeAgentTool: (data: RemoveAgentToolRequest) => Promise<void>;
  toggleAgentTool: (data: ToggleAgentToolRequest) => Promise<AgentTool>;
  copyAgentTool: (data: CopyAgentToolRequest) => Promise<CopyAgentToolResponse>;
  revealAgentTool: (data: AgentToolLocator) => Promise<AgentToolRevealResponse>;
  readAgentToolDefinition: (
    data: ReadAgentToolDefinitionRequest
  ) => Promise<AgentToolDefinition>;
  discoverAgentSettings: (
    query?: Partial<AgentSettingsDiscoveryQuery>
  ) => Promise<AgentSettingsInventory>;
  diffAgentSettings: (data: SettingsPatch) => Promise<SettingsDiff>;
  applyAgentSettings: (data: ApplySettingsRequest) => Promise<SettingsSnapshot>;
  diffAgentSettingsNativeFile: (
    data: NativeSettingsEditRequest
  ) => Promise<SettingsDiff>;
  readAgentSettingsNativeFile: (
    data: ReadNativeSettingsRequest
  ) => Promise<NativeConfigFile>;
  applyAgentSettingsNativeFile: (
    data: ApplyNativeFileRequest
  ) => Promise<SettingsSnapshot>;
  listAgentSettingsProfiles: (
    query?: Partial<AgentSettingsProfilesQuery>
  ) => Promise<ConfigProfile[]>;
  saveAgentSettingsProfile: (
    data: SaveConfigProfileRequest
  ) => Promise<ConfigProfile | null>;
  previewAgentSettingsProfileCopy: (
    data: CopyProfilePreviewRequest
  ) => Promise<ProfileCopyPreview>;
  previewAgentSettingsProfileApply: (
    data: ProfileApplyPreviewRequest
  ) => Promise<SettingsDiff>;
  applyAgentSettingsProfile: (
    data: ApplyConfigProfileRequest
  ) => Promise<SettingsSnapshot>;
}

function getMachineRequestOptions(
  runtime: AppRuntime,
  target: MachineTarget
): LocalApiRequestOptions {
  if (runtime === 'remote' || target.apiHostId || target.kind === 'remote') {
    throw new Error('Remote Access hosts are no longer supported');
  }

  return {
    hostScope: 'none',
  };
}

async function sendMachineRequest(
  runtime: AppRuntime,
  target: MachineTarget,
  path: string,
  options: RequestInit = {}
): Promise<Response> {
  const headers = new Headers(options.headers ?? {});
  if (!headers.has('Content-Type')) {
    headers.set('Content-Type', 'application/json');
  }

  return makeLocalApiRequest(path, {
    ...options,
    headers,
    ...getMachineRequestOptions(runtime, target),
  });
}

export function createMachineClient(
  runtime: AppRuntime,
  target: MachineTarget,
  canMutate: () => boolean = () => true
): MachineClient {
  const queryScopeKey = ['machine', target.id] as const;
  const makeMachineRequest = (
    requestRuntime: AppRuntime,
    requestTarget: MachineTarget,
    path: string,
    options: RequestInit = {}
  ) => {
    if ((options.method ?? 'GET') !== 'GET' && !canMutate()) {
      return Promise.reject(
        new Error(
          'The selected Host is unavailable or changed. No settings were written.'
        )
      );
    }
    return sendMachineRequest(requestRuntime, requestTarget, path, options);
  };

  return {
    target,
    queryScopeKey,
    getHostEnvironment: async () =>
      handleApiResponse<HostEnvironment>(
        await makeMachineRequest(runtime, target, '/api/environment-info', {
          cache: 'no-store',
        })
      ),
    getHostDisplayName: async () =>
      handleApiResponse<HostDisplayName>(
        await makeMachineRequest(runtime, target, '/api/host-display-name', {
          cache: 'no-store',
        })
      ),
    saveHostDisplayName: async (host_display_name) => {
      const value = await handleApiResponse<HostDisplayName>(
        await makeMachineRequest(runtime, target, '/api/host-display-name', {
          method: 'PUT',
          body: JSON.stringify({ host_display_name }),
        })
      );
      if (
        !value ||
        !Object.prototype.hasOwnProperty.call(value, 'host_display_name') ||
        value.host_display_name !== host_display_name
      )
        throw new Error('Host display name was not saved');
      return value;
    },
    getConfig: async () =>
      handleApiResponse<UserSystemInfo>(
        await makeMachineRequest(runtime, target, '/api/info', {
          cache: 'no-store',
        })
      ),
    saveConfig: async (config) =>
      handleApiResponse<ConfigSnapshot>(
        await makeMachineRequest(runtime, target, '/api/config', {
          method: 'PUT',
          body: JSON.stringify(config),
        })
      ),
    getVectorSearchStatus: async () =>
      handleApiResponse<EmbeddingStatus>(
        await makeMachineRequest(runtime, target, '/api/vector-search/status', {
          cache: 'no-store',
        })
      ),
    regenerateVectorSearch: async () =>
      handleApiResponse<void>(
        await makeMachineRequest(
          runtime,
          target,
          '/api/vector-search/regenerate',
          { method: 'POST' }
        )
      ),
    listRepos: async () =>
      handleApiResponse<Repo[]>(
        await makeMachineRequest(runtime, target, '/api/repos')
      ),
    listRepoRemotes: async (repoId) =>
      handleApiResponse<GitRemote[]>(
        await makeMachineRequest(
          runtime,
          target,
          `/api/repos/${repoId}/remotes`
        )
      ),
    previewRepositoryPush: async (repoId, data) =>
      handleApiResponse<RepositoryPushPreview>(
        await makeMachineRequest(
          runtime,
          target,
          `/api/repos/${repoId}/push/preview`,
          { method: 'POST', body: JSON.stringify(data) }
        )
      ),
    pushRepository: async (repoId, data) =>
      handleApiResponse<RepositoryPushReceipt>(
        await makeMachineRequest(runtime, target, `/api/repos/${repoId}/push`, {
          method: 'POST',
          body: JSON.stringify(data),
        })
      ),
    verifyRepositoryPush: async (repoId, requestId) =>
      handleApiResponse<RepositoryPushVerification>(
        await makeMachineRequest(
          runtime,
          target,
          `/api/repos/${repoId}/push/${requestId}/verify`,
          { method: 'POST' }
        )
      ),
    getSharedStorage: async (projectId) =>
      handleApiResponse<SharedStorageUsage>(
        await makeMachineRequest(
          runtime,
          target,
          `/api/projects/${projectId}/shared-storage`,
          { cache: 'no-store' }
        )
      ),
    clearSharedStorage: async (projectId, kind) =>
      handleApiResponse<SharedStorageUsage>(
        await makeMachineRequest(
          runtime,
          target,
          `/api/projects/${projectId}/shared-storage/${kind}`,
          { method: 'DELETE' }
        )
      ),
    getGitIdentity: async (repoId) =>
      handleApiResponse<GitIdentity>(
        await makeMachineRequest(
          runtime,
          target,
          `/api/repos/${repoId}/git-identity`
        )
      ),
    saveGitIdentity: async (repoId, data) =>
      handleApiResponse<GitIdentity>(
        await makeMachineRequest(
          runtime,
          target,
          `/api/repos/${repoId}/git-identity`,
          { method: 'PUT', body: JSON.stringify(data) }
        )
      ),
    getGithubCredentials: async (repoId) =>
      handleApiResponse<GithubCredentialStatus[]>(
        await makeMachineRequest(
          runtime,
          target,
          `/api/repos/${repoId}/github-credentials`
        )
      ),
    saveGithubCredential: async (repoId, data) =>
      handleApiResponse<void>(
        await makeMachineRequest(
          runtime,
          target,
          `/api/repos/${repoId}/github-credentials`,
          { method: 'PUT', body: JSON.stringify(data) }
        )
      ),
    removeGithubCredential: async (repoId, data) =>
      handleApiResponse<void>(
        await makeMachineRequest(
          runtime,
          target,
          `/api/repos/${repoId}/github-credentials`,
          { method: 'DELETE', body: JSON.stringify(data) }
        )
      ),
    checkGithubCredential: async (repoId, data) =>
      handleApiResponse<void>(
        await makeMachineRequest(
          runtime,
          target,
          `/api/repos/${repoId}/github-credentials/check`,
          { method: 'POST', body: JSON.stringify(data) }
        )
      ),
    getIntegrationValidation: async (repoId) =>
      handleApiResponse<IntegrationValidationSettings>(
        await makeMachineRequest(
          runtime,
          target,
          `/api/repos/${repoId}/integration-validation`
        )
      ),
    saveIntegrationValidation: async (repoId, data) =>
      handleApiResponse<IntegrationValidationSettings>(
        await makeMachineRequest(
          runtime,
          target,
          `/api/repos/${repoId}/integration-validation`,
          {
            method: 'PUT',
            body: JSON.stringify(data),
          }
        )
      ),
    getRepositoryWikiFiles: async (repoId) =>
      handleApiResponse<RepositoryWikiFiles>(
        await makeMachineRequest(
          runtime,
          target,
          `/api/repos/${repoId}/documentation/files`
        )
      ),
    saveRepositoryWikiFile: async (repoId, data) =>
      handleApiResponse<RepositoryWikiFiles>(
        await makeMachineRequest(
          runtime,
          target,
          `/api/repos/${repoId}/documentation/files`,
          { method: 'PUT', body: JSON.stringify(data) }
        )
      ),
    deleteRepositoryWiki: async (repoId, data) =>
      handleApiResponse<RepositoryDocumentation>(
        await makeMachineRequest(
          runtime,
          target,
          `/api/repos/${repoId}/documentation/delete`,
          { method: 'POST', body: JSON.stringify(data) }
        )
      ),
    rebuildRepositoryWiki: async (repoId, data) =>
      handleApiResponse<RepositoryDocumentation>(
        await makeMachineRequest(
          runtime,
          target,
          `/api/repos/${repoId}/documentation/rebuild`,
          { method: 'POST', body: JSON.stringify(data) }
        )
      ),
    getRepositoryDocumentation: async (repoId) =>
      handleApiResponse<RepositoryDocumentation>(
        await makeMachineRequest(
          runtime,
          target,
          `/api/repos/${repoId}/documentation`
        )
      ),
    configureRepositoryDocumentation: async (repoId, data) =>
      handleApiResponse<RepositoryDocumentation>(
        await makeMachineRequest(
          runtime,
          target,
          `/api/repos/${repoId}/documentation`,
          { method: 'PUT', body: JSON.stringify(data) }
        )
      ),
    syncRepositoryWiki: async (repoId, data) =>
      handleApiResponse<RepositoryDocumentation>(
        await makeMachineRequest(
          runtime,
          target,
          `/api/repos/${repoId}/documentation/sync`,
          {
            method: 'POST',
            body: JSON.stringify(data ?? { from_commit: null }),
          }
        )
      ),
    updateRepo: async (repoId, data) =>
      handleApiResponse<Repo>(
        await makeMachineRequest(runtime, target, `/api/repos/${repoId}`, {
          method: 'PUT',
          body: JSON.stringify(data),
        })
      ),
    deleteRepo: async (repoId) =>
      handleApiResponse<void>(
        await makeMachineRequest(runtime, target, `/api/repos/${repoId}`, {
          method: 'DELETE',
        })
      ),
    registerRepo: async (data) =>
      handleApiResponse<Repo>(
        await makeMachineRequest(runtime, target, '/api/repos', {
          method: 'POST',
          body: JSON.stringify(data),
        })
      ),
    getRepoBranches: async (repoId) =>
      handleApiResponse<GitBranch[]>(
        await makeMachineRequest(
          runtime,
          target,
          `/api/repos/${repoId}/branches`
        )
      ),
    loadProfiles: async (confirmedSensitiveRead = false) =>
      handleApiResponse<ProfilesContent>(
        await makeMachineRequest(
          runtime,
          target,
          `/api/profiles?confirmed_sensitive_read=${confirmedSensitiveRead}`
        )
      ),
    saveProfiles: async (request) =>
      handleApiResponse<ProfilesContent>(
        await makeMachineRequest(runtime, target, '/api/profiles', {
          method: 'PUT',
          body: JSON.stringify(request),
          headers: {
            'Content-Type': 'application/json',
          },
        })
      ),
    loadMcpServers: async (query) => {
      const params = new URLSearchParams({
        executor: query.executor,
        confirmed_sensitive_read: String(query.confirmed_sensitive_read),
      });
      return handleApiResponse<GetMcpServerResponse>(
        await makeMachineRequest(
          runtime,
          target,
          `/api/mcp-config?${params.toString()}`
        )
      );
    },
    saveMcpServers: async (query, data) => {
      const params = new URLSearchParams({
        executor: query.executor,
        confirmed_sensitive_read: String(query.confirmed_sensitive_read),
      });
      await handleApiResponse<void>(
        await makeMachineRequest(
          runtime,
          target,
          `/api/mcp-config?${params.toString()}`,
          {
            method: 'POST',
            body: JSON.stringify(data),
          }
        )
      );
    },
    listAgentTools: async (projectPath) => {
      const params = new URLSearchParams();
      if (projectPath) params.set('project_path', projectPath);
      const query = params.size ? `?${params.toString()}` : '';
      return handleApiResponse<AgentToolInventory, AgentToolOperationError>(
        await makeMachineRequest(runtime, target, `/api/agent-tools${query}`)
      );
    },
    createAgentTool: async (data) =>
      handleApiResponse<AgentTool, AgentToolOperationError>(
        await makeMachineRequest(runtime, target, '/api/agent-tools', {
          method: 'POST',
          body: JSON.stringify(data),
        })
      ),
    updateAgentTool: async (data) =>
      handleApiResponse<AgentTool, AgentToolOperationError>(
        await makeMachineRequest(runtime, target, '/api/agent-tools', {
          method: 'PUT',
          body: JSON.stringify(data),
        })
      ),
    removeAgentTool: async (data) =>
      handleApiResponse<void, AgentToolOperationError>(
        await makeMachineRequest(runtime, target, '/api/agent-tools/remove', {
          method: 'POST',
          body: JSON.stringify(data),
        })
      ),
    toggleAgentTool: async (data) =>
      handleApiResponse<AgentTool, AgentToolOperationError>(
        await makeMachineRequest(runtime, target, '/api/agent-tools/toggle', {
          method: 'POST',
          body: JSON.stringify(data),
        })
      ),
    copyAgentTool: async (data) =>
      handleApiResponse<CopyAgentToolResponse, AgentToolOperationError>(
        await makeMachineRequest(runtime, target, '/api/agent-tools/copy', {
          method: 'POST',
          body: JSON.stringify(data),
        })
      ),
    revealAgentTool: async (data) =>
      handleApiResponse<AgentToolRevealResponse, AgentToolOperationError>(
        await makeMachineRequest(runtime, target, '/api/agent-tools/reveal', {
          method: 'POST',
          body: JSON.stringify(data),
        })
      ),
    readAgentToolDefinition: async (data) =>
      handleApiResponse<AgentToolDefinition, AgentToolOperationError>(
        await makeMachineRequest(
          runtime,
          target,
          '/api/agent-tools/read-definition',
          {
            method: 'POST',
            body: JSON.stringify(data),
          }
        )
      ),
    discoverAgentSettings: async (query = {}) => {
      const params = new URLSearchParams();
      if (query.provider) params.set('provider', query.provider);
      if (query.project_path) params.set('project_path', query.project_path);
      const suffix = params.size ? `?${params.toString()}` : '';
      return handleApiResponse<
        AgentSettingsInventory,
        AgentSettingOperationError
      >(
        await makeMachineRequest(
          runtime,
          target,
          `/api/agent-settings${suffix}`,
          { cache: 'no-store' }
        )
      );
    },
    diffAgentSettings: async (data) =>
      handleApiResponse<SettingsDiff, AgentSettingOperationError>(
        await makeMachineRequest(runtime, target, '/api/agent-settings/diff', {
          method: 'POST',
          body: JSON.stringify(data),
        })
      ),
    applyAgentSettings: async (data) =>
      handleApiResponse<SettingsSnapshot, AgentSettingOperationError>(
        await makeMachineRequest(runtime, target, '/api/agent-settings/apply', {
          method: 'POST',
          body: JSON.stringify(data),
        })
      ),
    diffAgentSettingsNativeFile: async (data) =>
      handleApiResponse<SettingsDiff, AgentSettingOperationError>(
        await makeMachineRequest(
          runtime,
          target,
          '/api/agent-settings/native-file/diff',
          {
            method: 'POST',
            body: JSON.stringify(data),
          }
        )
      ),
    readAgentSettingsNativeFile: async (data) =>
      handleApiResponse<NativeConfigFile, AgentSettingOperationError>(
        await makeMachineRequest(
          runtime,
          target,
          '/api/agent-settings/native-file/read',
          {
            method: 'POST',
            body: JSON.stringify(data),
          }
        )
      ),
    applyAgentSettingsNativeFile: async (data) =>
      handleApiResponse<SettingsSnapshot, AgentSettingOperationError>(
        await makeMachineRequest(
          runtime,
          target,
          '/api/agent-settings/native-file/apply',
          {
            method: 'POST',
            body: JSON.stringify(data),
          }
        )
      ),
    listAgentSettingsProfiles: async (query = {}) => {
      const params = new URLSearchParams();
      if (query.provider) params.set('provider', query.provider);
      const suffix = params.size ? `?${params.toString()}` : '';
      return handleApiResponse<ConfigProfile[], AgentSettingOperationError>(
        await makeMachineRequest(
          runtime,
          target,
          `/api/agent-settings/profiles${suffix}`,
          { cache: 'no-store' }
        )
      );
    },
    saveAgentSettingsProfile: async (data) =>
      handleApiResponse<ConfigProfile | null, AgentSettingOperationError>(
        await makeMachineRequest(
          runtime,
          target,
          '/api/agent-settings/profiles',
          {
            method: 'POST',
            body: JSON.stringify(data),
          }
        )
      ),
    previewAgentSettingsProfileCopy: async (data) =>
      handleApiResponse<ProfileCopyPreview, AgentSettingOperationError>(
        await makeMachineRequest(
          runtime,
          target,
          '/api/agent-settings/profiles/copy-preview',
          {
            method: 'POST',
            body: JSON.stringify(data),
          }
        )
      ),
    previewAgentSettingsProfileApply: async (data) =>
      handleApiResponse<SettingsDiff, AgentSettingOperationError>(
        await makeMachineRequest(
          runtime,
          target,
          '/api/agent-settings/profiles/apply-preview',
          {
            method: 'POST',
            body: JSON.stringify(data),
          }
        )
      ),
    applyAgentSettingsProfile: async (data) =>
      handleApiResponse<SettingsSnapshot, AgentSettingOperationError>(
        await makeMachineRequest(
          runtime,
          target,
          '/api/agent-settings/profiles/apply',
          {
            method: 'POST',
            body: JSON.stringify(data),
          }
        )
      ),
  };
}
