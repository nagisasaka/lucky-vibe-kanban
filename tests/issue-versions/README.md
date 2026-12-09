# Issue version editor regression

From the repository root, after `pnpm install --frozen-lockfile` and installing Playwright Chromium:

```sh
node tests/issue-versions/browser.mjs
pnpm --filter @vibe/web-core exec vitest run src/pages/kanban/issue-version-drafts.test.ts src/shared/lib/electric/collections.test.ts
```

The browser fixture bundles the production `IssueVersionEditor` and Lexical editor. HTTP responses are mocked and no backend, shared database, agent, or existing development server is used. It checks blur, hidden and pagehide saves, no-op events, delayed writes and tab isolation, conflict recovery, route departure, result-only refresh, and clone replay after a lost response.

Mobile light/dark screenshots are written to ignored `test-results/issue-versions/`. The runner closes Chromium in `finally` and bundles only in memory. These checks do not establish authenticated application/API integration or real multi-client server behavior.

For the real Board flow, build the frontend and supply a server binary that
includes the numbered Issue version migration:

```sh
pnpm --filter @vibe/local-web run build
LVK_TEST_SERVER=target/debug/server node tests/issue-versions/isolated.mjs
```

This runner starts a temporary SQLite instance serving the built frontend, creates a
title-only Issue and an Issue with criteria through the browser, and verifies
version saves and result refresh after reload across two real tabs. It exercises the
native HTTP MCP adapter against the same test instance, including Issue lookup,
result pagination across a concurrent update, and keyword search after editing
CJK Markdown. It removes the instance after stopping the test processes.
