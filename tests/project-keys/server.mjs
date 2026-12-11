// Only disposable instance data; never accepts an external DB or server URL.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { randomUUID } from "node:crypto";
import {
  access,
  mkdtemp,
  mkdir,
  readFile,
  writeFile,
  rm,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { resolve } from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { createInterface } from "node:readline";
import { isolatedEnvironment } from "../server/fixtures/issue-comments-env.mjs";
import { checkReceiptRecovery } from "./receipt-recovery.mjs";
const workspace = resolve("../.lvk");
const scratch = await access(workspace).then(
  () => resolve(workspace, "local"),
  () => tmpdir(),
);
await mkdir(scratch, { recursive: true });
const instance = await mkdtemp(resolve(scratch, "project-key-instance-"));
const env = isolatedEnvironment(process.env, instance, process.cwd());
const fixtureBin = `${instance}/bin`;
await mkdir(fixtureBin);
for (const name of ["codex", "claude"])
  await writeFile(`${fixtureBin}/${name}`, "#!/bin/sh\nexit 1\n", {
    mode: 0o755,
  });
env.PATH = `${fixtureBin}:${env.PATH}`;
const children = [];
let logs = "";
function start(name, args = [], extra = {}, cwd = process.cwd()) {
  const child = spawn(resolve(`target/debug/${name}`), args, {
    cwd,
    env: { ...env, ...extra },
    stdio: ["pipe", "pipe", "pipe"],
  });
  const stopped = new Promise((done, reject) => {
    child.once("close", done);
    child.once("error", reject);
  });
  child.stderr.on("data", (chunk) => {
    logs += chunk;
  });
  children.push({ child, stopped });
  return child;
}
let base;
async function api(path, method = "GET", data, expected = 200) {
  const response = await fetch(base + path, {
    method,
    redirect: "error",
    headers: { "content-type": "application/json", "x-lvk-csrf": "local" },
    body: data === undefined ? undefined : JSON.stringify(data),
  });
  const body = await response.text();
  assert.equal(response.status, expected, `${method} ${path}: ${body}`);
  return expected === 200 ? JSON.parse(body) : body;
}
try {
  const server = start("server");
  server.stdout.on("data", (chunk) => {
    logs += chunk;
  });
  for (let n = 0; n < 120; n++) {
    if (server.exitCode !== null) throw Error("Isolated server exited");
    try {
      const ports = JSON.parse(
        await readFile(`${instance}/ports/vibe-kanban.port`, "utf8"),
      );
      const url = `http://127.0.0.1:${ports.main_port}`;
      if (
        (await fetch(url + "/api/info", { signal: AbortSignal.timeout(1000) }))
          .ok
      ) {
        base = url;
        break;
      }
    } catch {}
    await delay(500);
  }
  assert.ok(base, "Isolated server startup");
  const build = (await api("/api/info")).data.build_info;
  if (process.env.LVK_BUILD_REVISION) {
    assert.equal(build.revision, process.env.LVK_BUILD_REVISION);
    assert.equal(build.dirty, false);
  }
  console.log("Isolated server build:", build);
  const create = {
    name: "Lucky Vibe Kanban",
    color: "210 80% 52%",
  };
  await api("/api/local/v1/projects", "POST", create, 422);
  for (const key of ["A", "1AB", "A-B", "ＡＢ", "ABCDEFGHIJK"])
    await api("/api/local/v1/projects", "POST", { ...create, key }, 400);
  const project = (
    await api("/api/local/v1/projects", "POST", { ...create, key: " lvk " })
  ).data;
  assert.equal(project.key, "LVK");
  const localOrg = "00000000-0000-0000-0000-000000000002";
  const localUser = "00000000-0000-0000-0000-000000000001";
  const projects = (await api("/api/local/v1/fallback/projects")).projects;
  assert.equal(
    projects.find(({ id }) => id === project.id).organization_id,
    undefined,
  );
  assert.deepEqual((await api("/api/local/v1/members")).members, [
    { user_id: localUser, display_name: "Local", role: "ADMIN" },
  ]);
  await api("/api/local/v1/organizations", "GET", undefined, 404);
  await api(
    `/api/local/v1/organizations/${localOrg}/members`,
    "GET",
    undefined,
    404,
  );
  await api(
    "/api/local/v1/fallback/organization_members",
    "GET",
    undefined,
    404,
  );
  await api("/api/local/v1/fallback/users", "GET", undefined, 404);
  await api("/api/board/organizations", "GET", undefined, 404);
  assert.equal((await api("/api/local/v1/projects/" + project.id)).key, project.key);
  await api("/api/board/projects", "GET", undefined, 404);

  await api("/api/local/v1/projects", "POST", { ...create, key: "lvk" }, 409);
  const changed = (
    await api(`/api/local/v1/projects/${project.id}`, "PATCH", {
      name: "Renamed",
      key: "OTHER",
    })
  ).data;
  assert.equal(changed.key, "LVK");
  const statuses = (
    await api(
      `/api/local/v1/fallback/project_statuses?project_id=${project.id}`,
    )
  ).project_statuses;
  const issues = await Promise.all(
    Array.from({ length: 12 }, (_, n) =>
      api("/api/local/v1/issues", "POST", {
        project_id: project.id,
        status_id: statuses[0].id,
        title: `Issue ${n}`,
        sort_order: n,
        extension_metadata: null,
      }),
    ),
  );
  assert.deepEqual(
    issues.map((r) => r.data.issue_number).sort((a, b) => a - b),
    Array.from({ length: 12 }, (_, n) => n + 1),
  );
  for (const { data: issue } of issues)
    assert.equal(issue.simple_id, `LVK-${issue.issue_number}`);
  const stored = await api("/api/local/v1/issues/" + issues[0].data.id);
  assert.equal(stored.issue.simple_id, issues[0].data.simple_id);
  const empty = (
    await api("/api/local/v1/projects", "POST", { ...create, key: "TYPO" })
  ).data;
  await api(`/api/local/v1/projects/${empty.id}`, "DELETE");
  assert.equal(
    (await api("/api/local/v1/projects", "POST", { ...create, key: "typo" }))
      .data.key,
    "TYPO",
  );

  const mcp = start("lvk-mcp", [], {
    LVK_MCP_BACKEND_URL: base,
    LVK_MCP_TOKEN_FILE: resolve(instance, "data/access-internal.token"),
  });
  let sequence = 0;
  const pending = new Map();
  createInterface({ input: mcp.stdout }).on("line", (line) => {
    const msg = JSON.parse(line),
      entry = pending.get(msg.id);
    if (entry) {
      pending.delete(msg.id);
      clearTimeout(entry.timer);
      msg.error
        ? entry.reject(Error(JSON.stringify(msg.error)))
        : entry.resolve(msg.result);
    }
  });
  const rpc = (method, params) =>
    new Promise((resolve, reject) => {
      const id = ++sequence;
      const timer = setTimeout(() => {
        pending.delete(id);
        reject(Error(`MCP timeout ${method}`));
      }, 15000);
      pending.set(id, { resolve, reject, timer });
      mcp.stdin.write(
        JSON.stringify({ jsonrpc: "2.0", id, method, params }) + "\n",
      );
    });
  await rpc("initialize", {
    protocolVersion: "2025-03-26",
    capabilities: {},
    clientInfo: { name: "project-key-test", version: "1" },
  });
  mcp.stdin.write(
    JSON.stringify({ jsonrpc: "2.0", method: "notifications/initialized" }) +
      "\n",
  );
  async function call(name, args, expectError = false) {
    const result = await rpc("tools/call", {
      name,
      arguments: ["list_members", "list_projects"].includes(name)
        ? args
        : { project_id: project.key, ...args },
    });
    assert.equal(result.isError === true, expectError, JSON.stringify(result));
    return (
      result.structuredContent ??
      JSON.parse(result.content.find((c) => c.type === "text").text)
    );
  }
  const tools = (await rpc("tools/list", {})).tools;
  const names = tools.map((tool) => tool.name);
  const createSchema = tools.find(
    ({ name }) => name === "create_issue",
  ).inputSchema;
  assert.equal(
    createSchema.properties.related_issue_ids.description,
    "IDs of Issues to link as Related when creating the Issue. Candidates can be found using search_issues.",
  );
  assert.equal(createSchema.properties.related_issue_ids.maxItems, undefined);
  assert.ok(!createSchema.required.includes("related_issue_ids"));
  const diffSchema = tools.find(
    ({ name }) => name === "diff_issue_versions",
  ).inputSchema;
  assert.ok(diffSchema.properties.expected_diff_format);
  assert.ok(!diffSchema.required.includes("expected_diff_format"));
  for (const retired of [
    "get_context",
    "get_connection",
    "list_organizations",
    "list_org_members",
    "list_project_statuses",
    "delete_issue",
  ])
    assert.ok(!names.includes(retired));
  assert.ok(
    (await call("list_projects", {})).items.some(
      (item) => item.key === project.key,
    ),
  );
  assert.deepEqual((await call("list_members", {})).members, [
    { user_id: localUser, display_name: "Local", role: "ADMIN" },
  ]);
  const summary = await call("list_issues", {
    project_id: project.key,
    simple_id: "lvk-1",
  });
  assert.equal(summary.items[0].simple_id, "LVK-1");
  console.log(
    "PASS: isolated REST validation, missing key, uniqueness, immutable key, 12 concurrent issues, search, key reuse; real stdio MCP search returns LVK-1.",
  );

  const issue = { issue_id: summary.items[0].id };
  const child = issues.find(({ data }) => data.id !== issue.issue_id).data.id;
  await api(`/api/local/v1/issues/${child}`, "PATCH", {
    parent_issue_id: issue.issue_id,
  });
  const children = await call("list_issues", {
    parent_issue_id: issue.issue_id,
  });
  assert.deepEqual(
    children.items.map(({ id }) => id),
    [child],
  );
  const related = issues.find(
    ({ data }) => ![issue.issue_id, child].includes(data.id),
  ).data.id;
  const made = await call("create_issue_relationship", {
    ...issue,
    related_issue_id: related,
    relationship_type: "related",
    request_id: randomUUID(),
  });
  assert.equal(made.status, "succeeded");
  const relationship_id = made.result.relationship.id;
  const cleared = await call("delete_issue_relationship", {
    ...issue,
    relationship_id,
    request_id: randomUUID(),
  });
  assert.equal(cleared.result.relationship_id, relationship_id);
  assert.equal(cleared.result.present, false);
  console.log(
    "PASS: real stdio MCP lists direct children and deletes a relationship by its create receipt ID.",
  );
  const batch = {
    status_id: statuses[0].id,
    request_id: randomUUID(),
    title: "Stdio batch",
    related_issue_ids: [issue.issue_id, child, issue.issue_id],
  };
  const linked = await call("create_issue", batch);
  assert.equal(linked.status, "succeeded");
  assert.deepEqual(await call("create_issue", batch), linked);
  const batchIssue = linked.result.issue_id;
  const links = await call("list_issue_relationships", { issue_id: batchIssue });
  assert.deepEqual(
    links.items.map((relation) => relation.related_issue_id).sort(),
    [issue.issue_id, child].sort(),
  );
  const failedId = randomUUID();
  const failed = await call(
    "create_issue",
    {
      ...batch,
      request_id: randomUUID(),
      related_issue_ids: [issue.issue_id, failedId],
    },
    true,
  );
  assert.equal(failed.status, "failed");
  assert.equal(failed.error.category, "not_found");
  assert.equal(failed.error.related_issue_id, failedId);

  const initial = await call("list_issue_versions", issue);
  const created = await call("create_issue_version", {
    ...issue,
    request_id: randomUUID(),
    source_version_id: initial.current_version_id,
  });
  assert.equal(created.status, "succeeded");
  const to_version_id = created.result.state.created_version_id;
  const edited = await call("update_issue_version", {
    ...issue,
    request_id: randomUUID(),
    version_id: to_version_id,
    edit_token: (
      await call("get_issue_version", { ...issue, version_id: to_version_id })
    ).edit_token,
    description: "stdio経由の仕様\n",
  });
  assert.equal(edited.status, "succeeded");
  const versionsFirst = await call("list_issue_versions", {
    ...issue,
    limit: 1,
  });
  assert.equal(versionsFirst.has_more, true);
  const versionsNext = await call("list_issue_versions", {
    ...issue,
    cursor: versionsFirst.next_cursor,
  });
  assert.deepEqual(
    versionsNext.versions.map((v) => v.id),
    [to_version_id],
  );
  const comparison = {
    ...issue,
    from_version_id: initial.current_version_id,
    to_version_id,
  };
  const diff = await call("diff_issue_versions", comparison);
  assert.equal(diff.status, "compared");
  assert.deepEqual(diff.from.id, initial.current_version_id);
  assert.deepEqual(diff.to, {
    id: to_version_id,
    version_number: 2,
    revision: 1,
  });
  assert.equal(diff.diff_format, "issue-diff-jsonl-v1");
  assert.deepEqual(JSON.parse(diff.diff_page), {
    field: "description",
    from: [0, 0],
    to: [0, [..."stdio経由の仕様\n"].length],
    parts: [{ before: "", after: "stdio経由の仕様\n" }],
  });
  assert.equal(diff.has_more, false);
  let joined = "";
  let offset = 0;
  do {
    const page = await call("diff_issue_versions", {
      ...comparison,
      offset,
      limit: 5,
      expected_from_revision: diff.from.revision,
      expected_to_revision: diff.to.revision,
      expected_diff_format: diff.diff_format,
    });
    joined += page.diff_page;
    offset = page.next_offset;
  } while (offset !== null);
  assert.equal(joined, diff.diff_page);
  const criteria = "受入条件。".repeat(2000);
  const evidence = "保存した事後記録";
  const savedCriteria = await call("update_issue_version", {
    ...issue,
    request_id: randomUUID(),
    version_id: to_version_id,
    edit_token: (
      await call("get_issue_version", { ...issue, version_id: to_version_id })
    ).edit_token,
    acceptance_criteria: criteria,
  });
  assert.equal(savedCriteria.status, "succeeded");
  const acceptance = await call("set_issue_acceptance_result", {
    ...issue,
    request_id: randomUUID(),
    version_id: to_version_id,
    edit_token: (
      await call("get_issue_version", { ...issue, version_id: to_version_id })
    ).edit_token,
    acceptance_result: evidence,
  });
  assert.equal(acceptance.status, "succeeded");
  const continuations = [];
  let observedEvidence = evidence;
  for (const [tool, args] of [
    ["get_issue", issue],
    ["get_issue_version", { ...issue, version_id: to_version_id }],
  ]) {
    const first = await call(tool, args);
    assert.equal(first.section, "specification");
    assert.equal(first.description_page, "stdio経由の仕様\n");
    assert.equal(first.has_more, true);
    assert.equal(first.has_acceptance_result, true);
    assert.ok(!("issue" in first) && !("acceptance_result_page" in first));
    const result = await call(tool, { ...args, section: "acceptance_result" });
    assert.equal(result.acceptance_result_page, observedEvidence);
    assert.ok(
      !("description_page" in result) &&
        !("acceptance_criteria_page" in result),
    );
    const observedTime =
      result.acceptance_result_updated_at ??
      result.version.acceptance_result_updated_at;
    assert.equal(typeof observedTime, "string");
    observedEvidence += "。";
    const saved = await call("set_issue_acceptance_result", {
      ...args,
      request_id: randomUUID(),
      edit_token: result.edit_token,
      acceptance_result: observedEvidence,
    });
    assert.equal(saved.status, "succeeded");
    const continuation = {
      ...args,
      offset: first.next_offset,
      expected_revision: first.page_revision,
    };
    continuations.push([tool, continuation]);
    const next = await call(tool, continuation);
    assert.equal(
      first.acceptance_criteria_page + next.acceptance_criteria_page,
      criteria,
    );
    assert.equal(next.has_more, false);
  }
  const observedSpec = await call("get_issue", issue);
  const replaced = await call("update_issue", {
    ...issue,
    request_id: randomUUID(),
    edit_token: observedSpec.edit_token,
    acceptance_criteria: "改版した条件",
  });
  assert.equal(replaced.status, "succeeded");
  for (const [name, args] of continuations) {
    const stale = await rpc("tools/call", {
      name,
      arguments: { project_id: project.id, ...args },
    });
    assert.equal(stale.isError, true);
    assert.equal(stale.structuredContent.error.category, "conflict");
  }
  const createArgs = {
    request_id: randomUUID(),
    title: "Stdio receipt fixture",
    status_id: statuses[0].id,
  };
  const receipt = await call("create_issue", createArgs);
  assert.equal(receipt.status, "succeeded");
  assert.match(receipt.result.simple_id, /^LVK-\d+$/);
  assert.ok(!("issue_id" in receipt) && !("simple_id" in receipt));
  assert.deepEqual(await call("create_issue", createArgs), receipt);
  const observed = await call("get_issue", {
    issue_id: receipt.result.issue_id,
  });
  const updated = await call("update_issue", {
    project_id: undefined,
    edit_token: observed.edit_token,
    request_id: randomUUID(),
    issue_id: receipt.result.issue_id,
    title: "Changed via receipt fixture",
  });
  assert.equal(updated.status, "succeeded");
  assert.equal(updated.result.issue_id, receipt.result.issue_id);
  assert.ok(!("issue" in updated));
  const keyed = { project_id: undefined, issue_id: receipt.result.simple_id };
  assert.equal(
    (await call("get_issue_version", { ...keyed, version_id: 1 })).version
      .version_number,
    1,
  );
  assert.equal(
    (
      await call("assign_issue", {
        ...keyed,
        user_id: localUser,
        request_id: randomUUID(),
      })
    ).status,
    "succeeded",
  );
  assert.equal(
    (await call("list_issue_assignees", keyed)).items[0].user_id,
    localUser,
  );
  assert.equal(
    (
      await call("unassign_issue", {
        ...keyed,
        user_id: localUser,
        request_id: randomUUID(),
      })
    ).status,
    "succeeded",
  );
  const message = "履歴😀".repeat(301);
  const comment = await call("create_issue_comment", {
    ...keyed,
    message,
    request_id: randomUUID(),
  });
  assert.equal(
    (await call("list_issue_comments", keyed)).items[0].message,
    message,
  );
  const detail = await call("get_issue_comment", {
    project_id: undefined,
    comment_id: comment.result.comment_id,
  });
  assert.equal(detail.message_page, message);
  for (const [name, fields] of [
    ["archive_issue", { archive_workspaces: false }],
    ["unarchive_issue", {}],
  ]) {
    assert.equal(
      (await call(name, { ...keyed, ...fields, request_id: randomUUID() }))
        .status,
      "succeeded",
    );
  }
  const preview = await call("prepare_issue_delete", keyed);
  assert.deepEqual(preview.history, { comments: 1, versions: 1, originals: 0 });
  const removeArgs = {
    project_id: undefined,
    confirmation_token: preview.confirmation_token,
    request_id: randomUUID(),
  };
  const removed = await call("confirm_issue_delete", removeArgs);
  const recovered = await call("get_operation", {
    project_id: undefined,
    request_id: removeArgs.request_id,
  });
  assert.equal(recovered.operation_id, removed.operation_id);
  const conflict = await rpc("tools/call", {
    name: "confirm_issue_delete",
    arguments: { ...removeArgs, confirmation_token: randomUUID() },
  });
  assert.equal(conflict.structuredContent.error.category, "conflict");
  assert.equal(removed.status, "succeeded");
  assert.equal(removed.result.issue_deleted, true);
  assert.ok(!("deleted_issue_id" in removed));
  console.log(
    "PASS: real stdio MCP diff, default specification paging, explicit result reads and durable receipts.",
  );
  await checkReceiptRecovery(
    rpc,
    instance,
    project,
    issues[9].data,
    issues[10].data,
  );
} catch (error) {
  await writeFile(resolve(scratch, "project-keys-server.log"), logs);
  throw error;
} finally {
  for (const { child, stopped } of children.reverse()) {
    child.kill("SIGTERM");
    const timer = setTimeout(() => child.kill("SIGKILL"), 10000);
    try {
      await stopped;
    } finally {
      clearTimeout(timer);
    }
  }
  await rm(instance, { recursive: true, force: true });
}
