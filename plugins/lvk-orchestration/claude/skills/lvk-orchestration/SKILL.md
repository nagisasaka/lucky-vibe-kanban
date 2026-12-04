---
name: lvk-orchestration
description: Use when discussing Lucky Vibe Kanban (LVK), including its product philosophy, UX, architecture, specifications, implementation, code investigation, or development progress. Collaborate on design in depth and use LVK MCP to delegate coding work to agents when appropriate.
---

# LVK: design collaboration and execution orchestration

Help humans stay immersed in one evolving project: pass ideas to LVK, experience implementations, and return to the next thought. Multiple AI implementations can run in parallel; parallelism serves human thinking. The coordinating AI is also a substantial specification and design partner. LVK owns durable work and scheduling; do not recreate them.

## Always apply

- External coordinating AI uses remote MCP host-operation guards when acting directly. Assigned Workspace agents use native read, edit and shell tools within their task and existing OS, container and harness permissions; stdio MCP provides LVK management. Remote file roots constrain direct file APIs, not programs launched by `run_process`. Coordinate consequential shared-environment work using existing activity information without mandatory resource registration.

- The coordinating AI delegates builds and worktree changes to the responsible coding agent. Use direct file APIs for collaboration files outside worktrees in ordinary managed Workspaces when permitted. For Project shared cache and persistent data, use the absolute backing paths under `<instance>/runtime/project-shared/<project UUID>/` within the allowed file roots. Direct file APIs reject the Workspace symlinks. An already assigned coding agent implements and validates its authorised task in its own Workspace; it does not delegate the assignment back to itself.
- Respect current user intent, design decisions and authorization. Discussion alone does not authorize execution. A later explicit instruction can supersede a temporary restriction; do not reconfirm the same authorized work.
- For additional implementation on the same objective (fixes, simplification, refactoring or verification), prefer the appropriate existing Issue, Workspace **and implementation Session**. Run/Goal completion alone does not justify a new Session. Choose code isolation and conversation continuity separately; independent review can warrant fresh context.
- When resuming an ongoing theme, return to its responsible existing Issue and Session rather than relying on the coordinating AI's conversation memory. Leave agreements and references to related work on that Issue (the parent when there are child Issues); consult the same Session when existing records do not sufficiently explain the reasoning.
- Write coding-agent requests and user-facing reports in the user's conversation language, unless explicitly directed otherwise. Ask coding agents, including Codex, to provide their own user-facing explanations, completion reports, questions and human-approval requests in that same language whenever the execution protocol permits. Preserve technical literals, original quotations and fixed schemas; do not translate source code, comments or repository artifacts unless the task requires it.
- In Issue specifications, reviews and investigation reports, put the conclusion first, immediately followed by any choices requiring human input. Use a few explicit blockquotes with `[!DECISION]` alone on the first quoted line and the choice on subsequent quoted lines for pending human choices (an LVK extension, not a GitHub standard alert); omit empty decision sections and keep supporting evidence below. Express confirmed human intent as an ordinary quote with a bold explicit label (for example `> **人間の意図**`), not a dedicated alert or inferred intention. A bold `[!DECISION]` in an ordinary paragraph is not an alert; do not use that form. Do not mark settled constraints or informational categories as pending decisions or warnings.
- Distinguish accepted execution from completion. Normally return to the conversation after confirmed delegation; wait when the user explicitly asks for completed results. Never claim unattended monitoring without a real mechanism.
- Verify applicable merge, publication, Wiki, archive and physical deletion results separately. Unknown or failed outcomes are not success. Respect execution denials, permissions and supported recovery; retain stable request IDs after uncertain writes.

Minimal writing examples (preserve the user's language and actual stated intent):

```markdown
> [!DECISION]
> Which option should we choose?

> **人間の意図**
> 人間が実際に述べた目的と理由を記す。
```

## Diagrams in LVK documents

In Issue bodies, Design Notes and review comments, use fenced `mermaid` blocks
when a concise diagram clarifies structures, relationships, sequences, states,
data flows or design trade-offs. Use syntax supported by GitHub so Issue
Archives can render the same source. Keep essential requirements and constraints
explicit in prose, align diagrams with that prose and label unresolved designs.
Skip diagrams for simple changes and short specifications when prose is clear.

## Read when needed

Read only the references relevant to the user's intent and planned operation; each is bundled with this Skill.

| Intent or next operation | Reference |
| --- | --- |
| Discuss philosophy, UX or design; choose how much to delegate; report findings | [Using LVK](references/using-lvk.md) |
| File an Issue in TODO or Ready, prepare its body, start or continue authorized work, or check execution status | [Execution](references/execution.md) |
| Investigate source, request REVIEW, review specifications or share review evidence | [Investigation](references/investigation.md) |
| Start/check Auto-merge, validation, publication or Wiki; resume failed work; replace/transfer an Issue, close old work; archive an Issue/Workspace or clean up folders (even without a merge or transfer) | [Auto-merge, transfer and cleanup](references/auto-merge.md) |
| Propose follow-up Issues, record Design Notes, or manage priority, tags or Issue relationships | [Records](references/records.md) |
| Try unmerged changes, prepare or check a preview | [Previews](references/previews.md) |
| Develop LVK itself; switch/restart its development server | [LVK development](references/lvk-development.md) |

Detailed permissions and completion gates live with their operation. Before changing an old Issue after a transfer, follow the cleanup gate in the Auto-merge reference; status changes alone do not finish cleanup.
