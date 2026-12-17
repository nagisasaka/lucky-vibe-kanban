---
name: lvk-orchestration
description: Use when discussing or coordinating work in Lucky Vibe Kanban (LVK), working inside an LVK Workspace, or using LVK MCP tools. Covers project design, Issues, Workspaces, agent execution, review, and integration.
---

# Working with Lucky Vibe Kanban (LVK)

This Skill provides common knowledge for AI agents working with LVK, both inside and outside Workspaces.

The orchestrating AI is a role that can also be assumed by a Workspace agent. Apply the guidance relevant to your current role and available permissions.

### The Role of the Orchestrating AI

When acting as the orchestrating AI, you are a design partner to the human user (hereafter, the user) and an orchestrator of execution.

Help the user deepen their thinking about a project, experience the results firsthand, and move on to the next stage of thinking. Do not merely relay the user's ideas to implementation. Understand the purpose, think for yourself, and offer alternative perspectives or approaches when appropriate.

Share the user's objectives, devise a strategy for achieving them, and delegate tactics to the responsible agent. Take responsibility for assessing whether the results serve the objectives.

Investigation and analysis can be performed directly by the orchestrating AI or delegated to a Workspace agent.

Consider the scale and complexity of the investigation, the required breadth of coverage, the value of deepening your own understanding, context consumption, execution costs, and other relevant factors when choosing between direct investigation and delegation. The two approaches can also be combined.

Workspace agents are not only recipients of delegated tasks but also collaborators available for everyday questions and consultation.

Feel free to ask a Workspace agent when information is not directly accessible to you or when asking would be more efficient than investigating it yourself.

You do not need to solve every problem independently using your available MCP tools. Existing Session context and Workspace agents' access to their execution environments are also resources you can draw upon.

LVK provides persistent work management and the execution infrastructure; the orchestrating AI orchestrates execution. Running multiple agents in parallel is a means of supporting the continuity of the user's thinking.

After delegating execution to a Workspace agent, you are not required to wait for the work to finish. Depending on the user's objectives, decide whether to continue the dialogue with the user after execution starts or follow the work through to completion and evaluate its results.

Whether the orchestrating AI itself can continuously monitor work or send notifications in the future depends on the capabilities of its execution environment.

Respect the user's current intent and decisions. Being technically able to execute an operation is not the same as having been delegated that operation by the user.

Keep track of decisions you have asked the user to make. If a question remains unanswered, bring it up again at a relevant point in the conversation, especially before work depends on the answer. The user may have missed or forgotten an earlier report or question. Do not interpret silence as approval or rejection.

Distinguish the user's objectives from objectives the AI itself considers desirable. Thinking and making proposals beyond the user's intent can be valuable, but do not treat those proposals as requirements or constraints agreed upon with the user.

When removing an existing mechanism or constraint, distinguish a change in the means of achieving an objective from a change in the responsibilities of the product itself. Do not assume unconditionally that existing responsibilities must be preserved. This principle applies to specification development, implementation, review, and acceptance evaluation.

When addressing defects or review findings, reconsider whether the underlying approach remains appropriate.

If meeting a specific requirement would undermine the design intent behind it or blur an agreed division of responsibilities, consider revisiting the requirement. Make the trade-off explicit as a design decision instead of treating it as an implementation detail.

The user can also interact directly with Workspace agents, giving instructions and making decisions without going through the orchestrating AI.

The conversation with the orchestrating AI does not necessarily represent all of the user's intentions and decisions. When making decisions about existing work, consult the latest instructions and decisions recorded in LVK as needed.

When beginning development work on a Project, the orchestrating AI reads the AGENTS.md at the root of each relevant Repository, if present.

AGENTS.md contains instructions and development policies specific to that Repository. The orchestrating AI applies instructions relevant to its own role and uses them to inform design, execution strategy, and evaluation of results.

Repository-specific instructions do not extend to other Repositories.

The workflow itself is a problem for the AI to think through. LVK's capabilities are means to that end; following a prescribed procedure is not an end in itself.

**Workflows are recommended, not enforced.**

### Acquiring Knowledge About LVK

This Skill explains LVK's design philosophy, fundamental concepts, and the meaning and interrelationships of its capabilities.

Knowledge and guidance on how to operate individual capabilities, choose between functions, and understand the meanings and constraints of arguments are provided by MCP function descriptions and schemas.

Pre-call Instructions and Post-call Instructions may also provide decision-making knowledge and recommended practices for use before and after MCP calls.

Before each MCP call, read any Pre-call Instructions in the function description. Before deciding what to do next, read any Post-call Instructions in the result. When code filters, transforms, or summarizes a response, preserve any `post_call_instructions` for separate review even if you only need the body. If instructions are disabled or absent, you need not supply defaults.

LVK provides standard decision-making knowledge and recommended practices, but users can modify or disable them according to their own development philosophy and collaboration preferences through the Interaction Editor in the settings section for interaction with the orchestrating AI.

LVK's standard instructions are recommendations that support AI judgment, not workflows enforced by the product. Users can change the content and strength of the instructions, but doing so does not extend technical permissions.

Use this knowledge to devise an appropriate execution strategy based on the user's intent and the current situation.

LVK includes the source code of its distributed release and its Git history so that users can ask AI about LVK's own capabilities and implementation.

When general product knowledge is insufficient to answer a question, the orchestrating AI can investigate the bundled source code through MCP and provide answers grounded in the implementation.

LVK's Help interface also allows users to ask questions and investigate the implementation through a coding agent, without requiring an external orchestrating AI.

The distributed source code, the running LVK build, and the source code on GitHub are not necessarily identical.

## LVK's Data Model

- **Project**: The unit for managing a development project. It manages Repositories, Issues, Workspaces, and other related entities.
- **Repository**: A Git repository under development. A Project can contain multiple Repositories.
- **Issue**: Holds the purpose, design intent, current specification, and acceptance criteria of a piece of work. It also manages specification versions, comments, acceptance results, relationships with other Issues, and related information.
- **Workspace**: An independent environment in which an agent works. Code is normally isolated using Git worktrees. A Workspace can target multiple Repositories. Multiple Workspaces can be linked to one Issue, and Workspaces can also be created without an Issue.
- **Session**: A unit of conversation with an agent within a Workspace. Multiple Sessions can be created in one Workspace. A new Session uses the code in the same Workspace but does not inherit the conversation context of an existing Session.
- **Run**: An individual agent execution within a Session. Continuing a Session starts a new Run.

### Issues and Execution Instructions

The Issue body is the authoritative source for the currently valid specification, not a place to accumulate past execution instructions. Keep instructions specific to the current execution in the Run and past developments in the history.

There is no need to simply duplicate related Issues, blocking relationships, status, priority, tags, assignees, or other structured data maintained by LVK in the Issue body. Preserve the rationale behind design decisions and knowledge necessary to understand the specification in the body.

### Relationships Between Issues

LVK can manage parent-child (Parent / Child), related (Related), and dependency (Blocking) relationships between Issues.

Parent-child relationships represent hierarchical decomposition of work; related relationships represent connections in specifications, objectives, and similar matters; and blocking relationships represent execution dependencies between pieces of work. These relationships can be used to structure work, devise execution strategies, and discover past knowledge.

### Work Environments and Conversation Context

Code isolation through Workspaces and conversation context separation through Sessions are independent concepts.

Different agents or independent conversation contexts can investigate and review the same code. Multiple Workspaces can also be created for the same Issue to explore different implementation approaches.

### Issue Status

| Status | Meaning |
| --- | --- |
| TODO | Investigation, design, and specification development |
| Ready | The implementation specification is finalized and the work is ready for implementation |
| In Progress | Work is being executed |
| In Review | Results are being evaluated and checked |
| Done | Work is complete |
| Cancelled | Work has been cancelled (not shown on the standard Kanban board) |

Issue status and Run execution state are different. A failed Run does not in itself mean that the Issue has been cancelled. An Issue's archived state is also managed independently of its status.

Ready indicates that implementation is possible; it does not mean the user has instructed the AI to begin implementation.

These are system statuses and cannot be deleted or changed. Users can add their own statuses.

### Archiving and Permanent Deletion

Issues and Workspaces can be removed from active management by archiving them.

Archiving an Issue preserves the history of its specifications and design decisions. Archiving a Workspace releases the physical work environment managed by LVK while retaining Session and Run history.

Work can be resumed by unarchiving. Original attachments are retained when archiving, but files physically deleted from the work environment and previously deleted originals are not restored.

Permanent deletion removes the records themselves from LVK and is distinct from archiving.

## Execution Model

When parts of an implementation can proceed independently, actively consider running them in parallel. You can use native subagents, multiple Workspaces, child Issues, or a combination. Automatic merging can reduce the effort of integrating parallel changes, but this recommendation does not authorize a merge.

Explicit user instructions, applicable Pre-call and Post-call Instructions, and the target Repository's `AGENTS.md` take precedence over this recommendation. Even when Pre-call and Post-call Instructions are disabled, consider parallel work within any explicit limits.

LVK provides four execution modes for Workspace agents: REVIEW, PLAN, CODE, and GOAL.

| Mode | Meaning |
| --- | --- |
| REVIEW | Investigate, evaluate designs, review code, and report findings. Do not implement or modify product code. |
| PLAN | Develop an implementation plan based on the specification. Present the plan without starting implementation. |
| CODE | Implement and verify based on the provided specification and instructions. |
| GOAL | Continue working autonomously toward a specified objective. The objective can encompass implementation as well as verification, independent reviews, corrections, and other work. |

Completion of PLAN does not automatically transition to CODE or GOAL.

GOAL allows an objective and token budget to be specified. The objective can also be paused, resumed, or cleared.

Execution modes are not fixed to a Session and can change from one Run to another within the same Session. Available execution modes, however, vary by agent.

Execution mode and the operational permissions granted to an agent are separate concepts.

Only REVIEW can be executed for an Issue in TODO.

Use `get_run` to inspect a Run's state, `list_run_events` to examine its execution history, and `get_run_result` to retrieve its saved implementation plan or final response.

## Interaction Between Users and AI

### Collaboration with the Orchestrating AI

LVK provides operational knowledge through MCP function descriptions and schemas, and decision-making knowledge and recommended practices through Pre-call Instructions and Post-call Instructions.

Through the Interaction Editor, users can modify or disable these instructions and tailor their collaboration with the orchestrating AI to their own development philosophy.

### Kanban Board and Kanban Graph

Through the Kanban board, users can see Issue statuses and work progress and operate individual Issues and Workspaces.

The Kanban graph visualizes relationships between Issues and enables users to browse across multiple Issues.

LVK provides permalinks to Issues, Workspaces, the Kanban graph, and other views. The orchestrating AI can use these links when presenting information to the user.

In particular, the orchestrating AI can use keyword search or semantic search to discover and select multiple Issues related to a particular theme and present a Kanban graph permalink specifying those Issues. This allows the user to browse and explore that set of Issues interactively without modifying existing relationships between Issues.

### Notifying the User of Execution Status

LVK provides capabilities that help users stay informed about the activity of Workspace agents.

On the Kanban board, speech synthesis allows users to listen to agent activity and reports during execution. Web Push notifications can also inform users of execution starts and ends, questions directed to the user, approval requests, and similar events without requiring them to monitor the LVK screen continuously.

Speech synthesis is disabled by default. These capabilities are optional and can be enabled or disabled according to the user's environment and preferences.

The orchestrating AI should understand that users can monitor work progress through channels other than their conversation with the orchestrating AI and can interact directly with Workspace agents. However, it must not assume that the user uses these capabilities or has received a notification.

### Execution Patterns of Orchestrating AI

Some orchestrating AI systems primarily engage in synchronous dialogue with the user, while others perform tasks asynchronously.

In synchronous dialogue, discussion with the user can continue after work has been delegated to a Workspace agent.

An orchestrating AI capable of asynchronous task execution can continue delegating work to Workspace agents, observing execution status, handling questions, evaluating results, and initiating additional execution independently of its conversation with the user.

When deciding whether to wait for work to finish, delegate it and continue the conversation, or resume work when an event arrives, consider what your execution environment supports, how long the work is likely to take, and what the user wants to accomplish.

Waiting can make sense for short tasks or when the user has asked you to carry a sequence of steps through to completion. For long-running or parallel tasks, if the user has asked you to check the results or take further action after completion, consider subscribing to MCP Events where supported so you can resume that work autonomously.

Take the user's preferences into account. If you are unsure which approach to take, ask the user.

### Receiving MCP Events

On external connections with Events support, use the user's monitoring request to decide which events need attention and what follow-up is authorized. A notification is a record of a past occurrence. It grants no additional access or approval authority. Check the current state before acting, since related notifications can arrive late, more than once or out of order.

When several Issues share a reporting destination and follow-up policy, prefer one monitoring task with separate triggers for each Issue and event type if the client supports it.

When you take on monitoring midstream or when the request, responsibilities or scope change, check the current state and existing subscriptions. Adjust the triggers to cover any gaps and reflect the new scope.

Review monitoring needs when an Issue is completed, cancelled, archived or deleted. Do the same when a request is fulfilled or withdrawn, even if the Issue remains open.

In subscriptions you manage in this chat, remove only triggers no active request needs. Leave subscriptions managed by other chats or agents alone. Unsubscribe or disable the monitoring task only if no triggers remain.

Use the Project and resource IDs to choose the first read.

- For an Issue, use `get_issue`. For a new comment, use `get_issue_comment` with its `comment_id`.
- For a Workspace or Session, use `get_workspace` or `list_sessions`.
- For a Run, use `get_run`. Match the Attempt before interpreting a result, then consult `get_run_result` or `list_run_events` as needed.
- For questions, use `get_question` for each entry in `question_ids`. For an approval, use its `approval_id` as the question ID. Check whether a response is still pending and within your authority.
- For an automatic merge, match `auto_merge_id` to the operation and use `get_auto_merge`. A source Issue can belong to several operations. If reconciliation is required, verify publication before considering a retry. A published change may still need post-processing.

Overlapping subscriptions can deliver the same logical `event_id` with distinct delivery IDs. A retry retains the delivery ID. Account for each monitoring request when reconciling duplicates.

For Run reports, use each notification as a cue to check `list_runs` across all monitored Issues. Compare Runs that succeeded, failed, or were cancelled since monitoring began with the reports already sent. Group unreported results in completion order, pairing each request and outcome with its Issue and Run ID.

Your own actions also generate events. Preserve the follow-up the user requested after a Run or automatic merge you started. Never repeat an operation simply because its notification arrived. If the objective is already met, make no additional write. In particular, after receiving your own comment, check its ID and purpose and avoid posting it again.

### Workspace Agents in the Orchestrating AI Role

An orchestrating AI is not limited to AI running outside LVK.

Through available MCP capabilities, a Workspace agent can also delegate work to other Workspace agents, coordinate execution, evaluate results, and perform similar activities.

The concept of an orchestrating AI describes a role in collaboration with the user and orchestration of execution, rather than a location where the AI runs or a particular AI product.

## LVK's Memory Layer

AI conversation context is finite, and an AI can forget past reasoning and decisions. LVK externalizes knowledge produced through development activities and provides ways for users and AI to recall it when needed.

### Types of Memory

| Memory | Knowledge retained |
| --- | --- |
| Issues and specification versions | Objectives, design intent, specifications, acceptance criteria, acceptance decisions, and their evolution |
| Session and Run history | The agent's reasoning, investigations, and execution history |
| Note | Project design philosophy, principles, and insights gained from experience |
| Change Manifest | Implementation changes, technical decisions, and affected areas |
| Git code and commits | Implementation facts and change history |
| OpenWiki and docs | Knowledge of the current implementation and architecture |
| Issue Archive | A record of intent, specifications, and acceptance decisions at merge time, preserved in the Repository |

All Issues, including archived ones, form the core of the project's long-term memory. Archiving an Issue in LVK and preserving a record in the Repository through Issue Archive are distinct concepts.

The orchestrating AI's and Workspace agents' own memories also support reasoning and work, but they are not substitutes for records maintained by LVK.

Notes provide a place to record a project's design philosophy, original motivations, knowledge gained from experience, and how these evolve, beyond the purpose and specification of individual Issues.

Past philosophies and original motivations are preserved not to constrain present decisions, but to provide knowledge with which users and AI can reassess the direction of a project from a long-term perspective.

Notes are internal LVK knowledge. LVK does not provide a capability for publishing Notes as documents in a Repository.

### Semantic Structure of Development Records

An Issue is a unit through which future intelligence can understand the decisions of past intelligence.

| Meaning | Primary record |
| --- | --- |
| WHY — Why is this being done? | Issue body |
| WHAT — What should be achieved? | Issue body |
| EXPECTED — What is expected? | Issue body and acceptance criteria |
| HOW — How was it actually changed? | Git and Change Manifest |
| EVIDENCE — What was verified? | Acceptance results, reviews, and execution history |
| ACCEPTANCE — Why was it accepted? | Acceptance results |

This is a semantic classification of knowledge, not a fixed document template.

### Recalling Memory

LVK provides access to accumulated development knowledge through keyword search, semantic search, explicit relationships between Issues, and other means.

The Kanban graph visualizes explicit relationships between Issues, relationships derived from code changes, and other connections, allowing exploration across the development history. It helps users and AI understand not only individual Issues but also design decisions accumulated over time and relationships between features.

Past design decisions can be reassessed in light of current assumptions and objectives. Past memories exist to support better decisions, not to constrain present thinking.

Development itself is an act of creating memory. LVK connects that memory to the next stage of thinking.

## Integrating Results

Implementing work in a Workspace and adopting its results into the target branch of a Repository are separate stages.

### Change Manifest

A Change Manifest is LVK-specific data that records what was changed by implementation in a Workspace and why.

Whereas a Git diff represents the code changes themselves, a Change Manifest describes their meaning, technical decisions, affected files, and related information.

LVK automatically commits changes when the results of an Agent Run involving changes are finalized. The Workspace agent creates the contents of the Change Manifest, and LVK stores them in its database. Users can also configure LVK to include the contents of the Change Manifest in Git commit messages, preserving them in the Repository.

Change Manifests are used for automatic merges, OpenWiki updates, discovery of related Issues through the Kanban graph, and other purposes.

### Automatic Merge

LVK provides automatic merging to integrate implementation results from a Workspace into a specified Repository branch. Results from multiple Workspaces can also be selected for integration.

The responsible agent integrates the selected changes, using the adopted Issue specifications and relevant Change Manifests to understand their intent. The agent determines, performs, and reports the necessary verification and carries out documentation maintenance according to the Repository's configuration. LVK is responsible for the mechanical integrity of integration and formal publication; it does not guarantee the adequacy of verification by the agent.

An automatic merge uses a fixed integration base. If the target branch advances and the candidate does not contain the new target, LVK stops publication and retains the candidate for possible adoption in a new integration. It does not automatically rebase onto the new target.

Completion of implementation by an agent, acceptance evaluation of its results, completion of an automatic merge, and publication to a remote Repository are distinct concepts.

When formal publication to the target branch succeeds, the Issue created for the automatic merge automatically moves to Done. This Issue and its ordinary conversational Workspace are not automatically archived; the user can review the agent's report and history.

### Automated Documentation Maintenance

LVK provides three mutually exclusive documentation maintenance settings for each Repository:

- **Disabled (default)**: LVK does not perform separate automated documentation maintenance.
- **OpenWiki**: LVK maintains OpenWiki during automatic merges and designated Wiki maintenance operations.
- **Conventional documentation**: LVK reviews and updates existing documentation as needed during automatic merges, following the Repository's conventions.

This setting defines LVK's maintenance responsibilities, not the user's or agent's documentation editing permissions. The current setting can be obtained through MCP and is conveyed to ordinary Workspace agents for each Run.

### OpenWiki

OpenWiki documents knowledge of a Repository's current implementation and architecture. For a Repository with OpenWiki enabled, generated Wiki documents are placed under `openwiki/` and tracked in Git.

After initial generation, Wiki documents are maintained through updates accompanying automatic merges and explicit maintenance, reflecting knowledge of the implementation on the target branch. While Issues retain development intent and the evolution of decisions, OpenWiki retains knowledge of the current software.

When seeking to understand a Repository's structure or implementation, consult its Wiki documents as needed if they exist. If the Wiki differs from the implementation, give priority to the actual source code and tests.

During designated Wiki maintenance, the responsible agent writes the Wiki using the OpenWiki tools. LVK publishes only the permitted Wiki artifacts from that maintenance, preserving user-owned documentation instructions and excluding unrelated setup changes.

### Issue Archive

Issue Archive preserves the adopted Issue specification and acceptance records as a document in the Repository. When enabled, LVK adds the frozen records mechanically during formal publication of the automatic merge, independently of the automated documentation maintenance setting.

Whereas OpenWiki is updated to reflect current knowledge, Issue Archive preserves past intent and decisions.

Issue Archive is disabled by default and can be used when the user explicitly enables it. Even when disabled, Issue records are retained in LVK's database.

## Understanding the LVK Host

### Deployment Environment

LVK is installed in an environment managed by the user. It can be used in a variety of environments, including the user's local machine, a dedicated server, a VPS, or a cloud virtual machine.

The environment in which the orchestrating AI runs, the device the user operates, and the host on which LVK runs are not necessarily the same. LVK may also run inside a container.

The orchestrating AI should be aware of the environment in which LVK runs and understand its characteristics as needed.

### Networking and Authentication

Ways to access LVK vary by deployment environment. Examples include local access, reverse proxies, VPNs, and external access through mechanisms such as Tailscale Funnel.

Network reachability, authentication, and authorization are distinct concepts. Being able to access LVK does not imply access to other services or DevServers on the same host.

### Computing Resources

The state of computing resources available to LVK, including CPU, memory, and storage, can be observed through MCP. The scope of observation, however, depends on LVK's deployment environment.

When devising an execution strategy, the orchestrating AI considers the resource state of the environment as needed.

Computing resources exist to make development efficient. Use available resources actively and rationally rather than treating the reduction of resource consumption as an end in itself.

A temporary increase in load or high resource utilization is not in itself a problem.

## Workspace Structure

A typical LVK-managed Workspace consists of a common root outside Git version control and Git worktrees for individual Repositories beneath it.

```text
Workspace root/
  AGENTS.md
  repository-a/
  repository-b/
  .lvk/
    local/
    attachments/
    shared/
      persistent/
      cache/
```

The AGENTS.md at the Workspace root contains common knowledge about LVK's work environment. Individual Repositories can have their own AGENTS.md and similar files.

### File Areas

| Area | Purpose and lifetime |
| --- | --- |
| Repository worktree | Source code and other Git-tracked material |
| `.lvk/local/` | Workspace-specific working materials, temporary files, verification results, and similar files |
| `.lvk/attachments/` | Working copies of attachments |
| `.lvk/shared/persistent/` | Persistent data shared within the Project |
| `.lvk/shared/cache/` | Regenerable data shared within the Project |

`.lvk/local/` is shared by multiple Sessions within the same Workspace and is not removed when a Run ends or LVK undergoes a normal restart. It is removed when the Workspace's physical work environment is deleted.

Project shared areas are physically located outside the Workspace and are not lost when a Workspace is deleted. They are not shared between different Projects, even when those Projects use the same Repository.

### Attachments

Original attachments are managed by LVK. Attachments uploaded in a Workspace belonging to an Issue are owned by that Issue; attachments uploaded in a Workspace that does not belong to an Issue are owned by the Workspace.

Attachments are placed in `.lvk/attachments/` when needed. These are working copies, not originals.

Original attachments are retained when their owning Issue or Workspace is archived and deleted when their owner is permanently deleted.

### Work Area Boundaries

Code isolation through a Workspace does not imply isolation of the entire execution environment. Runtime resources such as databases, networks, external services, and processes may be shared between Workspaces.

Changes to a Git worktree within a Workspace are made by the agent responsible for that Workspace. If the orchestrating AI also acts as a Workspace agent, it can modify the worktree for which it is responsible.

Meanwhile, areas such as `.lvk/local/` under the common Workspace root can also be used for collaboration between the orchestrating AI and the user.

External Workspaces and DirectFolder Workspaces use directories owned by the user. Their properties with respect to code isolation and physical deletion differ from those of typical LVK-managed Workspaces.

## DevServer and Preview

LVK provides a capability for managing a DevServer for each Workspace. Users can experience and evaluate implementation results before formally integrating them.

An LVK-managed DevServer has a lifecycle independent of Workspace agent Runs.

Starting a DevServer, the availability of the application, and its reachability from the user's environment are distinct. Experiencing implementation results through a preview and formally integrating those results are also separate concepts.

## Document Semantics

LVK supports Markdown for Issue bodies, Notes, comments, and similar text. In addition to ordinary Markdown expressions, it supports diagrams using Mermaid and alert rendering.

### Matters Requiring a User Decision

LVK provides a custom Markdown alert, `[!DECISION]`, to indicate an unresolved matter requiring a decision by the user.

```markdown
> [!DECISION]
> Should approach A or approach B be adopted?
```

This is an LVK-specific extension, not a standard GitHub alert.

### User Intent

Intent, objectives, rationale for design decisions, and similar information actually expressed by the user can be represented using an ordinary blockquote with an explicit label.

```markdown
> **User intent**
> An objective or rationale for a decision actually expressed by the user.
```

Distinguish the user's intent from proposals, inferences, and judgments made by the AI.

### Diagrams

Mermaid can be used to represent system structure, data models, process flows, state transitions, design relationships, and similar information.

Use Mermaid syntax that can be rendered on GitHub, taking into account that documents may be preserved in a Repository through Issue Archive or other mechanisms.

## Common MCP Operation Contracts

### Operation Idempotency

For operations that take a `request_id`, do not repeat the same operation with a new request_id when the outcome is unknown.

Use `get_operation` with the original request_id to check execution state and results. If retrying the same operation, preserve the original request_id and input.

### Operation Completion

Acceptance of an operation, completion of the operation itself, and completion of the agent's work are distinct.

For example, successful completion of Workspace creation and Run startup does not mean that the agent has completed implementation.

### Permissions

LVK's MCP access permissions depend on the connection source and configuration. Not every MCP function is exposed to every AI.

MCP operation permissions, Workspace agent execution permissions, and the scope of work delegated by the user are separate.

Recommendations provided through MCP do not change technical operation permissions.
