# Lucky Vibe Kanban (LVK)

**Plan work on a kanban board, run coding agents, and review their changes.**

LVK is a self-hosted development workspace with Git worktrees, multiple sessions,
local integration and OpenWiki. Run it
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

LVK does not automatically send usage statistics or crash reports. Diagnostic
logs are available on your instance. If you report a problem, you decide what to
share in [GitHub Issues](https://github.com/nagisasaka/lucky-vibe-kanban/issues).

Standard Compose stores LVK state in one named volume at `/lvk`. See the [instance layout and manual cutover](deploy/INSTANCE.md) before updating an older installation.

If your shell exports `DO_NOT_TRACK`, the Compose examples pass it to LVK and the server prints a one-time startup message. The variable only controls that message.

## Guides

- [Server setup, certificates, backups and restoration](openwiki/operations/server-container.md)
- [SQLite WAL storage and recovery requirements](deploy/SQLITE.md)
- [Initial authentication, members and recovery](openwiki/concepts/server-access.md)
- [Provider login, profiles and MCP settings](openwiki/integrations/agent-providers.md)
- [From an issue to integration](openwiki/workflows/task-to-integration.md) and [Auto-merge](openwiki/concepts/formal-integration.md)
- [Change Manifests and authorised Wiki maintenance](openwiki/operations/openwiki-maintenance.md)

The Help UI handles conversational questions. For source investigation through remote
or stdio MCP, use `query_repository` with `source: "lvk"`.
For server paths, remote MCP offers `query_filesystem` (list, read, glob, grep)
and `change_filesystem` (write, delete).

## Claude Web plugin

Once these files are published on main, open **Customize → Plugins → Add → Add marketplace → Add from a repository**
in Claude and enter `nagisasaka/lucky-vibe-kanban`. Add `lvk-orchestration` and check its
Skills and Connectors tabs for the LVK Skill and `https://luckyvibekanban.com/mcp`.
This requires a paid Claude plan and any applicable organization permission. No ZIP or directory submission is required.
Existing authentication is unchanged; installation and connector display do not prove a live connection.
See the [Japanese setup and maintenance notes](README.ja.md#claude-webからskillとmcp接続先を導入する)
for the canonical Skill, generated Git snapshot and offline checks.

## Develop LVK

See [Adding a UI language](CONTRIBUTORS.md#adding-a-ui-language) to contribute a translation.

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

LVK-managed Workspaces use their non-Git common root for runtime files.
`root/.lvk/shared/persistent/` holds user-retained data and
`root/.lvk/shared/cache/` holds reproducible reusable data. Their backing storage
is outside the Workspace, scoped by stable Project ID: Workspaces in the same
Project share it regardless of their repository selections; different Projects
are separate. Without an explicit Project association there is no shared entry.
Workspace deletion does not delete Project shared storage.

When an execution permits writing, put temporary agent outputs in
`root/.lvk/local/`. Sessions in one Workspace share this local directory, but
other Workspaces do not. It survives Run completion and ordinary restarts and is
removed with the managed Workspace's physical directory. There is no shared tmp,
TTL or periodic cleanup. Keep required results in an appropriate retained place.
Readonly executions retain their existing restrictions and use only their
already permitted temporary locations. External / DirectFolder directories remain
user-owned and do not receive managed Workspace deletion guarantees.

Attachments retain their existing ownership and lifetime. Repository instructions,
OpenWiki and external tool configuration retain their established scope. Shared
and local storage do not require per-repository `.lvk` links or ignore files.
LVK's reusable preview configuration is tracked at `scripts/ui4-preview.vite.config.mjs`;
mutable preview files remain in `root/.lvk/local/ui4-preview/`.

LVK builds on [Easy Vibe Kanban](https://github.com/toby1123yjh/easy-vibe-kanban)
and [Vibe Kanban](https://github.com/BloopAI/vibe-kanban). Their contributions and
history remain part of this project. Licensed under [Apache-2.0](LICENSE); see
[NOTICE](NOTICE) for attribution.
