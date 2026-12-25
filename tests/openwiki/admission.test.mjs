// Admission call sites. Rust fixtures exercise the persisted owner and publication.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import path from "node:path";
import test from "node:test";

const root = fileURLToPath(new URL("../../", import.meta.url));
const read = (name) => readFileSync(path.join(root, name), "utf8");
const routes = read("crates/server/src/routes/openwiki.rs");

test("standalone admission is private and requires an explicit UI or checked MCP request", () => {
  assert.doesNotMatch(routes, /fn start_reconciliation\(/);
  assert.match(
    routes,
    /async fn start_reconciliation_request\([^)]*request: SyncRepositoryWiki,/s,
  );
  const callers = [...routes.matchAll(/start_reconciliation_request\(/g)];
  assert.equal(
    callers.length,
    3,
    "Only UI, checked MCP and the private definition",
  );
  assert.match(
    routes,
    /start_reconciliation_request\(&deployment, id, request, None\)/,
  );
  assert.match(
    routes,
    /start_reconciliation_request\(\s*deployment,\s*id,\s*request,\s*Some\(\(expected_branch, expected_source\)\)/s,
  );
  assert.match(
    read("crates/server/src/routes/repo.rs"),
    /documentation\/sync",\s*post\(super::openwiki::sync\)/,
  );
  assert.match(
    read("crates/server/src/remote_mcp/repository_wiki.rs"),
    /openwiki::sync_checked\(/,
  );
});
