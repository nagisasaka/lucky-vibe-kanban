# Issue version editor regression

From the repository root, after `pnpm install --frozen-lockfile` and installing Playwright Chromium:

```sh
node tests/issue-versions/browser.mjs
pnpm --filter @vibe/web-core exec vitest run src/pages/kanban/issue-version-drafts.test.ts src/shared/lib/electric/collections.test.ts
```

The browser fixture bundles the production `IssueVersionEditor` and Lexical editor. HTTP responses are mocked and no backend, shared database, agent, or existing development server is used. It checks tab isolation during a delayed save, saved status after persistence acknowledgement, 409 draft retention with version-specific errors, and external Issue revision notifications refreshing the saved current specification while preserving another version's unsaved draft. Acceptance fields exercise result-only polling, field changes and CAS, explicit conflict reload, and clear.

Mobile light/dark screenshots are written to ignored `test-results/issue-versions/`. The runner closes Chromium in `finally` and bundles only in memory. These checks do not establish authenticated application/API integration or real multi-client server behavior.

For the real Board flow, supply an isolated-build server binary that includes the
acceptance-field migration:

```sh
LVK_TEST_SERVER=target/debug/server node tests/issue-versions/isolated.mjs
```

This runner starts a temporary SQLite instance and the source frontend, creates a
title-only Issue and an Issue with criteria through the browser, and verifies
version saves and result refresh across two real tabs. It also exercises the stdio
HTTP adapter against the same test instance, including Issue lookup and result
pagination across a concurrent update. It removes the instance
after stopping the test processes.
