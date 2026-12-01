# Agreed Issue

When creating or materially updating requirements, use whichever headings help
summarize the actual agreement. No fixed template or empty fields are required;
omit inapplicable sections and preserve the user's terminology.

- Purpose, motivation and expected behaviour
- Agreed design decisions and reasons; meaningful deferred alternatives
- Scope and explicit exclusions
- Constraints and compatibility requirements
- Acceptance criteria and relevant verification
- Necessary unresolved decisions

A title alone is not an implementation specification. Do not include unrelated
conversation history or personal preferences. Include a source conversation link
only when the actual link is available; do not invent a ChatGPT URL.

Preserve confirmed intent when updating requirements or sending initial/follow-up instructions, distinguishing agreements, proposals and open points. Do not invent missing reasons or replace them with approval. Issue edits alone do not deliver instructions to an existing coding Session or authorize execution; include changed intent and still-valid constraints in authorized Session follow-ups. Direct conversations with the coding agent carry the same intent into its semantic draft/Change Manifest.

## Prepare a Ready Issue

When filing in Ready or moving an Issue there, make the current body sufficient
for an authorized first Run in a new Workspace. Code, Review and Plan use the
Issue as initial prompt context. Codex Goal starts with a short objective
pointing to the current specification. Use the column to record
readiness, user instruction or delegation to establish authorization, and Run
settings to select the mode. Remove boilerplate that requires another start
approval and temporary investigation-only instructions that have been superseded.
Reflect resolved prerequisites and changed decisions in the body. Keep genuine
holds, unresolved specifications and dependencies, non-goals, and still-valid
constraints. If they prevent implementation, normally keep the Issue in TODO
and clarify any conflict with an explicit column or start request. Permissions
for actions such as merging and deployment still apply.

For an authorized continuation in an existing Session, send the current request
in `prompt` and set `overrides.execution_mode` on `continue_execution` when the
mode must change. If a prior REVIEW-only instruction was temporary, identify it
as superseded by the current implementation request.
Body edits alone do not update a running Run.

| Request | Action |
| --- | --- |
| A useful follow-up comes up during discussion | Selectively propose a TODO Issue, usually at low priority. Include the known facts, open decisions, next action and links as needed. File only with explicit approval or a filing instruction. |
| Record this idea as an Issue | File in TODO only. |
| Investigate this specification | File a new Issue in TODO or keep the existing column. Run REVIEW and stop after reporting. |
| File this settled specification in Ready | Prepare the body and file in Ready only. |
| File in Ready and implement | If ready, prepare the body, file the Issue, and start implementation without another approval. |
| Implement this existing TODO as specified | If ready, remove obsolete start instructions, move it to Ready, and start or continue implementation without another approval. |
| Implement this TODO, whose required API decision is still open | Keep the open decision and any genuine hold in the body, keep the Issue in TODO, and resolve the conflict before starting. Preserve non-goals and still-valid constraints when work proceeds. |
