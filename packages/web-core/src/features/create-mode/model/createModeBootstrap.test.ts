import { describe, expect, it, vi } from 'vitest';
import { resolveCreateModeBootstrap } from './createModeBootstrap';

vi.mock('@/shared/lib/api', () => ({
  repoApi: { getById: vi.fn() },
}));

const isValidProfile = () => true;

describe('create mode bootstrap direct folders', () => {
  it('restores a preferred direct folder from seed state', async () => {
    await expect(
      resolveCreateModeBootstrap({
        seedState: {
          preferredDirectoryPath: '  F:\\notes  ',
          preferredRepos: [{ repo_id: 'ignored-repo', target_branch: 'main' }],
        },
        isValidProfile,
      })
    ).resolves.toEqual({
      source: 'seed',
      data: { directFolderPath: 'F:\\notes' },
    });
  });

  it('restores a direct folder from a persisted create draft', async () => {
    await expect(
      resolveCreateModeBootstrap({
        seedState: null,
        scratchData: {
          message: '',
          repos: [],
          directory_path: 'F:\\notes',
          executor_config: null,
          linked_issue: null,
          attachments: [],
        },
        isValidProfile,
      })
    ).resolves.toEqual({
      source: 'scratch',
      data: { directFolderPath: 'F:\\notes' },
    });
  });

  it.each([true, false, undefined])(
    'restores persisted Issue prefill provenance %s independently of the text',
    async (issuePrefill) => {
      const { data } = await resolveCreateModeBootstrap({
        seedState: null,
        scratchData: {
          message: 'The same message in each case',
          issue_prefill: issuePrefill,
          repos: [],
          directory_path: null,
          executor_config: null,
          linked_issue: {
            issue_id: 'issue',
            remote_project_id: 'project',
            simple_id: 'TEST-1',
            title: 'Issue title',
          },
          attachments: [],
        },
        isValidProfile,
      });
      expect(data.message).toBe('The same message in each case');
      expect(data.issuePrefill).toBe(issuePrefill);
    }
  );
});
