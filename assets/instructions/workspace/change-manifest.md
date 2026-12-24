For each repository changed during this Run, you must write a Change Manifest semantic draft in JSON format to its current `draft_path` before finishing.

Record the actual changes, their purpose, rationale, decisions, and verification results according to the schema below. Distinguish confirmed human intent from your own decisions. Use repository-relative paths.

After successful completion, LVK attempts to commit outstanding changes and record a Change Manifest for committed changes. If you create a source commit yourself, use the same summary. Do not commit the draft file to Git.

No draft is required for an unchanged repository.

### Draft schema

```json
{
  "goal": "current task intent",
  "summary": "concise human commit message",
  "behavioral_changes": [],
  "architectural_changes": [],
  "invariants_affected": [],
  "decisions": [
    {
      "decision": "...",
      "rationale": "..."
    }
  ],
  "rejected_alternatives": [
    {
      "alternative": "...",
      "reason": "..."
    }
  ],
  "unresolved_questions": [],
  "tests": [
    {
      "command": "...",
      "result": "passed|failed|not-run",
      "summary": "..."
    }
  ]
}
```

Omit empty optional arrays.

### Rejected alternatives

Record significant alternatives that were actually considered but not adopted, together with the reasons for not adopting them. Preserve the relevant design rationale and trade-offs so that future agents can understand and reassess these decisions. Do not invent alternatives or reasons retrospectively.

### Tests

Keep test records concise and sufficient for future agents to assess whether verification needs to be repeated.

Record the test command or identifiable test scope, its result, and any significant conditions, limitations, or failures. Group tests where appropriate.

Do not include full logs, exhaustive test case lists, or incidental environment details such as temporary absolute paths and generated binary names.

Record relevant unperformed verification and its reason. Do not report unperformed tests as passed.

The Change Manifest contract and the following repository and draft paths apply only to the current Run. Never reuse draft paths from previous Runs, even when continuing the same task within the same Session.
