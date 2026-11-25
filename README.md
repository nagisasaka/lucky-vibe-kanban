# Lucky Vibe Kanban (LVK)

**Plan work on a kanban board, run coding agents, and review their changes.**

LVK is a self-hosted development workspace with Git worktrees, multiple sessions,
visual agent workflows, local integration and OpenWiki. Run it
locally or on your own server so agent work can continue while your laptop is
disconnected. Agent accounts, provider subscriptions and model usage are separate.

[日本語](README.ja.md) · [简体中文](README.zh-CN.md) ·
[Source](https://github.com/nagisasaka/lucky-vibe-kanban) · [Apache-2.0](LICENSE)

## Distribution

LVK is distributed only as Docker images through GHCR, currently for Linux amd64.
This fork does not publish npm packages. The old npx launcher, Tauri desktop shell,
upstream Cloud and relay services are retired; use the browser at your LVK server
URL.

Public installations use HTTPS and Basic or Auth0 authentication and start locked.
This is for a trusted team, not an unrestricted public agent service. Provider and
application authentication are separate from LVK login. Persistent data does not
promise automatic resumption of interrupted processes.

## Guides

- [Server setup, certificates, backups and restoration](openwiki/operations/server-container.md)
- [SQLite WAL storage and recovery requirements](deploy/SQLITE.md)
- [Initial authentication, members and recovery](openwiki/concepts/server-access.md)
- [Provider login, profiles and MCP settings](openwiki/integrations/agent-providers.md)
- [From an issue to integration](openwiki/workflows/task-to-integration.md) and [Auto-merge](openwiki/concepts/formal-integration.md)
- [Change Manifests and authorised Wiki maintenance](openwiki/operations/openwiki-maintenance.md)

## Claude Web plugin

Once these files are published on main, open **Customize → Plugins → Add → Add marketplace → Add from a repository**
in Claude and enter `nagisasaka/lucky-vibe-kanban`. Add `lvk-orchestration` and check its
Skills and Connectors tabs for the LVK Skill and `https://luckyvibekanban.com/mcp`.
This requires a paid Claude plan and any applicable organization permission. No ZIP or directory submission is required.
Existing authentication is unchanged; installation and connector display do not prove a live connection.
See the [Japanese setup and maintenance notes](README.ja.md#claude-webからskillとmcp接続先を導入する)
for the canonical Skill, generated Git snapshot and offline checks.

## Develop LVK

Use the [development guide](openwiki/operations/development.md) for toolchains,
setup, builds, validation and recovery, and [AGENTS.md](AGENTS.md) for contributor
rules. Deployment configuration lives in [deploy/server](deploy/server); image
validation and publication use [publish-server.yml](.github/workflows/publish-server.yml).
Publishing an image does not deploy it.

For an initial source checkout, install the repository toolchains and `cargo-watch`,
then run `pnpm install --frozen-lockfile` followed by `pnpm run dev`.

This README is maintained by people with AI assistance. The AI-maintained OpenWiki
owns operational detail and is checked against integrated source. Source, tests
and configuration take precedence. LVK maintains knowledge in the Wiki rather
than a separate documentation site.

## Naming and attribution

The product is **Lucky Vibe Kanban**, abbreviated **LVK**. Current settings and
shared links use `LVK_*` and `.lvk/shared`; original Vibe Kanban storage, `VK_*` keys
and native binary names remain unchanged.

Auto-merge reference commands are stored once per repository in the LVK database.
Admission freezes commands and the DB revision; unset means no suggestions. Saving
does not run commands or change Git. Historical Git evidence remains readable.
LVK-specific repository files under `.lvk/` include `.gitignore` and LVK's own development `preview/`.
Within `shared/`, `tmp/` is for temporary handoffs between Workspaces of the same
registered repository, `cache/` for reproducible reusable data, and `persistent/`
exclusively for user-retained artifacts. LVK internal processing data uses separate
managed tmp/cache. Run completion does not delete `tmp/`; clean up only
completed handoffs that are no longer needed or in use. Humans may bulk-clean
unneeded contents under the same conditions. There is no TTL or automatic cleanup;
keep required results in an appropriate retained destination.
Local `shared/` links and `attachments/` copies are excluded by `.lvk/.gitignore`;
that file is shareable and does not ignore itself. Existing rules are preserved and
runtime rules are appended when needed. Shared storage and the attachment cache
remain outside repositories. Attachments use the Session's agent working directory,
or the Workspace root when unspecified; shared links belong to each repository.
Standard `AGENTS.md` (including LVK's required block), `CLAUDE.md`, `openwiki/`,
`.openwikiignore` and external tool configuration retain their conventional locations.
Dedicated Wiki maintenance worktrees preserve tracked ignore configuration. Their
runtime-only exclusions use Git's local `info/exclude`, shared by worktrees; only
`.lvk/shared/` and `.lvk/attachments/` are excluded, leaving source and other
`.lvk/` settings visible. Normal Workspaces keep using `.lvk/.gitignore`.
Old paths and history are not migrated, rewritten or supported through fallback lookup.

LVK builds on [Easy Vibe Kanban](https://github.com/toby1123yjh/easy-vibe-kanban)
and [Vibe Kanban](https://github.com/BloopAI/vibe-kanban). Their contributions and
history remain part of this project. Licensed under [Apache-2.0](LICENSE); see
[NOTICE](NOTICE) for attribution.
