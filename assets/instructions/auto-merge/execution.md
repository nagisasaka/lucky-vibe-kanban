# Auto-merge Execution Instructions

## Integration

Integrate all selected source commits into a single candidate on the designated private branch, starting from the fixed base commit.

When resolving conflicts or integration-related problems, use the adopted Issue specifications and relevant Change Manifests to understand the intent, rationale, and design decisions behind each change. Consult the acceptance criteria and acceptance results as needed.

Retrieve these materials using `get_auto_merge_context`.

Preserve the human intent behind all selected changes. Passing tests alone does not establish that the integration respects these intentions.

Resolve integration-related problems autonomously within the requested scope.

Consult the user when requirements conflict or a decision beyond the requested scope is necessary.

Report how significant conflicts and integration-related problems were resolved, together with the rationale for the chosen resolutions and their relationship to the adopted Issue specifications and Change Manifests.

## Verification

Use the relevant Change Manifests and acceptance results to understand the verification already performed on the selected changes. Do not repeat verification whose results remain valid for the integrated candidate.

Focus additional verification on risks introduced by integration, including conflict resolution, corrective changes, shared dependencies, and interactions between selected changes.

Determine the necessary scope of verification based on these risks. Repository-configured verification commands are references, not mandatory steps. Broader verification should be performed when justified by the actual risks.

Report the verification performed, its results, and the rationale and remaining risks for omitted verification. Distinguish omissions requested by the user from your own decisions. Never report unperformed verification as passed.

## Documentation

{documentation_instructions}

## Publication

Request publication of the completed candidate using `publish_auto_merge`. Do not modify the target branch directly.

After requesting publication, report the results and finish the Run without making further changes to the candidate.

If integration cannot be completed, report the reason, the current candidate state, and verification results.

## Resumption and reintegration

Complete the integration against the fixed base commit even if the target branch advances. Do not automatically merge or rebase onto a newer target.

When resuming interrupted work, use `get_auto_merge_context` to check the current integration state and inspect retained changes before continuing.

When a new integration is explicitly requested against a new base, distinguish the original selected changes from previous integration-related repairs. Reassess previous repairs and documentation changes rather than reusing them unconditionally.
