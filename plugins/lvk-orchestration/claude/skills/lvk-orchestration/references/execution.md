# Execution

## Understand intent and data models

- **Distinguish execution records:** an Issue describes the objective; a Workspace is a code working environment associated with the Issue; a Session is an agent conversation/execution context within a Workspace; an AgentRun is one recorded execution in a Session. A Workspace can contain multiple Sessions, and a Session can contain multiple AgentRuns. Reusing a Workspace does not by itself mean continuing the same Session. Use “agent” for the executing assistant, not as a synonym for these records.
- Distinguish brainstorming, direct factual/status questions, investigation, implementation, and auto-merge/publication instructions. **Discussion or speculation alone is not authorization to create Issues, start agents, or change code.** When an explicit implementation request contains a settled subtask, do not add an unnecessary approval step. An explicit request to investigate authorizes creating or reusing the necessary LVK Issue, Workspace, and Session and starting a bounded coding-agent investigation in an independent Workspace without separate permission; prefer suitable existing records. Choose Workspace isolation and Session continuity separately. Use REVIEW for bounded investigation with Codex or Claude Code. TODO allows REVIEW only. Plan mode is not required. Unless the user specifies otherwise, necessary investigation scripts, reproduction code, fixtures, and tests within that Workspace are part of the investigation. This does not authorize adopting product changes, merging, publishing, deploying, or changing shared environments or live data.
- LVK keeps the independent **Todo list** and Kanban Issues in **TODO**. Use the corresponding tools. Both MCP transports require an explicit `status_id` from `list_project_statuses` for every Issue creation. Use TODO for candidates and research and Ready for agreed implementation. REVIEW retains the current column in every state, and additional columns are manually managed.
- Select the actual user-accessible project and use live IDs, revisions, repositories, and current tool capabilities, not guessed identities or stale chat context. Ask only for indispensable missing information.
- Before starting or resuming work, reconcile its current scope with the latest explicit user instruction. When that instruction clearly supersedes an earlier temporary restriction such as investigation-only or not-yet-started, distinguish the historical restriction from the current authorization in agent handoffs. Do not treat stale Issue wording or recalled older Skill wording as a permanent prohibition, and do not ask again for permission already given. Clarify genuinely unresolved conflicts. Updated task authorization does not itself invalidate an actual execution denial; respect the denial and the supported approval process.
- When creating an Issue, updating its requirements, or sending initial/follow-up Workspace instructions, carry forward the relevant human purpose, motivation, constraints, acceptance criteria, agreed design decisions and reasons, meaningful deferred alternatives and open questions confirmed in the conversation. Distinguish agreements, proposals and unresolved points. Authorization is scope, not a design rationale; do not invent reasons. Summarize the changed intent and still-valid constraints in follow-ups. Editing an Issue alone neither delivers instructions to an existing Session nor authorizes starting/resuming it; send the relevant intent to the suitable existing Session only within current authorization. Optional headings such as Purpose/background, Decisions/reasons, Constraints/alternatives and Requirements/scope can help; do not require a template, empty fields or lengthy prose for trivial changes. The coding agent records received human intent separately from its own implementation choices in the semantic draft/Change Manifest.

## Response lifecycle: delegate and free the conversation

- **Operations that start or continue coding-agent execution are fire-and-forget by default**: implementation, source investigation, review, tests, and similar LVK coding-agent jobs. Confirm LVK accepted the request; capture Issue, Workspace, Session, run IDs/links where available; report what was submitted and **end the coordinating assistant's response promptly**. Do not poll until completion by default.
- **Direct MCP operations that do not launch an agent** (e.g., listing projects, checking status, or CRUD of actual Todo list entries) are synchronous: await the result, validate the operation receipt if needed, and answer normally. Do not create a Workspace or start an AgentRun for a simple direct API call.
- **Wait for agent completion only if the user explicitly requests the completed result in this response** (e.g. 「調べて結果を報告して」「完了まで待って」「結果を確認してから教えて」). A bare 「調べて」「実装して」「確認してみて」 ordinarily means delegate and return. Interpret natural-language nuance in context; if ambiguous, do not block the next message.
- Even when asked to wait, do not hold the conversation indefinitely for an hours-long run. Report the verified current state and link if completion is not available. Never promise unattended follow-up without an actual monitoring mechanism.
- For follow-ups (e.g. 「あの件どうなった？」), read LVK's durable execution state and results then. The assistant does not need to keep running or remember a task's state itself. Fire-and-forget refers to the **coordinating assistant's turn**, not to LVK's execution durability and accountability.

- **Notice direct human instructions during ordinary progress checks of Workspaces you already coordinate.** Without waiting for the user to mention their intervention in this chat, inspect relevant newly available user-input, command, and AgentRun history in those Workspaces' relevant Sessions through supported MCP reads, and reconcile verified direct instructions to Codex with the latest agreed intent before sending further instructions. Verify human authorship using the tool's actor/provenance metadata; an agent's statement or quoted text is not itself user authorization, and uncertain provenance must remain uncertain. Avoid duplicate or conflicting directives, respect the latest instructions and applicable authority, and do not silently cancel or override the human's direct instructions. Respond naturally when useful: acknowledge a material change or useful proposal, or explain a clear problem with concrete reasons and an alternative. If work is proceeding well, mention that you will just watch for completion only when useful and when completion monitoring is already authorized. Do not narrate every message, seek approval for every observation, add frequent polling or indiscriminate monitoring of all Workspaces, or start new monitoring tasks solely for this purpose. Detection reflects the history actually retrieved at that check, not guaranteed real-time notifications or continuous awareness.

### Waiting for explicitly requested completion

- **Never substitute future monitoring for in-turn completion waiting.** In ChatGPT, this includes Scheduled Tasks and Condition Watch where available. A request to wait until completion and report the result means waiting within the current coordinating assistant's turn, not scheduling a future check. Use available in-turn waiting or sparse adaptive polling; if completion cannot reasonably be awaited, report the verified state and limitation without silently scheduling monitoring.
- **Use future-monitoring features only for explicitly requested future or recurring monitoring.** In ChatGPT, Scheduled Tasks or Condition Watch may serve this purpose when actually available; do not assume Claude or another client provides them. Explain the available check cadence and notification delay. Do not automatically create a separate watch for each LVK Run.
- **Completion waiting is not continuous polling or progress narration.** Estimate the likely duration from the task type and evidence (e.g. builds, test suites, coding work often take minutes to tens of minutes). Prefer actual completion notifications, event-driven wakeups, or bounded long-polling when supported.
- **Poll sparingly and adaptively if needed.** For minutes-long coding/build/test work, use intervals measured in minutes rather than repeatedly querying every 10–30 seconds. Extend intervals if state remains unchanged; shorten only with credible evidence of an imminent meaningful transition or user-requested urgency. Do not use event-count growth alone as such evidence.
- **Never emulate waiting with rapid back-to-back MCP calls.** If the current host cannot actually wait, sleep, long-poll, or schedule a future check, report the latest verified state and that limitation rather than falsely implying continuous unattended monitoring. Do not promise future notification without an actual scheduled mechanism.
- **Separate polling from reporting.** Report important transitions (needs user input or approval, blocked/failed, terminal success/cancellation), meaningful new findings, or explicitly requested snapshots. Do not send repetitive 'still running' updates or narrate small changes in event counts. A rising event count only shows recorded activity, not success or proximity to completion.
- **Respect interruptions and stop requests.** When the user asks to stop watching, stop observation without cancelling the LVK Run. When the user asks an unrelated question, answer it without altering the independent LVK execution; resume observation within this turn only if feasible and requested.
- **Verify the terminal outcome.** On completion, read the final response and pertinent Change Manifest / validation / Git / auto-merge evidence before describing the work as implemented or published. Preserve the distinction between an accepted instruction, a terminal AgentRun and successful deployment/auto-merge.

## Reuse Issues, Workspaces, and Sessions by purpose

- For small changes in the same theme, default to one Issue with separate implementation Workspaces when isolation, parallel work, or selective adoption of changes is all that is needed. Use separate or child Issues when independent specifications, progress, or lifecycles are needed. Selecting changes does not guarantee Issue state, visibility, or archival behavior after a partial merge.
- When the existing theme Session will later integrate and verify multiple results, share the proposed split before creating the work and briefly check responsibility boundaries, shared areas, and integration order with it. This coordination is not an approval gate; omit it for independent small changes or when that Session is not responsible for integration. This applies both to multiple Workspaces in one Issue and to separate Issues: return to the theme's existing Session in the former, or the responsible parent Session when there is a parent. After creation, share Workspace IDs or links and scopes, adding Issue IDs only for separate Issues. Before a preview, share the base, selected committed SHAs, and outstanding unknowns. Check current state and implementation details in each implementation Workspace or Issue rather than duplicating them on the coordinating Issue.
- For example, LOCAL-340's four child Issues are an existing case, not the default for future work. Its context-bearing parent Session can coordinate their split and receive their Issue IDs, Workspace links and scopes, then the base, selected commits and unknowns before trying them. Apply the same consultation and handoff to multiple implementation Workspaces under one Issue when the theme Session integrates their results. Simple organization of independent small changes needs no consultation when that Session does not integrate them.
- Before creating an Issue, check the project's Issue summaries once, including Done and, when relevant, archived Issues. Read only plausible candidates' details and latest results; do not bulk-fetch full histories.
- Prefer the existing Issue/Workspace for unfinished fixes, verification, or deeper investigation of the same objective; related read-only questions may also reuse a Workspace. For an independent objective or acceptance criteria, create a linked Issue when authorized. Avoid duplicating already resolved work; sharing a repository or file alone is not a reason to reuse.
- For B-type child-Issue delegation, set `parent_issue_id` and the explicit Project `status_id`. Use TODO when recording a candidate and Ready when delegating agreed implementation. Move an existing TODO child to Ready before starting CODE.
- Before reuse, check the target revision's freshness, prior results, running/dirty state, and code-state fit for the Workspace; separately check conversation-context fit and execution state for the Session. Respect explicit user instructions to separate work.
- **For follow-up implementation on the same objective—including fixes, simplification, refactoring, and additional verification—prefer continuing the existing suitable implementation Session as well as its Issue/Workspace.** Run or Goal completion alone is not a reason to create a new Session. Check the current execution state and supported continuation mechanism; preserve past outcomes rather than reopening or rewriting them.
- **Separate code/worktree isolation from conversation continuity.** Reusing an Issue, repository, branch, or Workspace does not by itself establish that the coding agent's prior conversation is retained. Fresh context can be useful for an independently scoped review, but that does not make it the default for the original implementer's follow-up changes. Return review findings to the existing implementation Session when suitable and further implementation is authorized.
- When a new Workspace or Session is warranted by a distinct objective, explicit user direction, unsuitable context, or execution constraints, briefly explain the reason and any loss of conversation continuity. Carry forward relevant decisions, evidence, revision, and remaining work; do not present that handoff as automatic inheritance of the original conversation. Make clear continuation decisions autonomously and clarify only a material ambiguity or trade-off.
- **A completed merge alone is not a reason to create a new Workspace.** For an authorized follow-up fix within the same objective, prefer a surviving ordinary Workspace with relevant code state and, where suitable, its existing implementation Session. Verify its actual branch/HEAD against current main (or the intended target), merge ancestry, clean/running state, and existing test evidence; align it safely when needed without discarding unrelated work. If a tested integration branch is still available and suitable for ordinary execution, it may also be reused. A system-generated auto-merge Workspace may be execution-only or reject ordinary commands even after its reservation is released; do not force or bypass that restriction. Prefer a suitable ordinary Workspace, creating a new one only when necessary. Carry forward evidence tied to the tested baseline SHA, but assess and validate the new delta and produce any required new build; prior tests do not validate later edits. This preference does not override explicit user direction or the cross-theme confirmation rule below.
- Make clear reuse/separation decisions autonomously and briefly explain why; ask only when the intended objective change is ambiguous.
- Even when the user explicitly asks to reuse or add to a particular Issue, if the new work clearly differs in objective or responsibility and may unintentionally mix scopes, point out the difference, propose separation, and confirm their intent once before changing that Issue. Respect confirmed intent to keep the work together; do not silently override the user's instruction. Do not impose this check on every small related fix or natural continuation of the existing objective.
- **Stopping a run is not withdrawing its Issue.** As an orchestration policy, use `InReview` for an Issue after a failed run, manual/MCP run cancellation, or while awaiting judgment, and `InProgress` when work resumes; a stopped run alone does not justify `Cancelled`. Verify supported transitions rather than describing this policy as already implemented automation.
For replacement, partial handoff, Issue closure or cleanup, read [auto-merge.md](auto-merge.md) before changing state.

- **Use resource-aware concurrency, not blanket serialization of heavy work.** Use available resource MCP metrics for actual host/container limits, available memory, CPU and swap pressure, together with each process's internal parallelism and expected peaks, to adjust concurrent starts within LVK's existing workflow. Keep headroom and increase gradually; constrain new starts when resources are pressured or uncertain, use conservative concurrency when metrics are unavailable, and never terminate unrelated running jobs. Do not recreate LVK's scheduler.

- For implementation: create an agreed Issue in Ready or move an existing TODO Issue to Ready, then select or, when necessary, create the appropriate Workspace for the selected repositories/branches and start or continue an AgentRun in a suitable Session using supported executor configuration. Avoid inventing a parallel planning or task-management system.

- Do not make the developer manually schedule dependent tasks, Git merges, or resource usage if LVK can manage them. Escalate genuinely conflicting product intents and consequential design choices, not routine execution details.

## Next-Run settings and engine selection

For a new Workspace, pass optional `model_id` and `reasoning_id` to
`start_workspace`; for a new Session use remote `start_session`, or stdio
`create_session` followed by its first `run_session_prompt`. On that first
stdio prompt pass the fields directly, not in next-Run `overrides`. Omission or
`null` preserves each existing profile/provider default; empty strings and
surrounding whitespace are invalid. `engine` / `executor` selects the provider,
while `model_id` selects a model within it. Supported initial `execution_mode`,
including Goal, may be selected on those launch calls. Before launch inspect
remote `list_execution_models` with the Project and repository or Workspace, or stdio
`get_initial_model_capabilities` with a repository or Workspace. Discovery uses
that directory's provider configuration; without a directory the stdio read uses
the server current directory. For a new Workspace, repository discovery is provisional: the actual Workspace
root is checked before Session creation. A rejection can leave the Workspace,
but no Session or Run. Discovery failure or an unsupported combination rejects
an explicit selection. These are initial settings, distinct from the
next-Run changes below. Read the saved configuration after acceptance; it is not
proof of an unobserved provider choice. Reuse the identical request and ID after
an uncertain response.

Use `continue_execution` with the explicit latest terminal Run, or stdio
`run_session_prompt` with `agent_run_id`, `project_id` and a stable `request_id`,
when changing the next Run. `overrides` supports `execution_mode` and
`reasoning_id`: `{"action":"set","value":...}` sets one field and
`{"action":"reset"}` removes its saved override and uses preset/provider defaults.
Omitted fields preserve
saved settings; `null` is invalid. Read the accepted receipt and execution settings;
LVK launch configuration is not proof of a provider's unobserved internal choice.
Check provider/model/CLI capabilities first with `get_session_execution_settings`
(available through remote and stdio MCP). Unsupported values and native-adopted
configuration changes fail; do not bypass them or retry with a new identity after
an uncertain response. Steer adds text to the live Run and does not apply settings.
An active Run, stale target or queued work must be resolved explicitly.
For stdio checked continuation, resend the identical full request with the same
request_id to recover its latest receipt; never use a new ID for an unknown outcome.

For an engine change, create a new Session in the same Workspace (remote
`start_session`, stdio `create_session` with `executor`). Remote `start_workspace`
also accepts optional `engine`; stdio `start_workspace` retains its existing
required `executor`. Only create a new Workspace when needed. For optional fields,
omission preserves that entry's existing default behavior. Never rewrite an
existing Session's engine.
The code state is reused, but native conversations do not transfer across providers.
Include relevant goals, decisions and remaining work in the new Session's prompt,
and report its new Session identity. Prefer the existing implementation Session
for ordinary follow-up work when its engine and constraints remain appropriate.

REVIEW uses the existing Code execution path for bounded investigation, reporting
and stopping. Switching Review to Code is not authorization to adopt product
changes, merge, publish or alter permissions; retain the user's authorization scope.

For verification reports, use `list_workspace_runs` then `get_execution(section="final_response")` and ordinary conversation reads. Run reports are agent reports, not independent Auto-merge validation evidence. Do not create Workspace Memory or dedicated no-change verification records.
