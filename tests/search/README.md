# Issue and Board search regression

Issue discovery uses the [shared MCP search contract](../../docs/api/issue-search.md).
Keyword Issue search matches NFC-normalized, case-insensitive literal terms,
including surrounding whitespace. TODO search covers body and category. Design
note search covers the current title and Markdown body. Browser search trims
surrounding whitespace.

Run the targeted Rust tests sequentially:

```sh
node scripts/dev-cargo.mjs test -p db search --lib
node scripts/dev-cargo.mjs test -p server board_reads_use_real_schema_bound_pages_and_reject_mixed_targets --lib
node scripts/dev-cargo.mjs test -p server issue_search::tests --lib
node scripts/dev-cargo.mjs test -p server issue_discovery_schemas --lib
node scripts/dev-cargo.mjs test -p mcp stdio_discovery_preserves --lib
```

The board regression uses the real migrated in-memory schema, sparse matches,
full titles past 500 characters, duplicate status/tag names, combined filters,
and cursor paging. It assigns both tags A/B to one Issue and checks that
`tag_id=A, tag_name=B` returns zero while the A/A pair matches. The isolated test
repeats this through stdio. The Issue fixtures cover paging beyond 200 entries,
partial index coverage, equal creation times and distances, current
fingerprints, per-Issue minimum distance, and filtering across Projects.

The browser/stdio regression starts a fresh instance with this checkout's built
binaries and Vite sources. It uses no running dev instance or production data.
No coding agent is started. Browser, MCP, Vite and server stop in `finally` and
the temporary instance is removed. Evidence remains in
`.build/search-validation/` (source/build identity, logs, results, screenshots).
Set `LVK_TEST_SEARCH_OUTPUT` to choose a Workspace-local evidence directory.
Set `LVK_EMBEDDING_ASSETS_DIR` to the pinned runtime and model package to exercise
the native worker through stdio, including index coverage and cosine distance.

```sh
node scripts/dev-cargo.mjs build --bin server --bin agent-process-host --bin lvk-mcp --bin lvk-auto-merge-mcp
LVK_TEST_SERVER="$PWD/target/debug/server" node tests/search/isolated.mjs
pnpm --filter @vibe/web-core exec vitest run src/shared/lib/listSearch.test.ts
```

This tests the real app locally. It does not validate real OAuth/ChatGPT accounts
or deployed UI. The unchanged Kanban hook is outside the new browser helper.
