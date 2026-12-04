import { describe, expect, it } from 'vitest';
import {
  acknowledgeVersionSave,
  changedVersionFields,
  receiveVersionDetail,
  versionPatch,
  type VersionDetail,
} from './issue-version-drafts';

const first: VersionDetail = {
  id: 'a',
  issue_id: 'issue',
  version_number: 1,
  description: 'first',
  acceptance_criteria: 'expected',
  acceptance_result: null,
  acceptance_result_updated_at: null,
  revision: 1,
};
const resultTime = '2026-12-03T00:00:00.001Z';

describe('version drafts', () => {
  it('sends changed fields and acknowledges only the text that was submitted', () => {
    const captured = receiveVersionDetail(first);
    captured.values.description = 'edited';
    expect(versionPatch(captured)).toEqual({
      expected_revision: 1,
      description: 'edited',
    });
    const saved = { ...first, revision: 2 };
    expect(
      changedVersionFields(acknowledgeVersionSave(captured, captured, saved))
    ).toEqual([]);

    const later = {
      ...captured,
      values: {
        ...captured.values,
        description: 'second',
        acceptance_criteria: 'revised',
      },
    };
    const acknowledged = acknowledgeVersionSave(later, captured, saved);
    expect(versionPatch(acknowledged)).toEqual({
      expected_revision: 2,
      description: 'second',
      acceptance_criteria: 'revised',
    });
  });

  it('refreshes an unchanged result while preserving a body draft', () => {
    const draft = receiveVersionDetail(first);
    draft.values.description = 'my body';
    const incoming = {
      ...first,
      acceptance_result: 'external evidence',
      acceptance_result_updated_at: resultTime,
    };
    const refreshed = receiveVersionDetail(incoming, draft);
    expect(refreshed.values.acceptance_result).toBe('external evidence');
    expect(refreshed.resultUpdatedAt).toBe(resultTime);
    expect(versionPatch(refreshed)).toEqual({
      expected_revision: 1,
      description: 'my body',
    });
    refreshed.values.acceptance_result = '';
    expect(versionPatch(refreshed)).toEqual({
      expected_revision: 1,
      expected_acceptance_result_updated_at: resultTime,
      description: 'my body',
      acceptance_result: '',
    });
  });

  it('holds both tokens against concurrent changes until explicit rebase', () => {
    const draft = receiveVersionDetail(first);
    draft.values.acceptance_result = 'my review';
    const incoming = {
      ...first,
      revision: 2,
      acceptance_criteria: 'incoming criteria',
      acceptance_result: 'external evidence',
      acceptance_result_updated_at: resultTime,
    };
    const refreshed = receiveVersionDetail(incoming, draft);
    expect(refreshed.values.acceptance_criteria).toBe('incoming criteria');
    expect(versionPatch(refreshed)).toEqual({
      expected_revision: 1,
      expected_acceptance_result_updated_at: null,
      acceptance_result: 'my review',
    });
    expect(
      versionPatch(receiveVersionDetail(incoming, refreshed, true))
    ).toEqual({
      expected_revision: 2,
      expected_acceptance_result_updated_at: resultTime,
      acceptance_result: 'my review',
    });
  });
  it('observes new tokens when another editor saved the same text', () => {
    const draft = receiveVersionDetail(first);
    draft.values.acceptance_result = 'same result';
    const incoming = {
      ...first,
      revision: 2,
      acceptance_criteria: 'incoming criteria',
      acceptance_result: 'same result',
      acceptance_result_updated_at: resultTime,
    };
    const refreshed = receiveVersionDetail(incoming, draft);
    expect(changedVersionFields(refreshed)).toEqual([]);
    refreshed.values.acceptance_result = 'next result';
    expect(versionPatch(refreshed)).toEqual({
      expected_revision: 2,
      expected_acceptance_result_updated_at: resultTime,
      acceptance_result: 'next result',
    });
  });
});
