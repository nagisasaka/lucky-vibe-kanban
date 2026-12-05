export const versionFields = [
  'description',
  'acceptance_criteria',
  'acceptance_result',
] as const;

export type VersionField = (typeof versionFields)[number];
type VersionValues = Record<VersionField, string>;

export interface VersionMetadata {
  id: string;
  issue_id: string;
  version_number: number;
  revision: number;
  acceptance_result_updated_at: string | null;
}

export interface VersionDetail extends VersionMetadata {
  description: string | null;
  acceptance_criteria: string | null;
  acceptance_result: string | null;
}

export interface VersionDraft {
  values: VersionValues;
  base: VersionValues;
  revision: number;
  resultUpdatedAt: string | null;
}

export function changedVersionFields(
  draft: VersionDraft,
  include: readonly VersionField[] = []
): VersionField[] {
  return versionFields.filter(
    (field) =>
      include.includes(field) || draft.values[field] !== draft.base[field]
  );
}

export function receiveVersionDetail(
  detail: VersionDetail,
  draft?: VersionDraft
): VersionDraft {
  const base = {
    description: detail.description ?? '',
    acceptance_criteria: detail.acceptance_criteria ?? '',
    acceptance_result: detail.acceptance_result ?? '',
  };
  const values = { ...base };
  const hadChanges = draft ? changedVersionFields(draft) : [];
  if (draft) {
    for (const field of hadChanges) {
      values[field] = draft.values[field];
    }
  }

  const changed = versionFields.filter(
    (field) => values[field] !== base[field]
  );

  // Result writes still check the version's specification revision. Passive
  // refreshes retain observed tokens while either corresponding draft is dirty.
  return {
    values,
    base,
    revision: draft && changed.length ? draft.revision : detail.revision,
    resultUpdatedAt:
      draft && changed.includes('acceptance_result')
        ? draft.resultUpdatedAt
        : detail.acceptance_result_updated_at,
  };
}

export function versionPatch(
  draft: VersionDraft,
  fields = changedVersionFields(draft)
) {
  const patch = Object.fromEntries(
    fields.map((field) => [
      field,
      field === 'description'
        ? draft.values[field] || null
        : draft.values[field],
    ])
  );
  return {
    ...patch,
    expected_revision: draft.revision,
    ...(Object.hasOwn(patch, 'acceptance_result')
      ? { expected_acceptance_result_updated_at: draft.resultUpdatedAt }
      : {}),
  };
}

/** A completed save acknowledges its captured text and retains typing done in flight. */
export function acknowledgeVersionSave(
  latest: VersionDraft,
  captured: VersionDraft,
  saved: VersionMetadata
): VersionDraft {
  const submitted = changedVersionFields(captured);
  const base = { ...latest.base };
  for (const field of submitted) base[field] = captured.values[field];
  return {
    ...latest,
    base,
    revision: saved.revision,
    resultUpdatedAt: submitted.includes('acceptance_result')
      ? saved.acceptance_result_updated_at
      : latest.resultUpdatedAt,
  };
}
